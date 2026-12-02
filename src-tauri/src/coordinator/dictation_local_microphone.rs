#[path = "dictation_local_live_phrase.rs"]
mod local_live_phrase;

use crate::asr::local::companion_models::CompanionPreview;
use crate::asr::local::companion_provider::{FinalSpeechCoverage, LocalPhrasePrefix};
use crate::asr::volcengine::{LocalSpeechActivityState, LocalSpeechEvidence};

const LOCAL_PREVIEW_FIRST_AUDIO_MS: u64 = 800;
const LOCAL_PREVIEW_INITIAL_RETRY_AUDIO_MS: u64 = 1_120;
const LOCAL_PREVIEW_STEP_MS: u64 = 720;
const LOCAL_PREVIEW_TAIL_MS: u64 = 250;
const LOCAL_PHRASE_MIN_NEW_AUDIO_MS: u64 = 500;
const LOCAL_PHRASE_RETRY_DELAY: Duration = Duration::from_millis(240);
const LOCAL_PHRASE_MAX_RETRY_DELAY: Duration = Duration::from_millis(960);
const LOCAL_PROVISIONAL_RECEIPT_GRACE: Duration = Duration::from_millis(650);
const LOCAL_EMBEDDED_QUIET_STOP_REASON: &str = "companion_local_quiet";

pub(super) struct LocalDictationCapture {
    asr: Arc<CompanionDictationAsr>,
    audio: Mutex<LocalDictationAudio>,
    evidence: Arc<Mutex<LocalSpeechEvidence>>,
    provisional_receipt: Mutex<Option<(crate::insertion::PasteReceiptHandle, Instant)>>,
    endpoint: Mutex<LocalDictationEndpoint>,
    preview_basis: Mutex<LocalPreviewBasis>,
}

#[derive(Default)]
struct LocalPreviewBasis {
    start_ms: u64,
    key: String,
}

impl LocalPreviewBasis {
    fn supports(&self, start_ms: u64, prefix_key: &str) -> bool {
        self.start_ms == start_ms && !prefix_key.is_empty() && self.key.starts_with(prefix_key)
    }
}

#[derive(Default)]
struct LocalDictationEndpoint {
    editor: crate::personal_vad::PresenceEndpoint,
    submission: u64,
    last_preview: Option<Instant>,
    last_confirmed_end: Option<u64>,
}

impl LocalDictationEndpoint {
    fn begin_editor_submission(&mut self, end_ms: u64) -> u64 {
        self.submission = self.submission.wrapping_add(1);
        self.last_confirmed_end = None;
        self.editor.note_submission(Instant::now(), Some(end_ms), true);
        self.submission
    }

    fn finish_editor_submission(&mut self, submission: u64, end_ms: u64, confirmed_at: Option<Instant>) {
        if submission != self.submission {
            return;
        }
        if let Some(at) = confirmed_at {
            self.editor.confirm_delivery(at, Some(end_ms));
            self.last_confirmed_end = Some(end_ms);
        } else {
            self.editor.settle_unconfirmed_delivery(Some(end_ms));
        }
    }
}

struct LocalDictationAudio {
    activity: LocalSpeechActivity,
    captured_samples: u64,
    sealed: bool,
}

impl LocalDictationCapture {
    pub(super) fn new(asr: Arc<CompanionDictationAsr>) -> Self {
        let evidence = Arc::new(Mutex::new(LocalSpeechEvidence::default()));
        let activity = LocalSpeechActivity::with_native_endpoint_quality_timeline(
            Arc::clone(&evidence),
            Arc::new(Mutex::new(
                crate::speech_signal_quality::SpeechSignalTimeline::default(),
            )),
        );
        Self {
            asr,
            audio: Mutex::new(LocalDictationAudio {
                activity,
                captured_samples: 0,
                sealed: false,
            }),
            evidence,
            provisional_receipt: Mutex::new(None),
            endpoint: Mutex::new(LocalDictationEndpoint::default()),
            preview_basis: Mutex::new(LocalPreviewBasis::default()),
        }
    }

    fn seal_audio(&self) -> Option<tokio::sync::oneshot::Receiver<FinalSpeechCoverage>> {
        let mut audio = self.audio.lock();
        audio.sealed = true;
        let captured = audio.captured_samples;
        audio.activity.seal(captured)
    }

    async fn transcribe(&self, timeout: Duration) -> anyhow::Result<crate::asr::RawTranscript> {
        let transcript = self.asr.transcribe(self.seal_audio(), timeout).await;
        // Decoding overlaps readback. A manual STOP close to an early write
        // can use the remainder of the original editor's receipt budget.
        let pending = self.provisional_receipt.lock().take();
        if let Some((receipt, deadline)) = pending {
            await_local_provisional_receipt(receipt, deadline).await;
        }
        transcript
    }

    pub(super) fn cancel(&self) {
        self.audio.lock().sealed = true;
        self.provisional_receipt.lock().take();
        self.asr.cancel();
    }
}

async fn await_local_provisional_receipt(
    mut receipt: crate::insertion::PasteReceiptHandle, deadline: Instant,
) -> bool {
    use crate::insertion::{PasteReceiptOutcome, PasteReceiptPoll};
    loop {
        match receipt.try_take() {
            PasteReceiptPoll::Ready(done) => {
                return matches!(done.outcome, PasteReceiptOutcome::Confirmed(_));
            }
            PasteReceiptPoll::Consumed => return false,
            PasteReceiptPoll::Pending => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                tokio::time::sleep(remaining.min(Duration::from_millis(25))).await;
            }
        }
    }
}

impl crate::recorder::AudioConsumer for LocalDictationCapture {
    fn consume_pcm_chunk(&self, pcm: &[u8]) {
        if pcm.is_empty() || pcm.len() % 2 != 0 {
            return;
        }
        let mut audio = self.audio.lock();
        if audio.sealed {
            return;
        }
        let start = audio.captured_samples;
        let end = start + (pcm.len() / 2) as u64;
        self.asr.consume_pcm_chunk(pcm);
        audio.activity.submit(start, end, pcm);
        audio.captured_samples = end;
    }
}

fn local_preview_end_ms(evidence: LocalSpeechEvidence, previous_end: u64) -> Option<u64> {
    let end = match evidence.state {
        LocalSpeechActivityState::Speech => evidence.analyzed_through_ms,
        LocalSpeechActivityState::NonSpeech => {
            let speech_end = evidence.last_detected_speech_end_ms?;
            let padded_end = speech_end.saturating_add(LOCAL_PREVIEW_TAIL_MS);
            if speech_end > previous_end && padded_end <= evidence.analyzed_through_ms
                && padded_end >= LOCAL_PREVIEW_FIRST_AUDIO_MS
            {
                // The detector has closed a fresh speech range. Refresh the
                // preview once even when its last words fit inside one tick.
                return Some(padded_end);
            }
            padded_end.min(evidence.analyzed_through_ms)
        }
        LocalSpeechActivityState::Unknown | LocalSpeechActivityState::PendingSpeech => return None,
    };
    (end >= LOCAL_PREVIEW_FIRST_AUDIO_MS
        && end.saturating_sub(previous_end) >= LOCAL_PREVIEW_STEP_MS)
        .then_some(end)
}

fn finish_local_preview_attempt(
    result: Result<CompanionPreview, String>,
    end_ms: u64,
    previous_end: &mut u64,
) -> Result<Option<String>, String> {
    // Keep the window eligible if the warm recognizer was unavailable.
    let text = match result {
        Ok(CompanionPreview::Deferred) => return Ok(None),
        Ok(CompanionPreview::Decoded(text)) => Ok(Some(text)),
        Err(error) => Err(error),
    };
    *previous_end = end_ms;
    text
}

fn advance_local_preview_checkpoint(
    preview: &mut LocalPhrasePrefix,
    committed: &LocalPhrasePrefix,
    analyzed_end_ms: u64,
) {
    // The editor and decoder already accepted this prefix. Keep its text and
    // decode only the fresh PCM after its boundary, without waiting for a
    // paste or replacing an even newer sealed preview.
    if committed.end_ms > preview.end_ms && committed.end_ms <= analyzed_end_ms {
        preview.clone_from(committed);
    }
}

fn local_preview_pcm(
    asr: &CompanionDictationAsr,
    start_ms: u64,
    analyzed_end_ms: u64,
) -> (u64, Vec<u8>, bool) {
    use crate::asr::local::companion_models::{segment_end, MAX_CHUNK_PCM_BYTES};

    const BYTES_PER_MS: usize = 32;
    let span = analyzed_end_ms.saturating_sub(start_ms) as usize;
    let window = span.min(MAX_CHUNK_PCM_BYTES / BYTES_PER_MS + 1);
    let mut pcm = asr.preview_pcm(start_ms + window as u64, window);
    let split = pcm.len() > MAX_CHUNK_PCM_BYTES;
    if split {
        let stride = segment_end(&pcm) / BYTES_PER_MS;
        pcm.truncate(stride * BYTES_PER_MS);
    }
    (start_ms + (pcm.len() / BYTES_PER_MS) as u64, pcm, split)
}

fn local_dictation_is_active(inner: &Arc<Inner>, owner: SessionId) -> bool {
    let state = inner.state.lock();
    state.session_id == owner
        && !state.cancelled
        && matches!(
            state.phase,
            SessionPhase::Starting | SessionPhase::Listening
        )
}

fn local_dictation_stop_due(
    endpoint: &LocalDictationEndpoint,
    observation: &LocalVadStopObservation,
    captured_ms: u64,
    now: Instant,
) -> bool {
    let quiet_ms = if observation.evidence.last_detected_speech_end_ms.is_some() {
        EMBEDDED_TARGET_SPEAKER_END_TIMEOUT_MS
    } else {
        EMBEDDED_AUTOMATIC_WAKE_NO_BODY_END_TIMEOUT_MS
    };
    endpoint.last_preview.is_none_or(|visible| {
        now.saturating_duration_since(visible) >= Duration::from_millis(quiet_ms)
    }) && observation.confirmed_silence().is_some_and(|silence| {
        endpoint.editor.due_on_confirmed_silence(silence, captured_ms, now, quiet_ms)
    })
}

fn claim_local_quiet_stop<T>(
    capture: &LocalDictationCapture,
    observation: &mut LocalVadStopObservation,
    claim: impl FnOnce() -> Option<T>,
) -> Option<T> {
    // Keep the PCM frontier and latest evidence stable until this session owns STOP.
    let audio = capture.audio.lock();
    let evidence = capture.evidence.lock();
    let now = Instant::now();
    observation.observe(*evidence, now);
    let tail_analyzed = audio.captured_samples.checked_sub(evidence.analyzed_through_samples)
        .is_some_and(|remaining| remaining < crate::speech_vad_windows::VAD_WINDOW_SAMPLES as u64);
    let endpoint = capture.endpoint.lock();
    // The worker leaves a partial frame buffered. A complete queued frame may
    // contain a new onset, even after enough preceding silence to initiate STOP.
    if audio.sealed || !tail_analyzed
        || !local_dictation_stop_due(&endpoint, observation, audio.captured_samples / 16, now)
    {
        return None;
    }
    let claimed = claim()?;
    if let Some(silence) = observation.confirmed_silence() {
        log::info!(
            "[local-dictation] quiet stop evidence captured_samples={} analyzed_ms={} quiet_since_ms={} last_preview_ms={:?}",
            audio.captured_samples, silence.analyzed_end_ms, silence.silence_since_ms,
            endpoint.last_preview.map(|at| now.saturating_duration_since(at).as_millis()),
        );
    }
    Some(claimed)
}

async fn request_local_embedded_quiet_stop(
    inner: &Arc<Inner>,
    owner: SessionId,
    capture: &LocalDictationCapture,
    observation: &mut LocalVadStopObservation,
) -> Result<bool, String> {
    request_embedded_ble_recording_stop_from_host_with_claim(
        inner,
        owner,
        LOCAL_EMBEDDED_QUIET_STOP_REASON,
        || {
            claim_local_quiet_stop(capture, observation, || {
                commit_recording_stop(inner, owner, LOCAL_EMBEDDED_QUIET_STOP_REASON).then_some(())
            })
            .is_some()
        },
    )
    .await
}

fn local_phrase_boundary(cut: u64, delivered_end: u64) -> Option<u64> {
    (cut.saturating_sub(delivered_end) >= LOCAL_PHRASE_MIN_NEW_AUDIO_MS).then_some(cut)
}

fn local_closed_short_tail(
    cut: u64, delivered_end: u64, evidence: LocalSpeechEvidence,
) -> Option<u64> {
    // The sealed cut already requires a full quiet window. A short tail also
    // needs fresh canonical speech beyond the delivered audio, with no new onset.
    (evidence.state == LocalSpeechActivityState::NonSpeech
        && evidence.last_detected_speech_end_ms.is_some_and(|end| {
            delivered_end < end && end < cut && cut <= evidence.analyzed_through_ms
        }))
    .then_some(cut)
}

#[cfg(target_os = "windows")]
fn local_editor_target_is_listening(inner: &Arc<Inner>, session_id: SessionId) -> bool {
    let focus = {
        let state = inner.state.lock();
        if !crate::coordinator_state::editor_delivery_allowed(&state, session_id)
            || state.phase != SessionPhase::Listening
        {
            return false;
        }
        state.focus_target
    };
    delivery_target_is_current(focus)
        && focus == crate::insertion::explicit_external_target()
        && inner.prefs.get().streaming_insert
}

struct LocalPhraseAttempt {
    start: u64,
    end: u64,
    text: Option<Arc<str>>,
    retry_delay: Duration,
}

#[derive(Default)]
struct LocalPhraseDelivery {
    considered_through: u64,
    pending: Option<(Instant, LocalPhraseAttempt)>,
}

impl LocalPhraseDelivery {
    fn next(&mut self, start: u64, end: Option<u64>, now: Instant) -> Option<LocalPhraseAttempt> {
        // An unresolved onset says nothing about the previous completed
        // pause. Keep its work until the detector certifies a boundary again.
        let end = end?;
        if let Some((retry_at, phrase)) = self.pending.take() {
            if phrase.start == start && end <= phrase.end {
                if end == phrase.end && now >= retry_at {
                    return Some(phrase);
                }
                self.pending = Some((retry_at, phrase));
                return None;
            }
        }
        if end <= self.considered_through {
            return None;
        }
        self.considered_through = end;
        Some(LocalPhraseAttempt { start, end, text: None, retry_delay: LOCAL_PHRASE_RETRY_DELAY })
    }

    fn defer(&mut self, mut phrase: LocalPhraseAttempt, now: Instant) {
        let retry_at = now + phrase.retry_delay;
        phrase.retry_delay = (phrase.retry_delay * 2).min(LOCAL_PHRASE_MAX_RETRY_DELAY);
        self.pending = Some((retry_at, phrase));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalPhraseDispatch {
    Finished,
    RetryBeforeDispatch,
}

fn deferred_local_phrase_dispatch(
    status: InsertStatus,
    range: crate::insertion::SessionRangePermission,
) -> LocalPhraseDispatch {
    // Once the clipboard worker may have sent input or revoked ownership,
    // repeating the phrase is unsafe. DeferredNoTarget is a pre-dispatch result.
    if status == InsertStatus::DeferredNoTarget
        && range != crate::insertion::SessionRangePermission::Revoked
    {
        LocalPhraseDispatch::RetryBeforeDispatch
    } else {
        LocalPhraseDispatch::Finished
    }
}

fn spawn_companion_phrase_delivery(
    inner: Arc<Inner>, owner: SessionId, capture: Arc<LocalDictationCapture>, source: DictationInputSource,
) {
    async_runtime::spawn(async move {
        let mut delivery = LocalPhraseDelivery::default();
        let mut updates = capture.audio.lock().activity.subscribe_updates();
        while local_dictation_is_active(&inner, owner) {
            tokio::select! {
                _ = updates.changed() => {},
                _ = tokio::time::sleep(Duration::from_millis(80)) => {},
            }
            if !local_dictation_is_active(&inner, owner) {
                break;
            }
            let voice_translation = inner.translation_modifier_seen.load(Ordering::Acquire)
                && !pause_early_ever_delivered(&inner, owner)
                && inner.voice_translation_warmup.lock().as_ref()
                    .is_some_and(|warmup| warmup.session_id == owner);
            if !voice_translation && !local_editor_target_is_listening(&inner, owner) {
                continue;
            }
            let cut = capture.audio.lock().activity.confirmed_phrase_cut_ms();
            if cut == 0 {
                continue;
            }
            let delivered_end = capture.asr.local_phrase_prefix.lock().await.end_ms;
            let boundary = local_phrase_boundary(cut, delivered_end)
                .or_else(|| local_closed_short_tail(cut, delivered_end, *capture.evidence.lock()));
            let Some(mut phrase) = delivery.next(delivered_end, boundary, Instant::now()) else {
                continue;
            };
            let (start, end) = (phrase.start, phrase.end);
            let text = match phrase.text.as_ref() {
                Some(text) => Arc::clone(text),
                None => {
                    let span = (end - start) as usize;
                    if span > crate::asr::local::companion_models::MAX_LIVE_PHRASE_PCM_BYTES / 32 {
                        continue;
                    }
                    let Some((samples, pcm)) = capture.asr.sealed_phrase_audio(start, end) else {
                        delivery.defer(phrase, Instant::now());
                        continue;
                    };
                    let current = Arc::clone(&inner);
                    let result = crate::asr::local::companion_models::transcribe_live(
                        capture.asr.model,
                        pcm,
                        local_dictation_transcribe_timeout(),
                        move || local_dictation_is_active(&current, owner),
                    )
                    .await;
                    let Ok(CompanionPreview::Decoded(text)) = result else {
                        if phrase.retry_delay == LOCAL_PHRASE_RETRY_DELAY {
                            log::info!("[local-dictation] phrase decode deferred session_id={owner} audio_end_ms={end}");
                        }
                        delivery.defer(phrase, Instant::now());
                        continue;
                    };
                    // Record the unformatted result. Finalization can reuse it
                    // only if its sealed VAD range exactly matches these samples.
                    capture.asr.remember_sealed_phrase_decode(samples, &text);
                    let text = crate::asr::local::punctuation::restore_chinese_phrase_punctuation(text).await;
                    let text: Arc<str> = text.into();
                    phrase.text = Some(Arc::clone(&text));
                    text
                }
            };
            if source == DictationInputSource::EmbeddedBle && start == 0
                && resolve_first_local_wake_revision(&inner, owner, &capture, &text).await
                    == LocalWakeReplayProgress::Pending
            {
                if phrase.retry_delay == LOCAL_PHRASE_RETRY_DELAY {
                    log::info!("[local-dictation] wake replay deferred session_id={owner} audio_end_ms={end}");
                }
                delivery.defer(phrase, Instant::now());
                continue;
            }
            if voice_translation {
                if local_dictation_is_active(&inner, owner)
                    && !pause_early_ever_delivered(&inner, owner)
                    && (source != DictationInputSource::EmbeddedBle
                        || admit_local_device_phrase(&inner, owner, start == 0, &text).is_ok())
                {
                    let body = filter_automatic_wake_text(&inner, owner, &text, false);
                    let prefs = inner.prefs.get();
                    if let Some(warmup) = inner.voice_translation_warmup.lock().as_ref()
                        .filter(|warmup| warmup.session_id == owner && warmup.get().matches(&prefs))
                    {
                        warmup.get().observe_sealed_preview(&body);
                    }
                }
                continue;
            }
            let coordinator = Arc::clone(&inner);
            let segment_capture = Arc::clone(&capture);
            let result = tokio::task::spawn_blocking(move || {
                append_companion_phrase(&coordinator, owner, &segment_capture, start, end, &text, source, true)
            }).await;
            if matches!(result, Ok(LocalPhraseDispatch::RetryBeforeDispatch)) {
                delivery.defer(phrase, Instant::now());
            }
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum LocalWakeReplayProgress {
    Pending,
    Settled,
}

async fn resolve_first_local_wake_revision(
    inner: &Arc<Inner>, owner: SessionId, capture: &LocalDictationCapture, first_phrase: &str,
) -> LocalWakeReplayProgress {
    use LocalWakeReplayProgress::{Pending, Settled};
    let (proof, source, command) = {
        let slot = inner.embedded_audio_automatic_wake_guard.lock();
        let Some(guard) = slot.as_ref().filter(|guard| guard.session_id == owner
            && !guard.stop_requested) else { return Settled };
        let Some(source) = guard.local_wake_replay else { return Settled };
        let body = local_device_phrase_body(first_phrase, Some(guard));
        let proof = guard.local_activation_text;
        let needs_replay = match proof {
            Some(proof) => proof.needs_wake_only_replay() && body == Err("verified_wake_revision_conflict"),
            None => body == Err("wake_boundary_unmapped"),
        };
        if !needs_replay { return Settled; }
        (proof, source, guard.phrase.clone())
    };
    let Some(pcm) = capture.asr.initial_pcm(source.pcm_bytes) else { return Pending };
    if !source.matches(&pcm) {
        finish_local_wake_replay(inner, owner, proof, source, None);
        log::info!("[local-dictation] wake replay rejected session_id={owner} reason=pcm_origin");
        return Settled;
    }
    // Match the normal live preview's warm, nonblocking model lease. A busy
    // model cannot consume the only copy of the verified source provenance.
    let Ok(CompanionPreview::Decoded(replay)) = crate::asr::local::companion_models::preview(
        capture.asr.model, pcm,
    ).await else {
        return Pending;
    };
    let upgraded = match proof {
        Some(proof) => proof.with_replayed_prefix(&command, &replay),
        None => crate::transcript_boundary::LocalActivationTextEvidence::from_verifier_text(&replay, &command),
    };
    if finish_local_wake_replay(inner, owner, proof, source, upgraded) {
        if upgraded.is_some() {
            log::info!("[local-dictation] wake replay cached session_id={owner} retained_origin={}", proof.is_none());
        } else {
            log::info!("[local-dictation] wake replay provided no revised prefix session_id={owner}");
        }
    }
    Settled
}

fn finish_local_wake_replay(
    inner: &Arc<Inner>,
    owner: SessionId,
    proof: Option<crate::transcript_boundary::LocalActivationTextEvidence>,
    source: crate::transcript_boundary::LocalWakeReplaySource,
    upgraded: Option<crate::transcript_boundary::LocalActivationTextEvidence>,
) -> bool {
    // This describes the shared source prefix. The first decode may still
    // contain only the command; a later phrase can use the same spelling.
    let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
    let Some(guard) = slot.as_mut().filter(|guard| guard.session_id == owner
        && !guard.stop_requested && guard.local_activation_text == proof
        && guard.local_wake_replay == Some(source))
    else { return false };
    guard.local_wake_replay = None;
    if let Some(upgraded) = upgraded {
        guard.local_activation_text = Some(upgraded);
    }
    true
}

fn local_device_phrase_body(
    text: &str, wake: Option<&AutomaticWakeGuard>,
) -> Result<(), &'static str> {
    let Some(guard) = wake.filter(|guard| !guard.phrase.trim().is_empty()) else {
        return Ok(());
    };
    if let Some(body) = render_confirmed_local_activation(guard, text) {
        return (!body.is_empty()).then_some(()).ok_or("no_body_after_verified_wake");
    }
    let phrase = &guard.phrase;
    if guard.terminal_body_attached {
        // The local decoder received only the released body and fresh PCM.
        let body = strip_automatic_activation_prefix(text, phrase, true);
        return automatic_wake_filtered_text_is_body(&body, text, Some(phrase))
            .then_some(()).ok_or("no_body_in_continuation");
    }
    let content: Vec<_> = phrase
        .chars()
        .filter(|ch| !is_embedded_audio_partial_preview_decorative(*ch))
        .collect();
    // A later mention in dictated content cannot open the first editor write.
    match exact_leading_activation_body(text, phrase)
        .or_else(|| strip_activation_with_bounded_lead_in(text, &content, 0))
    {
        Some(body) if automatic_wake_text_counts_as_body(&body) => Ok(()),
        Some(_) => Err("no_body_after_wake"),
        None if guard.local_activation_text.is_some() => Err("verified_wake_revision_conflict"),
        None => Err("wake_boundary_unmapped"),
    }
}

#[cfg(test)]
fn local_device_phrase_has_body(text: &str, wake: Option<&AutomaticWakeGuard>) -> bool {
    local_device_phrase_body(text, wake).is_ok()
}

fn admit_local_device_phrase(
    inner: &Arc<Inner>, owner: SessionId, first: bool, text: &str,
) -> Result<(), &'static str> {
    use crate::coordinator::source_integrity::{
        qualify_active_source_integrity, SourceIntegrityOwner, SourceIntegrityQualification,
    };

    if first {
        let wake = inner.embedded_audio_automatic_wake_guard.lock();
        let wake = wake.as_ref().filter(|guard| guard.session_id == owner);
        if let Err(detail) = local_device_phrase_body(text, wake) {
            log::info!(
                "[local-dictation] first phrase held session_id={owner} detail={detail} recognized_chars={} verified_boundary={}",
                text.chars().count(),
                wake.is_some_and(|guard| guard.local_activation_text.is_some()),
            );
            return Err("wake_prefix_or_body");
        }
    }
    let Some(ledger) = embedded_source_integrity_ledger_for_session(inner, owner) else {
        return Err("source_ledger_unavailable");
    };
    let Ok(mut ledger) = ledger.lock() else {
        return Err("source_ledger_unavailable");
    };
    let session = SourceIntegrityOwner::Session(owner);
    match qualify_active_source_integrity(session, session, &mut ledger, None).verdict {
        SourceIntegrityQualification::Allowed => Ok(()),
        _ => Err("source_integrity"),
    }
}

fn local_phrase_text_to_append(
    display: &str, before: &str, delivered_key: &str, allow_stable_prefix: bool,
) -> Option<String> {
    if let Some(delta) = display.strip_prefix(before) {
        return Some(delta.to_owned());
    }
    if !allow_stable_prefix || delivered_key.is_empty()
        || embedded_audio_partial_preview_stability_key(before) != delivered_key
    {
        return None;
    }
    let tail = pause_early_final_remainder(display, before, delivered_key)?;
    if before.ends_with(|ch: char| ch.is_ascii_alphanumeric())
        && tail.starts_with(|ch: char| ch.is_ascii_alphanumeric())
    {
        Some(format!(" {tail}"))
    } else {
        Some(tail)
    }
}

fn append_companion_phrase(
    inner: &Arc<Inner>, owner: SessionId, capture: &Arc<LocalDictationCapture>,
    start: u64, end: u64, phrase: &str, source: DictationInputSource, sealed: bool,
) -> LocalPhraseDispatch {
    use crate::asr::local::companion_provider::join_local_phrases;
    let asr = &capture.asr;

    if phrase.trim().is_empty() || !crate::insertion::clipboard_transport_is_reversible() {
        return LocalPhraseDispatch::Finished;
    }
    let provisional_key = (!sealed).then(|| crate::transcript_boundary::content_key(phrase));
    if provisional_key.as_ref().is_some_and(|key| !capture.preview_basis.lock().supports(start, key)) {
        return LocalPhraseDispatch::Finished;
    }
    let Some(origin) = inner.dictation_clipboard_origin.lock().as_ref()
        .filter(|(session, _)| *session == owner).map(|(_, ticket)| *ticket)
    else { return LocalPhraseDispatch::Finished; };

    // Serialize an accepted append and its audio boundary with the STOP
    // decoder. A late phrase can't advance the cut without dispatching.
    let mut prefix = asr.local_phrase_prefix.blocking_lock();
    if prefix.end_ms != start {
        return LocalPhraseDispatch::Finished;
    }
    if !local_editor_target_is_listening(inner, owner) {
        return LocalPhraseDispatch::RetryBeforeDispatch;
    }
    if source == DictationInputSource::EmbeddedBle {
        if let Err(reason) = admit_local_device_phrase(inner, owner, start == 0, phrase) {
            log::info!("[local-dictation] phrase admission deferred session_id={owner} reason={reason}");
            return LocalPhraseDispatch::Finished;
        }
    }
    let raw = join_local_phrases(&prefix.raw_text, phrase.trim());
    let Some(display) = pause_early_display_text(inner, owner, &raw) else {
        return LocalPhraseDispatch::Finished;
    };
    let (before, delivered_key) = pause_early_delivery_session_state(inner, owner);
    let provisional = inner.embedded_audio_pause_early_delivery.lock()
        .provisional_local_paste_session == Some(owner);
    // A sealed phrase can change how the renderer decorates the already
    // displayed boundary. Use the same content alignment as final delivery
    // before appending only the new suffix. This does not revise editor text.
    let Some(delta) = local_phrase_text_to_append(&display, &before, &delivered_key, sealed || provisional) else {
        log::info!("[local-dictation] phrase not submitted session_id={owner} reason=delivered_prefix_mismatch sealed={sealed}");
        return LocalPhraseDispatch::Finished;
    };
    if delta.trim().is_empty() {
        // A pause can certify the same text that a live split already wrote.
        // Advance the audio checkpoint only for a confirmed matching receipt,
        // without pasting the text a second time.
        if sealed && provisional && display == before && !before.is_empty()
            && capture.endpoint.lock().last_confirmed_end.is_some_and(|at| start < at && at <= end)
        {
            let had_receipt = capture.provisional_receipt.lock().take();
            let mut ledger = inner.embedded_audio_pause_early_delivery.lock();
            ledger.provisional_local_paste_session = None;
            drop(ledger);
            prefix.raw_text = raw;
            prefix.end_ms = end;
            let receipt = if inner.prefs.get().owner_activity_only {
                had_receipt.map(|(receipt, _)| receipt)
            } else { None };
            asr.watch_tail_receipt(start, end, &prefix.raw_text, Arc::clone(&capture.evidence), receipt);
            log::info!("[local-dictation] sealed confirmed editor prefix session_id={owner} audio_end_ms={end}");
        }
        // An earlier paste request does not by itself certify a new audio
        // checkpoint. Finalization still sees the original provisional audio.
        return LocalPhraseDispatch::Finished;
    }
    if !sealed && crate::transcript_boundary::content_key(&delta).chars().count() < 6 {
        return LocalPhraseDispatch::Finished;
    }
    let display = format!("{before}{delta}");
    let key = embedded_audio_partial_preview_stability_key(&display);
    if key.is_empty() {
        return LocalPhraseDispatch::Finished;
    }
    if !local_editor_target_is_listening(inner, owner) {
        return LocalPhraseDispatch::RetryBeforeDispatch;
    }
    pause_early_delivery_reserve(inner, owner, display.clone(), key.clone(), key);
    let guard = Arc::clone(inner);
    let shortcut = inner.prefs.get().paste_shortcut;
    let submission = capture.endpoint.lock().begin_editor_submission(end);
    let weak_capture = Arc::downgrade(capture);
    let guard_capture = weak_capture.clone();
    let result = crate::insertion::guarded_local_append_with_receipt(
        &delta, shortcut, crate::insertion::SessionPasteScope {
            session_id: owner, previous_body: before, replace: false,
            require_owned_append: false,
        }, origin, !sealed, move || {
            local_editor_target_is_listening(&guard, owner)
                && provisional_key.as_ref().is_none_or(|key| guard_capture.upgrade()
                    .is_some_and(|capture| capture.preview_basis.lock().supports(start, key)))
        },
        move |receipt| {
            use crate::insertion::PasteReceiptOutcome;
            if let Some(capture) = weak_capture.upgrade() {
                let confirmed_at = matches!(receipt.outcome, PasteReceiptOutcome::Confirmed(_))
                    .then_some(receipt.observed_at);
                capture.endpoint.lock().finish_editor_submission(submission, end, confirmed_at);
            }
        },
    );
    if result.receipt.is_none() {
        capture.endpoint.lock().finish_editor_submission(submission, end, None);
    }
    if matches!(result.status, InsertStatus::PasteSent | InsertStatus::Inserted) {
        pause_early_delivery_confirm(inner, owner);
        let mut ledger = inner.embedded_audio_pause_early_delivery.lock();
        ledger.paste_delivered_session = Some(owner);
        ledger.guarded_local_paste_session = Some(owner);
        ledger.provisional_local_paste_session = (!sealed).then_some(owner);
        drop(ledger);
        if sealed {
            capture.provisional_receipt.lock().take();
            prefix.raw_text = raw;
            prefix.end_ms = end;
            let tail_receipt = if inner.prefs.get().owner_activity_only { result.receipt } else { None };
            asr.watch_tail_receipt(start, end, &prefix.raw_text, Arc::clone(&capture.evidence), tail_receipt);
        } else if let Some(receipt) = result.receipt {
            *capture.provisional_receipt.lock() = Some((receipt, Instant::now() + LOCAL_PROVISIONAL_RECEIPT_GRACE));
        }
        log::info!("[local-dictation] phrase appended session_id={owner} audio_end_ms={end} sealed={sealed} chars={} status={:?} source={source:?}",
            delta.chars().count(), result.status);
        LocalPhraseDispatch::Finished
    } else {
        pause_early_delivery_rollback(inner, owner);
        log::info!("[local-dictation] phrase deferred session_id={owner} status={:?}", result.status);
        deferred_local_phrase_dispatch(result.status, result.range_permission)
    }
}

fn spawn_local_dictation_tasks(
    inner: &Arc<Inner>,
    owner: SessionId,
    capture: Arc<LocalDictationCapture>,
    source: DictationInputSource,
) {
    spawn_companion_phrase_delivery(Arc::clone(inner), owner, Arc::clone(&capture), source);
    spawn_local_dictation_endpoint(Arc::clone(inner), owner, Arc::clone(&capture), source);
    let model = capture.asr.model;
    spawn_local_dictation_preview(Arc::clone(inner), owner, capture, source);
    // Keep recording while the selected dictation model warms up.
    async_runtime::spawn(async move {
        if let Err(error) = crate::asr::local::companion_models::prepare(model).await {
            log::warn!("[local-dictation] warmup unavailable source={source:?} session_id={owner}: {error}");
        }
    });
}

fn spawn_local_dictation_endpoint(
    inner: Arc<Inner>,
    owner: SessionId,
    capture: Arc<LocalDictationCapture>,
    source: DictationInputSource,
) {
    async_runtime::spawn(async move {
        let mut observation =
            LocalVadStopObservation::new(LocalSpeechEvidence::default(), Instant::now());
        while local_dictation_is_active(&inner, owner) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match source {
                DictationInputSource::Microphone => {
                    let transition = claim_local_quiet_stop(&capture, &mut observation, || {
                        claim_native_microphone_stop(&inner, owner)
                    });
                    if let Some(transition) = transition {
                        log::info!("[local-dictation] microphone quiet stop session_id={owner}");
                        let _ = finish_end_session_after_stop_transition(&inner, transition).await;
                        break;
                    }
                }
                DictationInputSource::EmbeddedBle => {
                    match request_local_embedded_quiet_stop(
                        &inner,
                        owner,
                        &capture,
                        &mut observation,
                    )
                    .await
                    {
                        Ok(true) => {
                            log::info!("[local-dictation] Listener quiet stop session_id={owner}");
                            break;
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
                        Ok(false) => {}
                    }
                }
            }
        }
    });

}

// Early phrase verification and editor work run separately from the rolling preview.
#[derive(Default)]
struct LocalProvisionalPhraseTask {
    job: Option<tokio::task::JoinHandle<()>>,
}

impl LocalProvisionalPhraseTask {
    fn is_idle(&self) -> bool {
        self.job.as_ref().is_none_or(tokio::task::JoinHandle::is_finished)
    }

    fn try_begin(&mut self, action: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
        if !self.is_idle() {
            return false;
        }
        self.job = Some(tokio::spawn(action));
        true
    }
}

async fn try_local_phrase_before_pause(
    inner: &Arc<Inner>, owner: SessionId, capture: &Arc<LocalDictationCapture>,
    source: DictationInputSource, start: u64, end: u64, whole: &str,
    observations: &local_live_phrase::LivePhraseObservations,
) {
    if !local_editor_target_is_listening(inner, owner) {
        return;
    }
    let pcm = capture.asr.preview_pcm(end, (end - start) as usize);
    if pcm.len() != ((end - start) * 32) as usize {
        return;
    }
    let preview_key = crate::transcript_boundary::content_key(whole);
    let decode = |part: &[u8]| {
        let current = Arc::clone(inner);
        let capture = Arc::clone(capture);
        let preview_key = preview_key.clone();
        crate::asr::local::companion_models::transcribe_live(capture.asr.model, part.to_vec(),
            local_dictation_transcribe_timeout(), move || {
                local_dictation_is_active(&current, owner)
                    && capture.preview_basis.lock().supports(start, &preview_key)
            })
    };
    for cut in local_live_phrase::live_phrase_candidate_cuts(&pcm) {
        let Ok(CompanionPreview::Decoded(left)) = decode(&pcm[..cut]).await else { return };
        let Some((agreement, expected_suffix)) = observations.prefix_and_expected_suffix(whole, &left)
        else { continue; };
        let Ok(CompanionPreview::Decoded(right)) = decode(&pcm[cut..]).await else { return };
        if crate::transcript_boundary::content_key(&right) != expected_suffix {
            continue;
        }
        if source == DictationInputSource::EmbeddedBle && start == 0
            && resolve_first_local_wake_revision(inner, owner, capture, agreement).await
                == LocalWakeReplayProgress::Pending
        {
            return;
        }
        // Keep the original PCM in the final decode until the standard
        // phrase writer independently seals the recording at a real pause.
        let prefix = crate::asr::local::punctuation::restore_chinese_punctuation(
            agreement.into(), true,
        ).await;
        let session = Arc::clone(inner);
        let capture = Arc::clone(capture);
        let end = start + cut as u64 / 32;
        let _ = tokio::task::spawn_blocking(move || {
            append_companion_phrase(&session, owner, &capture, start, end, &prefix, source, false);
        }).await;
        return;
    }
}

fn spawn_local_dictation_preview(
    inner: Arc<Inner>,
    owner: SessionId,
    capture: Arc<LocalDictationCapture>,
    source: DictationInputSource,
) {
    async_runtime::spawn(async move {
        let mut previous_end = 0;
        let mut previous_text = String::new();
        let mut sealed_preview = LocalPhrasePrefix::default();
        let mut observations = local_live_phrase::LivePhraseObservations::default();
        let mut provisional_phrase = LocalProvisionalPhraseTask::default();
        let mut updates = capture.audio.lock().activity.subscribe_updates();
        let mut retry_at = tokio::time::Instant::now();
        let mut early_attempt_finished = false;
        while local_dictation_is_active(&inner, owner) {
            tokio::select! {
                _ = updates.changed() => {},
                _ = tokio::time::sleep(Duration::from_millis(120)) => {},
            }
            if !local_dictation_is_active(&inner, owner) {
                break;
            }
            if tokio::time::Instant::now() < retry_at {
                continue;
            }
            let evidence = *capture.evidence.lock();
            let Some(end) = local_preview_end_ms(evidence, previous_end) else {
                continue;
            };
            let early_attempt = previous_end == 0 && end < LOCAL_PREVIEW_INITIAL_RETRY_AUDIO_MS;
            if early_attempt && early_attempt_finished {
                continue;
            }
            let mut starts_at_committed_audio = false;
            if let Ok(committed) = capture.asr.local_phrase_prefix.try_lock() {
                advance_local_preview_checkpoint(&mut sealed_preview, &committed, end);
                starts_at_committed_audio = sealed_preview.end_ms == committed.end_ms;
            }
            if sealed_preview.end_ms >= end {
                continue;
            }
            let (decoded_end, pcm, segment_complete) =
                local_preview_pcm(&capture.asr, sealed_preview.end_ms, end);
            let decoded_ms = decoded_end.saturating_sub(sealed_preview.end_ms);
            let result = if segment_complete {
                // A sealed segment cannot be skipped when a concurrent phrase
                // briefly holds the model; it supplies the next preview's head.
                let current = Arc::clone(&inner);
                crate::asr::local::companion_models::transcribe_live(
                    capture.asr.model,
                    pcm,
                    local_dictation_transcribe_timeout(),
                    move || local_dictation_is_active(&current, owner),
                )
                .await
            } else {
                crate::asr::local::companion_models::preview(capture.asr.model, pcm).await
            };
            let attempt_end = if segment_complete { decoded_end } else { end };
            if matches!(&result, Ok(CompanionPreview::Deferred)) {
                retry_at = tokio::time::Instant::now() + Duration::from_millis(80);
            } else if early_attempt {
                early_attempt_finished = true;
            }
            let text = match finish_local_preview_attempt(result, attempt_end, &mut previous_end) {
                Ok(Some(text)) => text,
                Ok(None) => continue,
                Err(error) => {
                    log::warn!("[local-dictation] preview skipped source={source:?} session_id={owner}: {error}");
                    continue;
                }
            };
            let audio_start = sealed_preview.end_ms;
            if early_attempt && text.trim().is_empty() {
                // Preserve the established first window when a short trial
                // contains no recognizable speech yet.
                previous_end = 0;
                continue;
            }
            *capture.preview_basis.lock() = LocalPreviewBasis {
                start_ms: audio_start,
                key: crate::transcript_boundary::content_key(&text),
            };
            if !segment_complete && text.trim().is_empty() {
                continue;
            }
            let candidate_source = (starts_at_committed_audio && !segment_complete
                && evidence.state == LocalSpeechActivityState::Speech
                && observations.observe(audio_start, end, &text)).then(|| text.clone());
            let preview_text = crate::asr::local::punctuation::restore_chinese_punctuation(text, true).await;
            if !local_dictation_is_active(&inner, owner) {
                break;
            }
            let text = crate::asr::local::companion_provider::join_local_phrases(
                &sealed_preview.raw_text, &preview_text,
            );
            if segment_complete {
                sealed_preview.raw_text.clone_from(&text);
                sealed_preview.end_ms = decoded_end;
            }
            if !text.is_empty() && text != previous_text
                && update_embedded_audio_visual_preview(&inner, owner, text.clone(), || {
                    use crate::transcript_boundary::content_key;
                    if content_key(&text) != content_key(&previous_text) {
                        capture.endpoint.lock().last_preview = Some(Instant::now());
                    }
                })
            {
                log::info!(
                    "[local-dictation] preview source={source:?} session_id={owner} audio_ms={end} decoded_ms={decoded_ms} engine={} activity={:?}",
                    capture.asr.model.provider_id(), evidence.state
                );
                previous_text = text;
            }
            if provisional_phrase.is_idle() {
                if let Some(candidate_source) = candidate_source {
                    let session = Arc::clone(&inner);
                    let capture = Arc::clone(&capture);
                    let observations = observations.clone();
                    provisional_phrase.try_begin(async move {
                        try_local_phrase_before_pause(&session, owner, &capture, source, audio_start,
                            end, &candidate_source, &observations).await;
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod local_microphone_tests {
    #[tokio::test]
    async fn blocked_provisional_phrase_does_not_hold_up_the_next_preview() {
        let (old_entered_tx, old_entered) = tokio::sync::oneshot::channel();
        let (old_release, old_release_rx) = tokio::sync::oneshot::channel();
        let (old_preview_tx, mut old_preview) = tokio::sync::oneshot::channel();
        let old_loop = tokio::spawn(async move {
            // This was the 342 preview loop's inline clipboard wait.
            tokio::task::spawn_blocking(move || {
                let _ = old_entered_tx.send(());
                let _ = old_release_rx.blocking_recv();
            }).await.unwrap();
            let _ = old_preview_tx.send(());
        });
        tokio::time::timeout(Duration::from_secs(3), old_entered).await.unwrap().unwrap();
        assert!(matches!(old_preview.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        old_release.send(()).unwrap();
        old_loop.await.unwrap();
        old_preview.await.unwrap();

        let (new_entered_tx, new_entered) = tokio::sync::oneshot::channel();
        let (new_release, new_release_rx) = tokio::sync::oneshot::channel();
        let mut pending = LocalProvisionalPhraseTask::default();
        assert!(pending.try_begin(async move {
            tokio::task::spawn_blocking(move || {
                let _ = new_entered_tx.send(());
                let _ = new_release_rx.blocking_recv();
            }).await.unwrap();
        }));
        tokio::time::timeout(Duration::from_secs(3), new_entered).await.unwrap().unwrap();
        assert!(!pending.is_idle());
        assert!(!pending.try_begin(async { panic!("a second phrase task must not start") }));
        let next_preview = LocalPreviewBasis { start_ms: 0, key: "第二次正常预览".into() };
        assert!(next_preview.supports(0, "第二次"));
        new_release.send(()).unwrap();
        pending.job.take().unwrap().await.unwrap();
        assert!(pending.is_idle());
    }

    #[tokio::test]
    async fn pending_split_verification_leaves_the_next_preview_ready_to_publish() {
        let (verification_started, started) = tokio::sync::oneshot::channel();
        let (release_verification, release) = tokio::sync::oneshot::channel();
        let mut pending = LocalProvisionalPhraseTask::default();
        assert!(pending.try_begin(async move {
            verification_started.send(()).unwrap();
            release.await.unwrap();
        }));
        tokio::time::timeout(Duration::from_secs(3), started).await.unwrap().unwrap();

        let mut previous_end = 3_600;
        let next = super::finish_local_preview_attempt(
            Ok(super::CompanionPreview::Decoded("能继续显示下一句话".into())),
            4_480,
            &mut previous_end,
        ).unwrap();
        assert_eq!(previous_end, 4_480);
        assert_eq!(next.as_deref(), Some("能继续显示下一句话"));
        assert!(!pending.is_idle());
        assert!(!pending.try_begin(async { panic!("one verifier per active recording") }));
        release_verification.send(()).unwrap();
        pending.job.take().unwrap().await.unwrap();
    }

    #[test]
    fn sealed_phrase_can_append_after_rendered_boundary_changes() {
        let before = "请先看这一段，";
        let key = embedded_audio_partial_preview_stability_key(before);
        let delta = local_phrase_text_to_append("请先看这一段。再看结尾。", before, &key, true);
        assert_eq!(delta.as_deref(), Some("再看结尾。"));
        assert_eq!(
            local_phrase_text_to_append("请先看上一段。再看结尾。", before, &key, true),
            None,
        );
        assert_eq!(
            local_phrase_text_to_append("请先看这一段。再看结尾。", before, &key, false),
            None,
        );
        let english = "Keep this";
        let key = embedded_audio_partial_preview_stability_key(english);
        assert_eq!(
            local_phrase_text_to_append("KEEP THIS first", english, &key, true).as_deref(),
            Some(" first"),
        );
    }

    #[test]
    fn stale_provisional_phrase_requires_its_original_preview_audio_and_words() {
        let original = LocalPreviewBasis { start_ms: 2_000, key: "保留真正的最后三个字".into() };
        assert!(original.supports(2_000, "保留真正的"));
        assert!(!original.supports(2_020, "保留真正的"));
        assert!(!original.supports(2_000, ""));
        let revised = LocalPreviewBasis { start_ms: 2_000, key: "保留确实的最后三个字".into() };
        assert!(!revised.supports(2_000, "保留真正的"));
        let extended = LocalPreviewBasis { start_ms: 2_000, key: "保留真正的最后三个字。接着说".into() };
        assert!(extended.supports(2_000, "保留真正的最后三个字"));
    }

    #[tokio::test]
    async fn pending_early_receipt_allows_finalization_to_wait_only_until_its_deadline() {
        use crate::insertion::{pending_receipt_handle_for_test, PasteReceiptCompletion,
            PasteReceiptOutcome, PasteReceiptProof};
        let (receipt, _sender) = pending_receipt_handle_for_test(701);
        assert!(!await_local_provisional_receipt(receipt, Instant::now()).await);

        let (receipt, sender) = pending_receipt_handle_for_test(702);
        let ticket = receipt.ticket();
        let readback = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            sender.send(PasteReceiptCompletion { ticket, observed_at: Instant::now(),
                outcome: PasteReceiptOutcome::Confirmed(PasteReceiptProof::WholePayloadDocument) }).unwrap();
        });
        assert!(await_local_provisional_receipt(receipt, Instant::now() + Duration::from_secs(1)).await);
        readback.await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires bundled VAD and neutral PCM fixture"]
    async fn local_final_audio_drains_the_real_vad_without_losing_a_spoken_i() {
        use crate::asr::local::companion_models::CompanionModel;
        use crate::recorder::AudioConsumer;

        let i_pcm = std::fs::read(std::env::var_os("LISTENER_FINAL_AUDIO_SPOKEN_I").unwrap()).unwrap();
        let quiet: Vec<u8> = (0..49_123).flat_map(|n| {
            let signal = (std::f64::consts::TAU * 53.0 * n as f64 / 16_000.0).sin();
            ((signal * 128.0) as i16).to_le_bytes()
        }).collect();
        let new_capture = || LocalDictationCapture::new(Arc::new(
            CompanionDictationAsr::new(CompanionModel::SenseVoice),
        ));

        let no_voice = new_capture();
        for chunk in quiet.chunks(640) {
            no_voice.consume_pcm_chunk(chunk);
        }
        let silent = no_voice.transcribe(Duration::from_secs(15)).await.unwrap();
        assert_eq!(silent.text, "");
        assert_eq!(silent.duration_ms, quiet.len() as u64 / 32);

        let with_voice = new_capture();
        for chunk in quiet.chunks(640).chain(i_pcm.chunks(640)) {
            with_voice.consume_pcm_chunk(chunk);
        }
        let last_sample = (quiet.len() + i_pcm.len()) as u64 / 2;
        let coverage = tokio::time::timeout(Duration::from_secs(3), with_voice.seal_audio().unwrap())
            .await.unwrap().unwrap();
        assert_eq!(coverage.analyzed_through, last_sample);
        let speech_end = coverage.last_possible_speech_end.expect("spoken I is possible speech");
        assert!(speech_end > quiet.len() as u64 / 2);
        assert!(speech_end <= last_sample);
        assert!(coverage.decode_end(quiet.len() as u64 / 2, last_sample) >= speech_end);
        with_voice.consume_pcm_chunk(&[1, 0]);
        assert_eq!(with_voice.audio.lock().captured_samples, last_sample);
    }

    use super::*;

    #[test]
    fn local_phrase_delivery_retries_the_same_decoded_pause_until_the_editor_is_ready() {
        use crate::insertion::SessionRangePermission::NotRequested;

        let start = Instant::now();
        let boundary = local_phrase_boundary(1_400, 0);
        let mut delivery = LocalPhraseDelivery::default();
        let mut phrase = delivery.next(0, boundary, start).expect("first confirmed pause");
        assert_eq!((phrase.start, phrase.end), (0, 1_400));
        assert!(phrase.text.is_none());
        let text: Arc<str> = "请继续记录。".into();
        phrase.text = Some(Arc::clone(&text));
        for (deferred_at, available_at) in [(0, 240), (240, 720)] {
            assert_eq!(
                deferred_local_phrase_dispatch(InsertStatus::DeferredNoTarget, NotRequested),
                LocalPhraseDispatch::RetryBeforeDispatch,
            );
            delivery.defer(phrase, start + Duration::from_millis(deferred_at));
            assert!(delivery.next(0, boundary, start + Duration::from_millis(available_at - 1)).is_none());
            assert!(delivery.next(0, None, start + Duration::from_millis(available_at)).is_none());
            let next = delivery.next(0, boundary, start + Duration::from_millis(available_at + 1))
                .expect("the same quiet phrase should remain eligible after a transient onset");
            assert!(Arc::ptr_eq(&text, next.text.as_ref().unwrap()));
            phrase = next;
        }
        assert_eq!(
            deferred_local_phrase_dispatch(InsertStatus::PasteSent, NotRequested),
            LocalPhraseDispatch::Finished,
        );
        assert!(delivery.next(1_400, boundary, start + Duration::from_secs(2)).is_none());
    }

    #[test]
    fn local_phrase_delivery_retries_transient_decode_failure_for_the_same_pcm() {
        let now = Instant::now();
        let mut delivery = LocalPhraseDelivery::default();
        let phrase = delivery.next(0, Some(1_400), now).unwrap();
        delivery.defer(phrase, now);
        assert!(delivery.next(0, Some(1_400), now + Duration::from_millis(239)).is_none());
        assert!(delivery.next(0, None, now + Duration::from_millis(240)).is_none());
        let phrase = delivery.next(0, Some(1_400), now + Duration::from_millis(300)).unwrap();
        assert_eq!((phrase.start, phrase.end), (0, 1_400));
        assert!(phrase.text.is_none());
        assert_eq!(phrase.retry_delay, Duration::from_millis(480));
    }

    #[test]
    fn local_phrase_delivery_cannot_replay_after_new_speech_or_an_unsafe_write_result() {
        use crate::insertion::SessionRangePermission::{NotRequested, Revoked};

        let now = Instant::now();
        let mut delivery = LocalPhraseDelivery::default();
        let mut phrase = delivery.next(0, Some(1_400), now).unwrap();
        phrase.text = Some("旧停顿".into());
        delivery.defer(phrase, now);
        assert!(delivery.next(0, None, now + Duration::from_secs(1)).is_none());
        let phrase = delivery.next(0, Some(2_300), now + Duration::from_secs(2)).unwrap();
        assert_eq!((phrase.start, phrase.end), (0, 2_300));
        assert!(phrase.text.is_none());
        assert!(delivery.next(0, Some(1_400), now + Duration::from_secs(3)).is_none());
        for (status, permission) in [
            (InsertStatus::DeferredNoTarget, Revoked),
            (InsertStatus::SubmittedUnconfirmed, NotRequested),
            (InsertStatus::CopiedFallback, NotRequested),
            (InsertStatus::Failed, NotRequested),
        ] {
            assert_eq!(deferred_local_phrase_dispatch(status, permission), LocalPhraseDispatch::Finished);
        }
    }

    #[test]
    fn deferred_local_preview_is_retried_on_the_same_quiet_audio() {
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_ms: 2_100,
            last_detected_speech_end_ms: Some(1_500),
            ..LocalSpeechEvidence::default()
        };
        let mut previous_end = 0;
        let end = local_preview_end_ms(quiet, previous_end).unwrap();
        assert_eq!(end, 1_750);

        assert_eq!(
            finish_local_preview_attempt(Ok(CompanionPreview::Deferred), end, &mut previous_end),
            Ok(None),
        );
        assert_eq!(local_preview_end_ms(quiet, previous_end), Some(end));

        assert_eq!(
            finish_local_preview_attempt(
                Ok(CompanionPreview::Decoded("继续记录。".into())),
                end,
                &mut previous_end,
            ),
            Ok(Some("继续记录。".into())),
        );
        assert_eq!(local_preview_end_ms(quiet, previous_end), None);

        // A genuine blank result has already visited this PCM and should not
        // keep re-decoding it throughout the pause.
        previous_end = 0;
        assert_eq!(
            finish_local_preview_attempt(
                Ok(CompanionPreview::Decoded(String::new())),
                end,
                &mut previous_end,
            ),
            Ok(Some(String::new())),
        );
        assert_eq!(local_preview_end_ms(quiet, previous_end), None);
    }

    #[test]
    fn preview_reuses_committed_audio_without_changing_the_visible_prefix() {
        use crate::asr::local::companion_provider::join_local_phrases;
        use crate::recorder::AudioConsumer;

        let asr = CompanionDictationAsr::new(crate::asr::local::companion_models::CompanionModel::Paraformer);
        asr.consume_pcm_chunk(&vec![0; 19_000 * 32]);
        let mut preview = LocalPhrasePrefix::default();
        let delivered = LocalPhrasePrefix { end_ms: 15_000, raw_text: "已经上屏。".into() };
        advance_local_preview_checkpoint(&mut preview, &delivered, 14_000);
        assert_eq!(preview.end_ms, 0);

        advance_local_preview_checkpoint(&mut preview, &delivered, 19_000);
        let (end, pcm, split) = local_preview_pcm(&asr, preview.end_ms, 19_000);
        assert_eq!(end, 19_000);
        assert_eq!(pcm.len(), 4_000 * 32);
        assert!(!split);
        assert_eq!(join_local_phrases(&preview.raw_text, "继续听写"), "已经上屏。继续听写");

        advance_local_preview_checkpoint(&mut preview, &LocalPhrasePrefix::default(), end);
        assert_eq!(preview.end_ms, delivered.end_ms);
    }

    #[test]
    fn long_local_preview_keeps_the_start_and_continues_after_each_split() {
        use crate::asr::local::companion_provider::join_local_phrases;
        use crate::recorder::AudioConsumer;

        let asr = CompanionDictationAsr::new(crate::asr::local::companion_models::CompanionModel::Paraformer);
        asr.consume_pcm_chunk(&vec![0; 50_000 * 32]);
        let owner = SessionId::new_v4();
        let mut visible = crate::speech_decision_kernel::RecordingPreviewController::default();
        visible.begin_session(owner);
        let first_text = "开始录音，今天的第一段文字已经出现在屏幕上。";
        assert!(visible.observe_provisional(owner, first_text).is_some());

        let (early_end, early_pcm, early_split) = local_preview_pcm(&asr, 0, 17_000);
        assert_eq!(early_end, 17_000);
        assert_eq!(early_pcm.len(), 17_000 * 32);
        assert!(!early_split);

        let (first_end, first_pcm, first_split) = local_preview_pcm(&asr, 0, 22_000);
        assert!(first_split);
        assert_eq!(first_pcm.len() as u64, first_end * 32);
        let (next_end, next_pcm, next_split) = local_preview_pcm(&asr, first_end, 22_000);
        assert!(!next_split);
        assert_eq!(next_end, 22_000);
        assert_eq!(next_pcm.len() as u64, (next_end - first_end) * 32);

        let second_text = "继续说第二段。";
        assert!(visible.observe_provisional(owner, second_text).is_none());
        let cumulative = join_local_phrases(first_text, second_text);
        assert_eq!(visible.observe_provisional(owner, &cumulative), Some(cumulative));
        let (third_end, third_pcm, third_split) = local_preview_pcm(&asr, next_end, 50_000);
        assert!(third_split);
        assert_eq!(third_pcm.len() as u64, (third_end - next_end) * 32);
    }

    #[test]
    fn device_early_write_uses_the_confirmed_wake_with_a_bounded_lead_in() {
        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        arm_automatic_wake_text_guard(inner, SessionId::new_v4(), "开始录音".into(), 0);
        let slot = inner.embedded_audio_automatic_wake_guard.lock();
        let wake = slot.as_ref();
        assert!(local_device_phrase_has_body("今天继续记录。", None));
        assert!(local_device_phrase_has_body("开始录音，今天继续记录。", wake));
        assert!(local_device_phrase_has_body("嗯，开始录音，今天继续记录。", wake));
        assert!(local_device_phrase_has_body("好，开始录音，今天继续记录。", wake));
        assert!(local_device_phrase_has_body("好了，开始录音，今天继续记录。", wake));
        assert!(!local_device_phrase_has_body("开始录音。", wake));
        assert!(!local_device_phrase_has_body("嗯。", wake));
        assert!(!local_device_phrase_has_body("好，开始录音。嗯。", wake));
        assert!(!local_device_phrase_has_body("别人说，开始录音，今天继续。", wake));
        assert!(!local_device_phrase_has_body("开始录，今天继续。", wake));
        assert!(!local_device_phrase_has_body("今天继续记录。", wake));
    }

    #[test]
    fn local_activation_proof_is_shared_by_preview_early_delivery_and_final() {
        use crate::transcript_boundary::LocalActivationTextEvidence;

        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let session = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, session, "开始录音".into(), 0);
        let recognized = "试一下，开始录音，继续说。";
        let unrelated = "另一句，开始录音，继续说。";
        {
            let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
            let guard = slot.as_mut().unwrap();
            assert!(!local_device_phrase_has_body(recognized, Some(guard)));
            guard.local_activation_text = LocalActivationTextEvidence::from_verifier_text(
                recognized, "开始录音",
            );
            assert!(!local_device_phrase_has_body(unrelated, Some(guard)));
            assert!(!local_device_phrase_has_body("试一下，开始录音。", Some(guard)));
            assert!(local_device_phrase_has_body(recognized, Some(guard)));
        }
        let source = "试一下，开始录音。继续说，正文里还可以提到开始录音。";
        let expected = "试一下，继续说，正文里还可以提到开始录音。";
        assert_eq!(filter_dictation_visual_preview_text(inner, session, source), expected);
        let resolved = resolve_automatic_wake_text(inner, session, source, false);
        assert!(resolved.activation_resolved);
        assert_eq!(resolved.text, expected);
        assert_eq!(pause_early_display_text(inner, session, source).as_deref(), Some(expected));
        assert!(!resolve_automatic_wake_text(inner, session, unrelated, false).activation_resolved);
        assert!(!resolve_automatic_wake_text(inner, SessionId::new_v4(), source, false).activation_resolved);
        assert!(LocalActivationTextEvidence::from_verifier_text(
            "试一下，开始录音，再说开始录音。", "开始录音",
        ).is_none());
    }

    #[test]
    fn retained_wake_replay_unlocks_the_real_body_and_preserves_later_mentions() {
        use crate::transcript_boundary::{LocalActivationTextEvidence, LocalWakeReplaySource};

        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        let source = LocalWakeReplaySource::from_pcm(&[2, 0, 3, 0]);
        let phrase = "前面一句，开始录音，正文可以再提开始录音。";
        arm_automatic_wake_text_guard(inner, owner, "开始录音".into(), 0);
        {
            let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
            let guard = slot.as_mut().unwrap();
            guard.local_wake_replay = Some(source);
            assert_eq!(local_device_phrase_body(phrase, Some(guard)), Err("wake_boundary_unmapped"));
        }
        let proof = LocalActivationTextEvidence::from_verifier_text("前面一句，开始录音。", "开始录音");
        assert!(proof.is_some());
        assert!(!finish_local_wake_replay(inner, SessionId::new_v4(), None, source, proof));
        assert!(finish_local_wake_replay(inner, owner, None, source, proof));
        // A verified interior command is removed while keeping the rest of the
        // already admitted owner's speech, including a later literal mention.
        let expected = "前面一句，正文可以再提开始录音。";
        assert_eq!(pause_early_display_text(inner, owner, phrase).as_deref(), Some(expected));
        let final_text = resolve_automatic_wake_text(inner, owner, phrase, false);
        assert!(final_text.activation_resolved);
        assert_eq!(final_text.text, expected);
    }

    #[test]
    fn leading_wake_revision_needs_the_verified_body_and_wake_head() {
        use crate::transcript_boundary::LocalActivationTextEvidence;

        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let session = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, session, "开始录音".into(), 0);
        let recognized = "开始录音，今天检查第二份报告。";
        let revised = "开始陆营，今天检查第二份报告，正文可以再提开始录音。";
        let expected = "今天检查第二份报告，正文可以再提开始录音。";
        {
            let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
            let guard = slot.as_mut().unwrap();
            assert_eq!(local_device_phrase_body(revised, Some(guard)), Err("wake_boundary_unmapped"));
            guard.local_activation_text =
                LocalActivationTextEvidence::from_verifier_text(recognized, "开始录音");
            assert!(local_device_phrase_has_body(revised, Some(guard)));
            assert_eq!(
                local_device_phrase_body("开始陆营，明天再检查第二份报告。", Some(guard)),
                Err("verified_wake_revision_conflict")
            );
            for unrelated in [
                "现在陆营，今天检查第二份报告。",
                "开始陆营，明天再检查第二份报告。",
                "开始陆营，先说别的，今天检查第二份报告。",
                "开始陆营，今天检查第二份报告，今天检查第二份报告。",
                "开始陆营。",
            ] {
                assert!(!local_device_phrase_has_body(unrelated, Some(guard)));
            }
        }
        assert_eq!(filter_dictation_visual_preview_text(inner, session, revised), expected);
        assert_eq!(pause_early_display_text(inner, session, revised).as_deref(), Some(expected));
        let final_text = resolve_automatic_wake_text(inner, session, revised, false);
        assert!(final_text.activation_resolved);
        assert_eq!(final_text.text, expected);
        assert!(!resolve_automatic_wake_text(inner, SessionId::new_v4(), revised, false).activation_resolved);
    }

    #[test]
    fn wake_only_replay_resolves_first_phrase_without_eating_later_words() {
        use crate::transcript_boundary::{LocalActivationTextEvidence, LocalWakeReplaySource};

        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, owner, "开始录音".into(), 0);
        let ledger = Arc::new(std::sync::Mutex::new(SourceAdmissionDependencyLedger::default()));
        register_embedded_source_integrity_ledger(inner, owner, &ledger);
        let proof = LocalActivationTextEvidence::from_verifier_text("开始录音。", "开始录音").unwrap();
        assert!(proof.needs_wake_only_replay());
        let source = LocalWakeReplaySource::from_pcm(&[0, 1, 2, 3]);
        assert!(source.matches(&[0, 1, 2, 3]));
        assert!(!source.matches(&[0, 1, 2, 4]));
        assert!(!source.matches(&[0, 1, 2, 3, 4, 5]));

        let text = "开始陆营，今天记录末词，也要保留开始陆营这几个字。";
        let expected = "今天记录末词，也要保留开始陆营这几个字。";
        inner.embedded_audio_automatic_wake_guard.lock().as_mut().unwrap().local_activation_text =
            Some(proof);
        assert_eq!(admit_local_device_phrase(inner, owner, true, text), Err("wake_prefix_or_body"));
        for unproven in ["开始录音。", "现在陆营。", "开始陆营之后", "现在陆营，开始陆营。"] {
            assert!(proof.with_replayed_prefix("开始录音", unproven).is_none());
        }
        let replay = proof.with_replayed_prefix("开始录音", "开始陆营。").unwrap();
        inner.embedded_audio_automatic_wake_guard.lock().as_mut().unwrap().local_activation_text =
            Some(replay);
        assert!(admit_local_device_phrase(inner, owner, true, text).is_ok());
        assert_eq!(pause_early_display_text(inner, owner, text).as_deref(), Some(expected));
        assert_eq!(filter_dictation_visual_preview_text(inner, owner, text), expected);
        assert_eq!(resolve_automatic_wake_text(inner, owner, text, false).text, expected);
        for untrusted in ["开始陆营。", "开始陆营今天记录。", "旁人说开始陆营，今天记录。"] {
            assert!(admit_local_device_phrase(inner, owner, true, untrusted).is_err());
        }
        assert!(!resolve_automatic_wake_text(inner, SessionId::new_v4(), text, false).activation_resolved);
    }

    #[test]
    fn wake_only_pause_keeps_replay_for_the_next_phrase() {
        use crate::transcript_boundary::{LocalActivationTextEvidence, LocalWakeReplaySource};

        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, owner, "开始录音".into(), 0);
        let proof = LocalActivationTextEvidence::from_verifier_text("开始录音。", "开始录音").unwrap();
        let replay = proof.with_replayed_prefix("开始录音", "开始陆营。").unwrap();
        let source = LocalWakeReplaySource::from_pcm(&[0, 1, 2, 3]);
        {
            let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
            let guard = slot.as_mut().unwrap();
            guard.local_activation_text = Some(proof);
            guard.local_wake_replay = Some(source);
        }
        let ledger = Arc::new(std::sync::Mutex::new(SourceAdmissionDependencyLedger::default()));
        register_embedded_source_integrity_ledger(inner, owner, &ledger);

        assert_eq!(admit_local_device_phrase(inner, owner, true, "开始陆营。"), Err("wake_prefix_or_body"));
        let different_pcm = LocalWakeReplaySource::from_pcm(&[0, 1, 2, 4]);
        assert!(!finish_local_wake_replay(inner, SessionId::new_v4(), Some(proof), source, Some(replay)));
        assert!(!finish_local_wake_replay(inner, owner, Some(proof), different_pcm, Some(replay)));
        assert!(finish_local_wake_replay(inner, owner, Some(proof), source, Some(replay)));
        assert!(!finish_local_wake_replay(inner, owner, Some(proof), source, Some(replay)));
        assert_eq!(admit_local_device_phrase(inner, owner, true, "开始陆营。"), Err("wake_prefix_or_body"));
        let next = "开始陆营，随后记下这次会议的末词。";
        let expected = "随后记下这次会议的末词。";
        assert!(admit_local_device_phrase(inner, owner, true, next).is_ok());
        assert_eq!(pause_early_display_text(inner, owner, next).as_deref(), Some(expected));
        assert_eq!(resolve_automatic_wake_text(inner, owner, next, false).text, expected);

        let next_owner = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, next_owner, "开始录音".into(), 0);
        {
            let mut slot = inner.embedded_audio_automatic_wake_guard.lock();
            let guard = slot.as_mut().unwrap();
            guard.local_activation_text = Some(proof);
            guard.local_wake_replay = Some(source);
            guard.stop_requested = true;
        }
        assert!(!finish_local_wake_replay(inner, next_owner, Some(proof), source, Some(replay)));
    }

    #[test]
    fn attached_terminal_body_can_write_without_repeating_the_wake_phrase() {
        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        arm_automatic_wake_text_guard(inner, owner, "开始录音".into(), 0);
        let ledger = Arc::new(std::sync::Mutex::new(SourceAdmissionDependencyLedger::default()));
        register_embedded_source_integrity_ledger(inner, owner, &ledger);
        let first_body = "今天继续记录。";
        assert_eq!(
            admit_local_device_phrase(inner, owner, true, first_body),
            Err("wake_prefix_or_body")
        );

        inner.embedded_audio_automatic_wake_guard.lock().as_mut().unwrap().terminal_body_attached =
            true;
        assert!(admit_local_device_phrase(inner, owner, true, first_body).is_ok());
        assert!(admit_local_device_phrase(inner, owner, true, "今天继续记录，明天汇总尾句。")
            .is_ok());
        for no_body in ["", "嗯。", "开始录。", "开始录音。", "好，开始录音。嗯。"] {
            assert_eq!(
                admit_local_device_phrase(inner, owner, true, no_body),
                Err("wake_prefix_or_body")
            );
        }
        assert_eq!(
            admit_local_device_phrase(inner, SessionId::new_v4(), true, first_body),
            Err("source_ledger_unavailable")
        );
    }

    #[test]
    fn preview_advances_with_speech_and_does_not_extend_in_silence() {
        let speech = LocalSpeechEvidence {
            state: LocalSpeechActivityState::Speech,
            analyzed_through_ms: 1_600,
            ..LocalSpeechEvidence::default()
        };
        assert_eq!(local_preview_end_ms(speech, 0), Some(1_600));
        assert_eq!(
            local_preview_end_ms(LocalSpeechEvidence { analyzed_through_ms: 800, ..speech }, 0),
            Some(800)
        );
        assert_eq!(
            local_preview_end_ms(LocalSpeechEvidence { analyzed_through_ms: 799, ..speech }, 0),
            None
        );
        assert_eq!(local_preview_end_ms(speech, 1_600), None);
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_ms: 5_000,
            last_detected_speech_end_ms: Some(3_000),
            ..speech
        };
        assert_eq!(local_preview_end_ms(quiet, 1_600), Some(3_250));
        assert_eq!(local_preview_end_ms(quiet, 3_250), None);
        assert_eq!(
            local_preview_end_ms(
                LocalSpeechEvidence {
                    state: LocalSpeechActivityState::PendingSpeech,
                    ..quiet
                },
                0
            ),
            None
        );
    }

    #[test]
    fn local_preview_refreshes_a_short_spoken_tail_once_at_the_pause() {
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            last_detected_speech_end_ms: Some(4_480),
            analyzed_through_ms: 4_729,
            ..Default::default()
        };
        assert_eq!(local_preview_end_ms(quiet, 4_200), None);
        let settled = LocalSpeechEvidence { analyzed_through_ms: 4_730, ..quiet };
        assert_eq!(local_preview_end_ms(settled, 4_200), Some(4_730));
        assert_eq!(local_preview_end_ms(settled, 4_480), None);
        assert_eq!(local_preview_end_ms(settled, 4_730), None);
        assert_eq!(
            local_preview_end_ms(LocalSpeechEvidence {
                state: LocalSpeechActivityState::PendingSpeech, ..settled
            }, 4_200),
            None
        );
    }

    #[tokio::test]
    #[ignore = "uses installed local recognizers and neutral PCM"]
    async fn native_short_local_preview_refreshes_words_at_a_pause() {
        use crate::asr::local::companion_models::{prepare, preview, CompanionModel};
        use crate::transcript_boundary::content_key;

        let pcm = std::fs::read(std::env::var_os("LISTENER_LIVE_PHRASE_REPLAY").unwrap()).unwrap();
        for model in [CompanionModel::Paraformer, CompanionModel::SenseVoice] {
            prepare(model).await.unwrap();
            let mut gained_words = false;
            for speech_end in [3_500, 4_200, 5_000, 5_700, 6_400, 7_100] {
                let previous_end = speech_end - 280;
                let padded_end = speech_end + LOCAL_PREVIEW_TAIL_MS;
                assert!(padded_end - previous_end < LOCAL_PREVIEW_STEP_MS);
                let evidence = LocalSpeechEvidence {
                    state: LocalSpeechActivityState::NonSpeech,
                    last_detected_speech_end_ms: Some(speech_end),
                    analyzed_through_ms: padded_end,
                    ..Default::default()
                };
                let end = local_preview_end_ms(evidence, previous_end).unwrap();
                let mut paused_pcm = pcm[..speech_end as usize * 32].to_vec();
                paused_pcm.resize(end as usize * 32, 0);
                let CompanionPreview::Decoded(before) =
                    preview(model, paused_pcm[..previous_end as usize * 32].to_vec()).await.unwrap()
                else { panic!("the isolated model was prepared"); };
                let began = Instant::now();
                let CompanionPreview::Decoded(after) = preview(model, paused_pcm).await.unwrap()
                else { panic!("the isolated model was prepared"); };
                let before = content_key(&before);
                let after = content_key(&after);
                if !before.is_empty() && after.starts_with(&before) && before != after {
                    println!(
                        "{model:?} short_pause previous_ms={previous_end} speech_end_ms={speech_end} last_preview_ms={end} decode_ms={} added_chars={}",
                        began.elapsed().as_millis(), after.chars().count() - before.chars().count(),
                    );
                    gained_words = true;
                    break;
                }
            }
            assert!(gained_words, "{model:?} never advanced on the shortened preview window");
        }
    }

    #[test]
    fn a_confirmed_short_quiet_window_seals_each_local_phrase_once() {
        assert_eq!(local_phrase_boundary(0, 0), None);
        assert_eq!(local_phrase_boundary(4_200, 0), Some(4_200));
        assert_eq!(local_phrase_boundary(4_200, 4_200), None);
        assert_eq!(local_phrase_boundary(4_200, 4_400), None);
        assert_eq!(local_phrase_boundary(4_650, 4_200), None);
        assert_eq!(local_phrase_boundary(8_200, 4_200), Some(8_200));
        let evidence = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            last_detected_speech_end_ms: Some(4_420),
            analyzed_through_ms: 5_200,
            ..Default::default()
        };
        assert_eq!(local_closed_short_tail(4_620, 4_200, evidence), Some(4_620));
        assert_eq!(local_closed_short_tail(4_620, 4_420, evidence), None);
        assert_eq!(local_closed_short_tail(4_620, 4_200, LocalSpeechEvidence {
            state: LocalSpeechActivityState::PendingSpeech, ..evidence
        }), None);
    }

    #[test]
    fn sealed_checkpoint_cannot_use_an_older_editor_receipt() {
        let mut endpoint = LocalDictationEndpoint::default();
        let first = endpoint.begin_editor_submission(2_400);
        endpoint.finish_editor_submission(first, 2_400, Some(Instant::now()));
        assert_eq!(endpoint.last_confirmed_end, Some(2_400));
        let second = endpoint.begin_editor_submission(3_000);
        endpoint.finish_editor_submission(first, 2_400, Some(Instant::now()));
        assert_eq!(endpoint.last_confirmed_end, None);
        endpoint.finish_editor_submission(second, 3_000, Some(Instant::now()));
        assert_eq!(endpoint.last_confirmed_end, Some(3_000));
    }

    #[tokio::test]
    #[ignore = "uses installed local recognizers and neutral PCM"]
    async fn native_early_local_preview_uses_the_same_spoken_opening() {
        use crate::asr::local::companion_models::{prepare, preview, CompanionModel};
        let pcm = std::fs::read(std::env::var_os("LISTENER_LIVE_PHRASE_REPLAY").unwrap()).unwrap();
        for model in [CompanionModel::Paraformer, CompanionModel::SenseVoice] {
            prepare(model).await.unwrap();
            let mut keys = Vec::new();
            for window in [LOCAL_PREVIEW_FIRST_AUDIO_MS, LOCAL_PREVIEW_INITIAL_RETRY_AUDIO_MS] {
                let began = Instant::now();
                let CompanionPreview::Decoded(text) =
                    preview(model, pcm[..(window as usize * 32)].to_vec()).await.unwrap()
                else { panic!("the isolated model was prepared"); };
                let key = crate::transcript_boundary::content_key(&text);
                println!("{model:?} window_ms={window} decode_ms={} chars={}", began.elapsed().as_millis(), key.chars().count());
                keys.push(key);
            }
            assert!(!keys[1].is_empty());
            let first: String = keys[0].chars().take(2).collect();
            assert!(first.is_empty() || keys[1].starts_with(&first));
        }
    }

    #[test]
    fn local_end_requires_fresh_complete_quiet_and_holds_pending_speech() {
        let now = Instant::now();
        let endpoint = LocalDictationEndpoint::default();
        let mut observation = LocalVadStopObservation::new(
            LocalSpeechEvidence {
                state: LocalSpeechActivityState::Speech,
                analyzed_through_ms: 2_000,
                last_detected_speech_end_ms: Some(2_000),
                revision: 1,
                activity_epoch: 1,
                ..LocalSpeechEvidence::default()
            },
            now,
        );
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_ms: 5_000,
            revision: 2,
            ..observation.evidence
        };
        observation.observe(quiet, now);
        assert!(local_dictation_stop_due(&endpoint, &observation, 5_020, now));
        assert!(!local_dictation_stop_due(&endpoint, &observation, 5_251, now));
        observation.observe(
            LocalSpeechEvidence {
                state: LocalSpeechActivityState::PendingSpeech,
                analyzed_through_ms: 5_030,
                revision: 3,
                activity_epoch: 2,
                ..quiet
            },
            now,
        );
        assert!(!local_dictation_stop_due(&endpoint, &observation, 5_040, now));
        let initial = LocalVadStopObservation::new(
            LocalSpeechEvidence {
                state: LocalSpeechActivityState::NonSpeech,
                analyzed_through_ms: 8_000,
                revision: 1,
                ..LocalSpeechEvidence::default()
            },
            now,
        );
        assert!(local_dictation_stop_due(&endpoint, &initial, 8_000, now));
    }

    #[test]
    fn automatic_local_stop_waits_for_already_captured_vad_frames() {
        use crate::asr::local::companion_models::CompanionModel;
        use crate::speech_vad_windows::VAD_WINDOW_SAMPLES;

        let now = Instant::now();
        let speech = LocalSpeechEvidence {
            state: LocalSpeechActivityState::Speech,
            analyzed_through_samples: 32_256,
            analyzed_through_ms: 2_016,
            last_detected_speech_end_ms: Some(2_016),
            revision: 1,
            activity_epoch: 1,
            ..Default::default()
        };
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_samples: 80_384,
            analyzed_through_ms: 5_024,
            revision: 2,
            ..speech
        };
        let frame = VAD_WINDOW_SAMPLES as u64;
        let pcm_end = quiet.analyzed_through_samples + 4 * frame;
        let capture = LocalDictationCapture {
            asr: Arc::new(CompanionDictationAsr::new(CompanionModel::Paraformer)),
            audio: Mutex::new(LocalDictationAudio {
                activity: LocalSpeechActivity::disabled(),
                captured_samples: pcm_end,
                sealed: false,
            }),
            evidence: Arc::new(Mutex::new(quiet)),
            provisional_receipt: Mutex::new(None),
            endpoint: Mutex::new(LocalDictationEndpoint::default()),
            preview_basis: Mutex::new(LocalPreviewBasis::default()),
        };
        let mut observation = LocalVadStopObservation::new(speech, now);
        observation.observe(quiet, now);
        assert!(local_dictation_stop_due(
            &capture.endpoint.lock(), &observation, pcm_end / 16, now
        ));
        let premature = claim_local_quiet_stop(&capture, &mut observation, || Some("stop"));
        assert_eq!(premature, None, "quiet from 128 ms earlier must not authorize STOP");

        *capture.evidence.lock() = LocalSpeechEvidence {
            state: LocalSpeechActivityState::PendingSpeech,
            analyzed_through_samples: pcm_end,
            analyzed_through_ms: pcm_end / 16,
            pending_speech_start_ms: Some(5_056),
            revision: 3,
            activity_epoch: 2,
            ..quiet
        };
        assert!(claim_local_quiet_stop(&capture, &mut observation, || Some(())).is_none());

        let mut observation = LocalVadStopObservation::new(speech, now);
        let mut still_quiet = LocalSpeechEvidence { revision: 3, ..quiet };
        *capture.evidence.lock() = still_quiet;
        capture.audio.lock().captured_samples = quiet.analyzed_through_samples + frame;
        assert!(claim_local_quiet_stop(&capture, &mut observation, || Some(())).is_none());
        capture.audio.lock().captured_samples -= 1;
        assert_eq!(claim_local_quiet_stop(&capture, &mut observation, || Some(())), Some(()));
        still_quiet.analyzed_through_samples += frame;
        still_quiet.analyzed_through_ms = still_quiet.analyzed_through_samples / 16;
        still_quiet.revision += 1;
        *capture.evidence.lock() = still_quiet;
        assert!(claim_local_quiet_stop(&capture, &mut observation, || Some(())).is_none());
    }

    #[test]
    fn local_stop_waits_three_seconds_after_the_last_preview_and_editor_receipt() {
        let start = Instant::now();
        let speech = LocalSpeechEvidence {
            state: LocalSpeechActivityState::Speech,
            analyzed_through_ms: 14_766,
            last_detected_speech_end_ms: Some(14_766),
            revision: 1, activity_epoch: 1,
            ..Default::default()
        };
        let mut observation = LocalVadStopObservation::new(speech, start);
        let mut endpoint = LocalDictationEndpoint::default();
        let confirmed_at = start + Duration::from_millis(690);
        let submission = endpoint.begin_editor_submission(14_766);
        let audio_is_quiet_at = confirmed_at + Duration::from_millis(1_739);
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_ms: 17_928,
            revision: 2,
            ..speech
        };
        observation.observe(quiet, audio_is_quiet_at);
        assert!(!local_dictation_stop_due(&endpoint, &observation, 17_928, audio_is_quiet_at));
        endpoint.finish_editor_submission(submission, 14_766, Some(confirmed_at));
        assert!(!local_dictation_stop_due(&endpoint, &observation, 17_928, audio_is_quiet_at));

        let due = confirmed_at + Duration::from_secs(3);
        let before_due = due - Duration::from_millis(1);
        observation.observe(LocalSpeechEvidence { analyzed_through_ms: 19_200, revision: 3, ..quiet }, before_due);
        assert!(!local_dictation_stop_due(&endpoint, &observation, 19_200, before_due));
        assert!(local_dictation_stop_due(&endpoint, &observation, 19_200, due));
        let only_preview = LocalDictationEndpoint { last_preview: Some(confirmed_at), ..Default::default() };
        assert!(!local_dictation_stop_due(&only_preview, &observation, 19_200, before_due));
        assert!(local_dictation_stop_due(&only_preview, &observation, 19_200, due));
    }

    #[tokio::test]
    async fn computer_microphone_does_not_stop_the_connected_listener() {
        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        {
            let mut state = inner.state.lock();
            state.session_id = owner;
            state.phase = SessionPhase::Listening;
            state.computer_microphone = true;
        }
        register_embedded_ble_cancel_flag(inner, &Arc::new(AtomicBool::new(false)));
        assert!(!request_embedded_ble_recording_stop_from_host(inner, "test_mouse_stop")
            .await.unwrap());
        assert_eq!(inner.state.lock().phase, SessionPhase::Listening);
    }

    #[tokio::test]
    async fn local_device_wake_requests_one_firmware_stop_after_confirmed_quiet() {
        let coordinator = crate::coordinator::Coordinator::new();
        let inner = &coordinator.inner;
        let owner = SessionId::new_v4();
        let embedded_session_id = 42;
        {
            let mut state = inner.state.lock();
            state.session_id = owner;
            state.phase = SessionPhase::Listening;
        }
        register_embedded_ble_cancel_flag(inner, &Arc::new(AtomicBool::new(false)));
        {
            let mut lifecycle = inner.recording_lifecycle.lock();
            assert!(lifecycle.begin_candidate(embedded_session_id));
            assert!(lifecycle.promote_candidate_to_owner(embedded_session_id, owner));
        }

        let capture = LocalDictationCapture::new(Arc::new(CompanionDictationAsr::new(crate::asr::local::companion_models::CompanionModel::Paraformer)));
        let speech = LocalSpeechEvidence {
            state: LocalSpeechActivityState::Speech,
            analyzed_through_ms: 2_000,
            analyzed_through_samples: 32_000,
            last_detected_speech_end_ms: Some(2_000),
            revision: 1,
            activity_epoch: 1,
            ..Default::default()
        };
        let mut observation = LocalVadStopObservation::new(speech, Instant::now());
        capture.audio.lock().captured_samples = 5_020 * 16;
        let quiet = LocalSpeechEvidence {
            state: LocalSpeechActivityState::NonSpeech,
            analyzed_through_ms: 5_000,
            analyzed_through_samples: 80_000,
            revision: 2,
            ..speech
        };
        *capture.evidence.lock() = LocalSpeechEvidence {
            state: LocalSpeechActivityState::PendingSpeech,
            ..quiet
        };
        assert!(!request_local_embedded_quiet_stop(inner, owner, &capture, &mut observation)
            .await
            .unwrap());
        *capture.evidence.lock() = LocalSpeechEvidence { revision: 3, ..quiet };
        assert!(!request_local_embedded_quiet_stop(inner, owner, &capture, &mut observation)
            .await
            .unwrap());
        capture.audio.lock().captured_samples = 8_020 * 16;
        *capture.evidence.lock() = LocalSpeechEvidence {
            analyzed_through_ms: 8_000,
            analyzed_through_samples: 128_000,
            revision: 4,
            ..quiet
        };
        assert!(!request_local_embedded_quiet_stop(inner, SessionId::new_v4(), &capture, &mut observation)
            .await
            .unwrap());
        assert!(request_local_embedded_quiet_stop(inner, owner, &capture, &mut observation)
            .await
            .unwrap());
        assert!(!request_local_embedded_quiet_stop(inner, owner, &capture, &mut observation)
            .await
            .unwrap());
        assert_eq!(inner.state.lock().phase, SessionPhase::Listening);
    }
}
