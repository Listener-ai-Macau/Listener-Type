use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{oneshot, Notify, Semaphore, SemaphorePermit};

use crate::asr::volcengine::{LocalSpeechActivityState, LocalSpeechEvidence};
use crate::insertion::{PasteReceiptHandle, PasteReceiptOutcome, PasteReceiptPoll, PasteReceiptProof};
use crate::personal_vad::LocalTailPresence;

use super::super::companion_models::{self, CompanionModel, CompanionPreview};
use super::CompanionDictationAsr;

const SAMPLES_PER_MS: usize = 16;
const REFERENCE_SAMPLES: usize = 3_200 * SAMPLES_PER_MS;
const CHUNK_SAMPLES: usize = 160 * SAMPLES_PER_MS;
const ENERGY_FRAME_SAMPLES: usize = 20 * SAMPLES_PER_MS;
const CONTEXT_MS: [usize; 3] = [800, 1_200, 1_600];
const CONTEXT_SAMPLES: usize = CONTEXT_MS[2] * SAMPLES_PER_MS;
const TRAILING_CONTEXT_SAMPLES: usize = 200 * SAMPLES_PER_MS;
const POLL_INTERVAL: Duration = Duration::from_millis(40);
static REVIEW_LANE: Semaphore = Semaphore::const_new(1);

#[derive(Default)]
pub(super) struct LocalTailRecovery {
    pending: Mutex<Option<PendingReview>>,
}

struct PendingReview {
    checkpoint: usize,
    cancelled: Arc<AtomicBool>,
    owner_verified_through: Arc<AtomicUsize>,
    cancelled_signal: Arc<Notify>,
    result: Option<oneshot::Receiver<Option<ReviewedSuffix>>>,
}

impl Drop for PendingReview {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.cancelled_signal.notify_one();
    }
}

struct ReviewedSuffix {
    source_end: usize,
    text: String,
}

impl LocalTailRecovery {
    pub(super) fn start(
        &self,
        asr: &Arc<CompanionDictationAsr>,
        start_ms: u64,
        end_ms: u64,
        committed_text: &str,
        activity: Arc<Mutex<LocalSpeechEvidence>>,
        mut receipt: PasteReceiptHandle,
    ) {
        let mut pending = self.pending.lock();
        pending.take();
        if end_ms.saturating_sub(start_ms) < 3_200 {
            return;
        }
        let checkpoint = end_ms as usize * SAMPLES_PER_MS;
        let prefix = Arc::downgrade(asr);
        let accepted_ending: String = committed_text.chars().rev().take(128)
            .collect::<Vec<_>>().into_iter().rev().collect();
        let cancelled = Arc::new(AtomicBool::new(false));
        let retire = Arc::clone(&cancelled);
        let (sender, result) = oneshot::channel();
        let owner_verified_through = Arc::new(AtomicUsize::new(0));
        *pending = Some(PendingReview {
            checkpoint,
            cancelled,
            owner_verified_through: Arc::clone(&owner_verified_through),
            cancelled_signal: Arc::new(Notify::new()),
            result: Some(result),
        });
        tokio::spawn(async move {
            loop {
                if retire.load(Ordering::Acquire) { return; }
                match receipt.try_take() {
                    PasteReceiptPoll::Ready(completion) if matches!(completion.outcome,
                        PasteReceiptOutcome::Confirmed(PasteReceiptProof::ExactEdit
                            | PasteReceiptProof::WholePayloadDocument | PasteReceiptProof::CaretEdit)) => break,
                    PasteReceiptPoll::Pending => tokio::time::sleep(POLL_INTERVAL).await,
                    _ => return,
                }
            }
            let suffix = review_undelivered_audio(
                prefix, &retire, checkpoint, &accepted_ending, &activity, &owner_verified_through,
            ).await;
            let _ = sender.send(suffix);
        });
    }

    pub(super) fn has_verified_extension(&self, delivered: u64, decoded_end: u64, captured: u64) -> bool {
        self.pending.lock().as_ref().is_some_and(|review| {
            let verified = review.owner_verified_through.load(Ordering::Acquire) as u64;
            review.checkpoint as u64 == delivered && decoded_end < verified && verified <= captured
        })
    }

    pub(super) async fn finish(
        &self,
        delivered: u64,
        decoded_end: u64,
        captured: u64,
        deadline: tokio::time::Instant,
    ) -> Option<String> {
        let (mut result, verified, cancelled) = {
            let mut pending = self.pending.lock();
            let review = pending.as_mut()?;
            if review.checkpoint as u64 != delivered {
                return None;
            }
            (
                review.result.take()?,
                Arc::clone(&review.owner_verified_through),
                Arc::clone(&review.cancelled_signal),
            )
        };
        let pending = match result.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => {
                let verified = verified.load(Ordering::Acquire) as u64;
                if verified <= decoded_end || verified > captured {
                    return None;
                }
                // Speech from this owner has already been established. Use
                // only the time remaining in this capture's normal final wait.
                tokio::select! {
                    bounded = tokio::time::timeout_at(deadline, result) => bounded.ok()?.ok()?,
                    _ = cancelled.notified() => None,
                }
            }
            Err(oneshot::error::TryRecvError::Closed) => None,
        };
        let suffix = pending?;
        let source_end = suffix.source_end as u64;
        (decoded_end < source_end && source_end <= captured).then_some(suffix.text)
    }

    pub(super) fn retire(&self) {
        self.pending.lock().take();
    }
}

async fn review_undelivered_audio(
    capture: Weak<CompanionDictationAsr>,
    cancelled: &Arc<AtomicBool>,
    checkpoint: usize,
    accepted_ending: &str,
    activity: &Mutex<LocalSpeechEvidence>,
    owner_verified_through: &AtomicUsize,
) -> Option<ReviewedSuffix> {
    let still_needed = || {
        let evidence = activity.lock();
        matches!(evidence.state, LocalSpeechActivityState::NonSpeech | LocalSpeechActivityState::PendingSpeech)
            && evidence.last_detected_speech_end_ms.is_some_and(|end| end <= (checkpoint / SAMPLES_PER_MS) as u64)
            && !cancelled.load(Ordering::Acquire)
    };
    let from = checkpoint / CHUNK_SAMPLES * CHUNK_SAMPLES;
    let through = from + (LocalTailPresence::WINDOW_CHUNKS + 1) * CHUNK_SAMPLES;
    let mut probe_end = checkpoint + ENERGY_FRAME_SAMPLES * 12;
    let onset = loop {
        if probe_end > through || !still_needed() { return None; }
        if let Some(probe) = capture.upgrade()?.audio_samples(checkpoint, probe_end) {
            if let Some(onset) = onset_after_quiet_gap(&probe) {
                break checkpoint + onset;
            }
            probe_end += ENERGY_FRAME_SAMPLES * 4;
        } else {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    let _lane = wait_for_review_lane(&REVIEW_LANE, &still_needed).await?;
    let prefix = capture.upgrade()?.audio_samples(checkpoint - REFERENCE_SAMPLES, checkpoint)?;
    let preceding = prefix[prefix.len() - CONTEXT_SAMPLES * 2..].to_vec();
    let verified_source = async {
        let preparation_cancel = Arc::clone(cancelled);
        let detector = tokio::task::spawn_blocking(move || {
            LocalTailPresence::prepare(&prefix, &preparation_cancel)
        }).await.ok().flatten()?;
        let mut audio = loop {
            if !still_needed() { return None; }
            if let Some(pcm) = capture.upgrade()?.audio_samples(from, through) {
                break pcm;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let scoring_cancel = Arc::clone(cancelled);
        let relative_end = tokio::task::spawn_blocking(move || {
            detector.last_common_chunk(&mut audio, (checkpoint - from) * 2, &scoring_cancel)
        }).await.ok().flatten()?;
        let positive_end = from + relative_end / 2;
        if positive_end <= onset || !still_needed() { return None; }
        Some((positive_end + TRAILING_CONTEXT_SAMPLES).min(through))
    };
    // These contexts end at the already confirmed edit. Calculate them while
    // the owner model is checking the uncommitted audio.
    let (source_end, prefix_contexts) = tokio::join!(
        verified_source,
        prepare_prefix_contexts(&preceding, cancelled),
    );
    let source_end = source_end?;
    let context = capture.upgrade()?.audio_samples(checkpoint - CONTEXT_SAMPLES, source_end)?;
    owner_verified_through.store(source_end, Ordering::Release);
    let text = decode_consistent_suffix(&context, accepted_ending, cancelled, prefix_contexts).await?;
    Some(ReviewedSuffix { source_end, text })
}

// A canceled recording may still be finishing native model initialization.
// Retrying the lane must remain tied to the current uncommitted audio.
async fn wait_for_review_lane<'a>(
    lane: &'a Semaphore,
    still_needed: impl Fn() -> bool,
) -> Option<SemaphorePermit<'a>> {
    let acquire = lane.acquire();
    tokio::pin!(acquire);
    while still_needed() {
        tokio::select! {
            permit = &mut acquire => {
                return permit.ok().filter(|_| still_needed());
            }
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
    None
}

fn onset_after_quiet_gap(pcm: &[u8]) -> Option<usize> {
    // Use source energy only to avoid starting an identity model on silence.
    // The energy rise never authorizes a token or replaces the speaker check.
    let mut last_raw = 0.0f64;
    let mut filtered = 0.0f64;
    let levels: Vec<_> = pcm.chunks_exact(ENERGY_FRAME_SAMPLES * 2).map(|frame| {
        let power = frame.chunks_exact(2).map(|pair| {
            let raw = f64::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0;
            filtered = 0.982 * (filtered + raw - last_raw);
            last_raw = raw;
            filtered * filtered
        }).sum::<f64>();
        (power / ENERGY_FRAME_SAMPLES as f64).sqrt()
    }).collect();
    if levels.len() < 12 { return None; }
    let mut head = levels[..6].to_vec();
    head.sort_unstable_by(f64::total_cmp);
    let floor = (head[2] + head[3]) * 0.5;
    let high = (head[4] + head[5]) * 0.5;
    if high > 0.00018f64.max(2.5 * floor) { return None; }
    let threshold = 0.00012f64.max(2.5 * floor).max(1.65 * high);
    (6..levels.len() - 3).find(|i| {
        levels[*i] > threshold && levels[*i..*i + 4].iter().filter(|&&r| r > threshold).count() >= 3
    }).map(|i| i * ENERGY_FRAME_SAMPLES)
}

async fn prepare_prefix_contexts(
    preceding: &[u8],
    cancelled: &AtomicBool,
) -> [Option<String>; 2] {
    let mut prepared = [None, None];
    for (&duration, result) in CONTEXT_MS.iter().zip(&mut prepared) {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let start = preceding.len() - duration * SAMPLES_PER_MS * 2;
        let Ok(CompanionPreview::Decoded(text)) = companion_models::preview(
            CompanionModel::Paraformer, preceding[start..].to_vec(),
        ).await else { break; };
        *result = Some(text);
    }
    prepared
}

async fn decode_consistent_suffix(
    context: &[u8],
    committed_text: &str,
    cancelled: &AtomicBool,
    prepared: [Option<String>; 2],
) -> Option<String> {
    let committed = spoken_key(committed_text);
    let boundary = CONTEXT_SAMPLES * 2;
    let mut agreement: Option<String> = None;
    let mut prepared = prepared.into_iter();
    for duration in CONTEXT_MS {
        let start = boundary - duration * SAMPLES_PER_MS * 2;
        if cancelled.load(Ordering::Acquire) { return None; }
        let before = match prepared.next().flatten() {
            Some(before) => before,
            None => {
                let CompanionPreview::Decoded(before) = companion_models::preview(
                    CompanionModel::Paraformer, context[start..boundary].to_vec(),
                ).await.ok()? else { return None; };
                before
            }
        };
        if !committed.ends_with(&spoken_key(&before)) { continue; }
        if cancelled.load(Ordering::Acquire) { return None; }
        let CompanionPreview::Decoded(with_tail) = companion_models::preview(
            CompanionModel::Paraformer, context[start..].to_vec(),
        ).await.ok()? else { return None };
        let Some(suffix) = exact_context_suffix(&before, &with_tail) else { continue };
        let key = spoken_key(suffix);
        if agreement.as_ref() == Some(&key) {
            return Some(suffix.to_owned());
        }
        // Different plausible changes indicate an unstable seam.
        if agreement.is_some() { return None; }
        agreement = Some(key);
    }
    None
}

fn spoken_key(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn exact_context_suffix<'a>(before: &str, after: &'a str) -> Option<&'a str> {
    let prefix = spoken_key(before);
    let after_key = spoken_key(after);
    if prefix.is_empty() || !after_key.starts_with(&prefix) || after_key == prefix { return None; }
    let prefix_chars = prefix.chars().count();
    let mut consumed = 0;
    for (offset, ch) in after.char_indices().filter(|(_, ch)| ch.is_alphanumeric()) {
        if consumed == prefix_chars {
            if ch.is_ascii_alphanumeric()
                && after[..offset].chars().next_back().is_some_and(|prev| prev.is_ascii_alphanumeric())
            {
                return None;
            }
            return Some(after[offset..].trim());
        }
        consumed += ch.to_lowercase().count();
    }
    None
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn active_following_recording_can_wait_for_the_previous_review_to_release_its_lane() {
        let lane = Semaphore::new(1);
        let earlier = lane.acquire().await.unwrap();
        let following = wait_for_review_lane(&lane, || true);
        tokio::pin!(following);
        assert!(tokio::time::timeout(Duration::from_millis(15), &mut following).await.is_err());
        drop(earlier);
        let resumed = tokio::time::timeout(Duration::from_secs(1), &mut following).await.unwrap();
        assert!(resumed.is_some());
    }

    #[tokio::test]
    async fn stop_retires_a_later_recording_while_it_is_still_waiting_for_review() {
        let lane = Semaphore::new(1);
        let earlier = lane.acquire().await.unwrap();
        let current = AtomicBool::new(true);
        let waiting = wait_for_review_lane(&lane, || current.load(Ordering::Acquire));
        tokio::pin!(waiting);
        assert!(tokio::time::timeout(Duration::from_millis(15), &mut waiting).await.is_err());
        current.store(false, Ordering::Release);
        assert!(tokio::time::timeout(Duration::from_secs(1), &mut waiting).await.unwrap().is_none());
        drop(earlier);
        assert!(lane.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn review_withdrawn_before_allowing_its_turn_does_not_take_the_lane() {
        let lane = Semaphore::new(1);
        let earlier = lane.acquire().await.unwrap();
        let current = AtomicBool::new(true);
        let waiting = wait_for_review_lane(&lane, || current.load(Ordering::Acquire));
        tokio::pin!(waiting);
        assert!(tokio::time::timeout(Duration::from_millis(15), &mut waiting).await.is_err());
        current.store(false, Ordering::Release);
        drop(earlier);
        assert!(waiting.await.is_none());
        assert!(lane.try_acquire().is_ok());
    }

    use super::*;
    use crate::asr::local::companion_provider::FinalSpeechCoverage;
    use crate::recorder::AudioConsumer;

    #[test]
    fn exact_context_suffix_uses_committed_lexical_boundary() {
        assert_eq!(exact_context_suffix("一个电子。", "一个电子组成。"), Some("组成。"));
        assert_eq!(exact_context_suffix("great inter", "great internal conflict"), None);
        assert_eq!(exact_context_suffix("looks great", "looks wrong today"), None);
        assert_eq!(exact_context_suffix("looks great", "looks great."), None);
        assert_eq!(exact_context_suffix("a good note", "a good note today"), Some("today"));
    }

    #[tokio::test]
    async fn tail_candidate_will_not_block_an_immediate_stop() {
        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        let captured = 64_000;
        let delivered = 51_200;
        asr.consume_pcm_chunk(&vec![0; captured * 2]);
        {
            let mut prefix = asr.local_phrase_prefix.lock().await;
            prefix.end_ms = 3_200;
            prefix.raw_text = "保留已写入的正文。".into();
        }
        let (_unfinished, result) = oneshot::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        *asr.tail_recovery.pending.lock() = Some(PendingReview {
            checkpoint: delivered,
            cancelled: Arc::clone(&cancelled),
            owner_verified_through: Arc::new(AtomicUsize::new(0)),
            cancelled_signal: Arc::new(Notify::new()),
            result: Some(result),
        });
        let (seal, coverage) = oneshot::channel();
        seal.send(FinalSpeechCoverage {
            analyzed_from: 0, analyzed_through: captured as u64,
            last_possible_speech_end: Some(delivered as u64),
        }).unwrap();
        let finalized = tokio::time::timeout(Duration::from_millis(100),
            asr.transcribe(Some(coverage), Duration::from_secs(5))).await.unwrap().unwrap();
        assert_eq!(finalized.text, "保留已写入的正文。");
        assert!(cancelled.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn tail_review_can_read_sealed_pcm_during_final_coverage() {
        use crate::recorder::AudioConsumer;
        use super::super::{FinalSpeechCoverage, LocalPhrasePrefix};
        use super::*;

        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        let checkpoint = 4_000 * SAMPLES_PER_MS;
        let captured = checkpoint + SAMPLES_PER_MS * 900;
        let prefix = "一个电子";
        let tail = "组成";
        let pcm: Vec<u8> = (0..captured)
            .flat_map(|sample| ((sample % 1_000) as i16 - 500).to_le_bytes())
            .collect();
        asr.consume_pcm_chunk(&pcm);
        *asr.local_phrase_prefix.lock().await = LocalPhrasePrefix {
            end_ms: 4_000,
            raw_text: prefix.to_owned(),
        };
        let (review_sender, result) = oneshot::channel();
        *asr.tail_recovery.pending.lock() = Some(PendingReview {
            checkpoint,
            cancelled: Arc::new(AtomicBool::new(false)),
            owner_verified_through: Arc::new(AtomicUsize::new(0)),
            cancelled_signal: Arc::new(Notify::new()),
            result: Some(result),
        });

        let (coverage_sender, coverage) = oneshot::channel();
        let mut finalizing = Box::pin(asr.transcribe(Some(coverage), Duration::from_secs(5)));
        tokio::select! {
            biased;
            _ = &mut finalizing => panic!("finalized before its coverage receipt"),
            _ = std::future::ready(()) => {}
        }
        assert!(asr.preview_pcm(4_000, 200).is_empty());
        let source_start = checkpoint - CONTEXT_SAMPLES;
        let source_end = checkpoint + SAMPLES_PER_MS * 700;
        // Simulate an already admitted reviewer resuming its bounded read.
        // The recognizer and speaker check are independent native fixture gates.
        let suffix = asr.audio_samples(source_start, source_end)
            .filter(|observed| observed == &pcm[source_start * 2..source_end * 2])
            .map(|_| ReviewedSuffix { source_end, text: tail.to_owned() });
        review_sender.send(suffix).ok().unwrap();
        coverage_sender.send(FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: captured as u64,
            last_possible_speech_end: Some(checkpoint as u64),
        }).unwrap();
        let result = finalizing.await.unwrap();
        assert_eq!(result.text, format!("{prefix}{tail}"), "sealed PCM must stay readable to an in-flight review");
        assert_eq!(result.duration_ms, 4_900);
        assert!(asr.audio_samples(source_start, source_end).is_none());
    }

    #[tokio::test]
    async fn owner_verified_suffix_uses_only_the_remaining_coverage_budget() {
        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        let checkpoint = 4_000 * SAMPLES_PER_MS;
        let captured = checkpoint + 400 * SAMPLES_PER_MS;
        asr.consume_pcm_chunk(&vec![42; captured * 2]);
        *asr.local_phrase_prefix.lock().await = super::super::LocalPhrasePrefix {
            end_ms: 4_000,
            raw_text: "一个电子".to_owned(),
        };
        let (review_sender, result) = oneshot::channel();
        *asr.tail_recovery.pending.lock() = Some(PendingReview {
            checkpoint,
            cancelled: Arc::new(AtomicBool::new(false)),
            /* existing owner evidence, absorbed by the experimental finalizer */
            owner_verified_through: Arc::new(AtomicUsize::new(captured)), cancelled_signal: Arc::new(Notify::new()), result: Some(result),
        });
        let (coverage_sender, coverage) = oneshot::channel();
        coverage_sender.send(FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: captured as u64,
            last_possible_speech_end: Some(checkpoint as u64),
        }).unwrap();
        let mut finalizing = Box::pin(asr.transcribe(Some(coverage), Duration::from_secs(5)));
        tokio::select! {
            biased;
            _ = &mut finalizing => panic!("quiet VAD retired a proven owner's pending suffix"),
            _ = std::future::ready(()) => {}
        }
        assert!(review_sender.send(Some(ReviewedSuffix {
            source_end: captured,
            text: "组成".to_owned(),
        })).is_ok());
        assert_eq!(finalizing.await.unwrap().text, "一个电子组成");
    }

    #[tokio::test]
    async fn owner_budget_keeps_unverified_audio_out_and_releases_at_the_original_deadline() {
        let delivered = 4_000 * SAMPLES_PER_MS;
        let captured = delivered + 300 * SAMPLES_PER_MS;
        for verified in [0, delivered, captured + 1] {
            let recovery = LocalTailRecovery::default();
            let (_sender, result) = oneshot::channel();
            *recovery.pending.lock() = Some(PendingReview {
                checkpoint: delivered,
                cancelled: Arc::new(AtomicBool::new(false)),
                owner_verified_through: Arc::new(AtomicUsize::new(verified)),
                cancelled_signal: Arc::new(Notify::new()),
                result: Some(result),
            });
            let now = tokio::time::Instant::now();
            assert!(tokio::time::timeout(Duration::from_millis(80),
                recovery.finish(delivered as u64, delivered as u64, captured as u64, now + Duration::from_secs(1)))
                .await.unwrap().is_none());
        }

        let recovery = LocalTailRecovery::default();
        let (_sender, result) = oneshot::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        *recovery.pending.lock() = Some(PendingReview {
            checkpoint: delivered,
            cancelled: Arc::clone(&cancelled),
            owner_verified_through: Arc::new(AtomicUsize::new(captured)),
            cancelled_signal: Arc::new(Notify::new()),
                result: Some(result),
        });
        let now = tokio::time::Instant::now();
        assert!(tokio::time::timeout(Duration::from_millis(120),
            recovery.finish(delivered as u64, delivered as u64, captured as u64, now + Duration::from_millis(20)))
            .await.unwrap().is_none());
        recovery.retire();
        assert!(cancelled.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancel_wakes_finalization_during_an_owner_verified_suffix() {
        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        let delivered = 4_000 * SAMPLES_PER_MS;
        let captured = delivered + 400 * SAMPLES_PER_MS;
        asr.consume_pcm_chunk(&vec![42; captured * 2]);
        *asr.local_phrase_prefix.lock().await = super::super::LocalPhrasePrefix {
            end_ms: 4_000,
            raw_text: "一个电子".to_owned(),
        };
        let (sender, result) = oneshot::channel();
        *asr.tail_recovery.pending.lock() = Some(PendingReview {
            checkpoint: delivered,
            cancelled: Arc::new(AtomicBool::new(false)),
            cancelled_signal: Arc::new(Notify::new()),
            owner_verified_through: Arc::new(AtomicUsize::new(captured)),
            result: Some(result),
        });
        let (coverage_sender, coverage) = oneshot::channel();
        coverage_sender.send(FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: captured as u64,
            last_possible_speech_end: Some(delivered as u64),
        }).unwrap();
        let mut finalizing = Box::pin(asr.transcribe(Some(coverage), Duration::from_secs(5)));
        tokio::select! {
            biased;
            _ = &mut finalizing => panic!("owner comparison completed before cancellation"),
            _ = std::future::ready(()) => {}
        }
        asr.cancel();
        assert!(tokio::time::timeout(Duration::from_millis(80), finalizing).await.unwrap().is_err());
        assert!(sender.send(Some(ReviewedSuffix { source_end: captured, text: "已取消尾字".to_string() })).is_err());
    }
}
