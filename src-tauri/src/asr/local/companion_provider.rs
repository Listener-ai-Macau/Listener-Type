use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use anyhow::Result;
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::asr::RawTranscript;
use super::companion_models::CompanionModel;

#[path = "companion_tail_recovery.rs"]
mod tail_recovery;
use tail_recovery::LocalTailRecovery;

#[derive(Clone, Default)]
pub(crate) struct LocalPhrasePrefix {
    pub end_ms: u64,
    pub raw_text: String,
}

pub(crate) fn join_local_phrases(prefix: &str, phrase: &str) -> String {
    let mut joined = String::with_capacity(prefix.len() + phrase.len() + 1);
    joined.push_str(prefix);
    append_local_phrase(&mut joined, phrase);
    joined
}

pub(crate) fn append_local_phrase(joined: &mut String, phrase: &str) {
    if joined.chars().next_back().zip(phrase.chars().next()).is_some_and(|(left, right)| {
        left.is_ascii() && !left.is_whitespace() && right.is_ascii_alphanumeric()
    }) {
        joined.push(' ');
    }
    joined.push_str(phrase);
}

pub(crate) struct CompanionDictationAsr {
    pub(crate) model: CompanionModel,
    pub(crate) local_phrase_prefix: tokio::sync::Mutex<LocalPhrasePrefix>,
    buffer: Mutex<LocalCaptureAudio>,
    sealed_phrase_decode: Mutex<Option<SealedPhraseDecode>>,
    cancel_generation: AtomicU64,
    tail_recovery: LocalTailRecovery,
}

struct SealedPhraseDecode {
    samples: std::ops::Range<u64>,
    text: String,
}

enum LocalCaptureAudio {
    Recording(Vec<u8>),
    Sealed(Weak<Vec<u8>>),
    Released,
}

impl LocalCaptureAudio {
    fn recording(&self) -> &[u8] {
        match self {
            Self::Recording(pcm) => pcm,
            Self::Sealed(_) | Self::Released => &[],
        }
    }
}

const FINAL_SPEECH_CONTEXT_SAMPLES: u64 = 3_200;
const FINAL_SPEECH_COVERAGE_GRACE: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Clone, Copy, Debug)]
pub(crate) struct FinalSpeechCoverage {
    pub(crate) analyzed_from: u64,
    pub(crate) analyzed_through: u64,
    pub(crate) last_possible_speech_end: Option<u64>,
}

impl FinalSpeechCoverage {
    pub(crate) fn decode_end(self, delivered: u64, captured: u64) -> u64 {
        // A retired analysis generation or an incomplete seal cannot certify a gap.
        if self.analyzed_from > delivered || self.analyzed_through != captured {
            return captured;
        }
        match self.last_possible_speech_end {
            Some(end) if end > delivered => end
                .saturating_add(FINAL_SPEECH_CONTEXT_SAMPLES)
                .min(captured),
            _ => delivered,
        }
    }
}

impl CompanionDictationAsr {
    pub(crate) fn new(model: CompanionModel) -> Self {
        Self {
            model,
            local_phrase_prefix: tokio::sync::Mutex::new(LocalPhrasePrefix::default()),
            buffer: Mutex::new(LocalCaptureAudio::Recording(Vec::new())),
            sealed_phrase_decode: Mutex::new(None),
            cancel_generation: AtomicU64::new(0),
            tail_recovery: LocalTailRecovery::default(),
        }
    }

    pub async fn transcribe(
        &self,
        coverage: Option<oneshot::Receiver<FinalSpeechCoverage>>,
        audio_timeout: std::time::Duration,
    ) -> Result<RawTranscript> {
        let cancel_generation = self.cancel_generation.load(Ordering::SeqCst);
        let pcm = {
            let mut buffer = self.buffer.lock();
            let LocalCaptureAudio::Recording(recording) = &mut *buffer else {
                return Ok(RawTranscript { text: String::new(), duration_ms: 0 });
            };
            // Finalization owns the capture. An admitted review can still read
            // the same immutable samples during the existing coverage wait.
            let pcm = Arc::new(std::mem::take(recording));
            *buffer = LocalCaptureAudio::Sealed(Arc::downgrade(&pcm));
            pcm
        };
        if pcm.is_empty() {
            self.tail_recovery.retire();
            *self.buffer.lock() = LocalCaptureAudio::Released;
            return Ok(RawTranscript { text: String::new(), duration_ms: 0 });
        }

        let result = self.transcribe_with_local_phrase_prefix(pcm, coverage, audio_timeout).await;
        *self.buffer.lock() = LocalCaptureAudio::Released;
        if self.cancel_generation.load(Ordering::SeqCst) != cancel_generation {
            anyhow::bail!("Local transcription cancelled");
        }
        result
    }

    async fn transcribe_with_local_phrase_prefix(
        &self,
        pcm: Arc<Vec<u8>>,
        mut pending_coverage: Option<oneshot::Receiver<FinalSpeechCoverage>>,
        audio_timeout: std::time::Duration,
    ) -> Result<RawTranscript> {
        // A paste and checkpoint share this lock. The final take either sees
        // both or sees neither, including a STOP arriving mid-dispatch.
        let prefix = self.local_phrase_prefix.lock().await.clone();
        let duration_ms = pcm_duration_ms(&pcm);
        let captured = pcm.len() as u64 / 2;
        let delivered = prefix.end_ms.saturating_mul(16).min(captured);
        // A cold or busy VAD can finish after the grace period. Start ASR on
        // time, but keep the receipt so we can use a completed seal at delivery.
        let coverage_deadline = tokio::time::Instant::now() + FINAL_SPEECH_COVERAGE_GRACE;
        let coverage = match pending_coverage.as_mut() {
            Some(receiver) => match tokio::time::timeout_at(coverage_deadline, receiver).await {
                Ok(result) => {
                    pending_coverage = None;
                    result.ok()
                }
                Err(_) => None,
            },
            None => None,
        };
        let end = coverage.map_or(captured, |coverage| coverage.decode_end(delivered, captured));
        let ready = self.sealed_phrase_decode.lock().take()
            .filter(|decode| decode.samples == (delivered..end));
        log::info!(
            "[local-dictation] final audio captured_ms={} delivered_ms={} decode_ms={} vad_sealed={}",
            captured / 16, delivered / 16, (end - delivered) / 16, coverage.is_some(),
        );
        if delivered == end {
            let tail = self.tail_recovery.finish(delivered, delivered, captured, coverage_deadline).await;
            self.tail_recovery.retire();
            let text = if let Some(tail) = tail {
                log::info!("[local-dictation] reviewed local tail available boundary_ms={}", delivered / 16);
                join_local_phrases(&prefix.raw_text, &tail)
            } else {
                prefix.raw_text
            };
            return Ok(RawTranscript { text, duration_ms });
        }
        // An owner review can already have copied verified audio past the VAD crop.
        // Keep that result available while the ordinary decoder checks the crop.
        let verified_extension = end < captured
            && self.tail_recovery.has_verified_extension(delivered, end, captured);
        if !verified_extension {
            self.tail_recovery.retire();
        }
        // The review owns its context once it has published owner verification.
        *self.buffer.lock() = LocalCaptureAudio::Released;
        let result = if let Some(ready) = ready {
            let duration_ms = (end - delivered) / 16;
            log::info!("[local-dictation] reused sealed phrase decode audio_ms={duration_ms}");
            Ok(RawTranscript { text: ready.text, duration_ms })
        } else {
            let mut pcm = Arc::into_inner(pcm).expect("the finalizer owns the PCM");
            pcm.truncate((end * 2) as usize);
            if delivered != 0 {
                pcm = pcm.split_off((delivered * 2) as usize);
            }
            self.transcribe_final_pcm(pcm, audio_timeout).await
        };
        if verified_extension {
            let reviewed = match &result {
                Ok(decoded) => self.tail_recovery.finish(delivered, end, captured, coverage_deadline).await
                    .filter(|reviewed| reviewed_tail_extends_decode(&decoded.text, reviewed)),
                Err(_) => None,
            };
            self.tail_recovery.retire();
            if let Some(tail) = reviewed {
                log::info!("[local-dictation] reviewed local tail available boundary_ms={} decode_end_ms={}",
                    delivered / 16, end / 16);
                return Ok(RawTranscript {
                    text: join_local_phrases(&prefix.raw_text, &tail),
                    duration_ms,
                });
            }
        }
        finish_local_tail(prefix, duration_ms, captured, result, pending_coverage)
    }

    async fn transcribe_final_pcm(
        &self,
        pcm: Vec<u8>,
        audio_timeout: std::time::Duration,
    ) -> Result<RawTranscript> {
        let duration_ms = pcm_duration_ms(&pcm);
        let text = super::companion_models::transcribe(self.model, pcm.into(), audio_timeout)
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(RawTranscript { text: text.trim().to_owned(), duration_ms })
    }

    pub(crate) fn preview_pcm(&self, end_ms: u64, window_ms: usize) -> Vec<u8> {
        const BYTES_PER_MS: usize = 32;
        let buffer = self.buffer.lock();
        let pcm = buffer.recording();
        let end = (end_ms as usize).saturating_mul(BYTES_PER_MS).min(pcm.len());
        let start = end.saturating_sub(window_ms * BYTES_PER_MS);
        pcm[start..end].to_vec()
    }

    pub(crate) fn initial_pcm(&self, bytes: usize) -> Option<Vec<u8>> {
        self.buffer.lock().recording().get(..bytes).map(<[u8]>::to_vec)
    }

    pub(crate) fn sealed_phrase_audio(
        &self, start_ms: u64, end_ms: u64,
    ) -> Option<(std::ops::Range<u64>, Vec<u8>)> {
        let samples = start_ms.checked_mul(16)?..end_ms.checked_mul(16)?;
        let pcm = self.audio_samples(samples.start.try_into().ok()?, samples.end.try_into().ok()?)?;
        Some((samples, pcm))
    }

    pub(crate) fn remember_sealed_phrase_decode(&self, samples: std::ops::Range<u64>, text: &str) {
        let text = text.trim();
        *self.sealed_phrase_decode.lock() = (!text.is_empty()).then(|| SealedPhraseDecode {
            samples,
            text: text.to_owned(),
        });
    }

    fn audio_samples(&self, start: usize, end: usize) -> Option<Vec<u8>> {
        let range = start.checked_mul(2)?..end.checked_mul(2)?;
        let buffer = self.buffer.lock();
        match &*buffer {
            LocalCaptureAudio::Recording(pcm) => pcm.get(range).map(<[u8]>::to_vec),
            LocalCaptureAudio::Sealed(pcm) => {
                let pcm = pcm.upgrade()?;
                pcm.get(range).map(<[u8]>::to_vec)
            }
            LocalCaptureAudio::Released => None,
        }
    }

    pub(crate) fn watch_tail_receipt(
        self: &Arc<Self>,
        start_ms: u64,
        end_ms: u64,
        committed_text: &str,
        activity: Arc<Mutex<crate::asr::volcengine::LocalSpeechEvidence>>,
        receipt: Option<crate::insertion::PasteReceiptHandle>,
    ) {
        if self.model == CompanionModel::Paraformer {
            if let Some(receipt) = receipt {
                self.tail_recovery.start(self, start_ms, end_ms, committed_text, activity, receipt);
                return;
            }
        }
        self.tail_recovery.retire();
    }

    pub fn cancel(&self) {
        self.cancel_generation.fetch_add(1, Ordering::SeqCst);
        self.tail_recovery.retire();
        self.sealed_phrase_decode.lock().take();
        *self.buffer.lock() = LocalCaptureAudio::Released;
    }
}

/// The owner-verified review may extend a non-empty partial tail. Require
/// the entire ordinary decode as a prefix so different speech cannot replace
/// the final body or be appended twice.
fn reviewed_tail_extends_decode(decoded: &str, reviewed: &str) -> bool {
    let decoded = crate::transcript_boundary::content_key(decoded);
    let reviewed = crate::transcript_boundary::content_key(reviewed);
    reviewed.len() > decoded.len() && reviewed.starts_with(&decoded)
}

#[cfg(test)]
#[test]
fn reviewed_local_tail_can_complete_partial_decode_without_repeating_it() {
    assert!(reviewed_tail_extends_decode("请确认，", "请确认最终排期。"));
    assert!(reviewed_tail_extends_decode("", "请确认最终排期。"));
    assert!(!reviewed_tail_extends_decode("请确认。", "请确认"));
    assert!(!reviewed_tail_extends_decode("请拒绝。", "请确认最终排期。"));
    assert!(!reviewed_tail_extends_decode("请确认。", "。"));
}

fn finish_local_tail(
    prefix: LocalPhrasePrefix,
    duration_ms: u64,
    captured: u64,
    decoded: Result<RawTranscript>,
    pending_coverage: Option<oneshot::Receiver<FinalSpeechCoverage>>,
) -> Result<RawTranscript> {
    let late_coverage = pending_coverage.and_then(|mut receipt| receipt.try_recv().ok());
    if prefix.end_ms == 0 && late_coverage.is_some_and(|coverage| coverage.decode_end(0, captured) == 0) {
        // Use a late receipt only for complete recordings with no evidence
        // of speech. A faint suffix after confirmed speech keeps its decode.
        log::info!(
            "[local-dictation] late VAD seal certified a capture without speech captured_ms={}",
            captured / 16,
        );
        return Ok(RawTranscript { text: prefix.raw_text, duration_ms });
    }
    let text = join_local_phrases(&prefix.raw_text, &decoded?.text);
    Ok(RawTranscript { text, duration_ms })
}

impl crate::recorder::AudioConsumer for CompanionDictationAsr {
    fn consume_pcm_chunk(&self, pcm: &[u8]) {
        if let LocalCaptureAudio::Recording(buffer) = &mut *self.buffer.lock() {
            buffer.extend_from_slice(pcm);
        }
    }
}

fn pcm_duration_ms(pcm: &[u8]) -> u64 {
    (pcm.len() as u64 / 2) * 1000 / 16_000
}

#[cfg(test)]
mod tests {
    use super::FinalSpeechCoverage;
    #[cfg(target_os = "windows")]
    use super::{CompanionDictationAsr, CompanionModel};
    #[cfg(target_os = "windows")]
    use crate::recorder::AudioConsumer;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn sealed_phrase_decode_requires_the_complete_matching_sample_range() {
        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        // Even a millisecond at the right length must not be copied from an
        // earlier offset when the requested end has not been recorded.
        asr.consume_pcm_chunk(&[0; 64]);
        assert!(asr.sealed_phrase_audio(2, 3).is_none());
        let (samples, pcm) = asr.sealed_phrase_audio(0, 2).unwrap();
        assert_eq!(samples, 0..32);
        assert_eq!(pcm.len(), 64);
        asr.remember_sealed_phrase_decode(samples, "已确认的整句。");
        let final_result = asr.transcribe(None, std::time::Duration::from_secs(1)).await.unwrap();
        assert_eq!(final_result.text, "已确认的整句。");

        let asr = CompanionDictationAsr::new(CompanionModel::Paraformer);
        asr.consume_pcm_chunk(&[0; 66]);
        let (samples, _) = asr.sealed_phrase_audio(0, 2).unwrap();
        asr.remember_sealed_phrase_decode(samples, "只有前一段。");
        let final_result = asr.transcribe(None, std::time::Duration::from_secs(1)).await.unwrap();
        assert!(final_result.text.is_empty(), "one unmatched sample requires final decoding");
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    #[ignore = "uses installed local recognizers and neutral PCM"]
    async fn native_sealed_phrase_reuse_keeps_final_text_and_removes_second_decode() {
        use super::super::companion_models::{prepare, transcribe_live, CompanionPreview};
        let path = std::env::var_os("LISTENER_LIVE_PHRASE_REPLAY").expect("neutral PCM");
        let mut pcm = std::fs::read(path).unwrap();
        pcm.truncate((pcm.len() / 32) * 32);
        let timeout = std::time::Duration::from_secs(10);
        for model in [CompanionModel::Paraformer, CompanionModel::SenseVoice] {
            prepare(model).await.unwrap();
            let regular = CompanionDictationAsr::new(model);
            regular.consume_pcm_chunk(&pcm);
            let started = std::time::Instant::now();
            let ordinary = regular.transcribe(None, timeout).await.unwrap();
            let ordinary_ms = started.elapsed().as_secs_f64() * 1_000.0;
            assert!(!ordinary.text.is_empty());

            let ready = CompanionDictationAsr::new(model);
            ready.consume_pcm_chunk(&pcm);
            let (samples, phrase) = ready.sealed_phrase_audio(0, (pcm.len() / 32) as u64).unwrap();
            let CompanionPreview::Decoded(text) =
                transcribe_live(model, phrase, timeout, || true).await.unwrap()
            else {
                panic!("the isolated recognizer is already prepared");
            };
            ready.remember_sealed_phrase_decode(samples, &text);
            let started = std::time::Instant::now();
            let reused = ready.transcribe(None, timeout).await.unwrap();
            let reused_ms = started.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(ordinary.text, reused.text);
            assert_eq!(ordinary.duration_ms, reused.duration_ms);
            println!("{model:?} final_ms={ordinary_ms:.1} reuse_ms={reused_ms:.1} audio_ms={}", ordinary.duration_ms);
        }
    }

    #[test]
    fn late_final_coverage_preserves_committed_words_and_rejects_only_certified_quiet() {
        use super::{finish_local_tail, LocalPhrasePrefix, RawTranscript};
        use tokio::sync::oneshot;

        let run = |prefix: LocalPhrasePrefix, receipt: Option<FinalSpeechCoverage>| {
            let (sender, receiver) = oneshot::channel();
            if let Some(coverage) = receipt {
                sender.send(coverage).unwrap();
            }
            finish_local_tail(
                prefix,
                3_000,
                48_000,
                Ok(RawTranscript { text: "I.".into(), duration_ms: 1_000 }),
                Some(receiver),
            ).unwrap().text
        };
        let quiet = FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: 48_000,
            last_possible_speech_end: None,
        };
        assert_eq!(run(LocalPhrasePrefix::default(), Some(quiet)), "");
        assert_eq!(run(LocalPhrasePrefix::default(), Some(FinalSpeechCoverage {
            last_possible_speech_end: Some(46_000), ..quiet
        })), "I.");
        assert_eq!(run(LocalPhrasePrefix::default(), Some(FinalSpeechCoverage {
            analyzed_from: 32_512, ..quiet
        })), "I.");
        assert_eq!(run(LocalPhrasePrefix::default(), None), "I.");
        assert_eq!(run(
            LocalPhrasePrefix { end_ms: 2_000, raw_text: "已写入正文。".into() },
            Some(FinalSpeechCoverage { last_possible_speech_end: Some(31_000), ..quiet }),
        ), "已写入正文。I.");
    }

    #[test]
    fn final_audio_requires_coverage_of_the_unwritten_suffix() {
        let evidence = FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: 80_000,
            last_possible_speech_end: Some(28_800),
        };
        assert_eq!(evidence.decode_end(32_000, 80_000), 32_000);
        assert_eq!(evidence.decode_end(32_000, 80_320), 80_320);
        assert_eq!(evidence.decode_end(24_000, 80_000), 32_000);

        let recovered = FinalSpeechCoverage {
            analyzed_from: 40_000,
            last_possible_speech_end: None,
            ..evidence
        };
        assert_eq!(recovered.decode_end(0, 80_000), 80_000);
        assert_eq!(recovered.decode_end(40_000, 80_000), 40_000);
    }

    #[test]
    fn final_audio_keeps_late_speech_and_its_model_context() {
        let evidence = FinalSpeechCoverage {
            analyzed_from: 0,
            analyzed_through: 90_000,
            last_possible_speech_end: Some(70_000),
        };
        assert_eq!(evidence.decode_end(32_000, 90_000), 73_200);
        assert_eq!(evidence.decode_end(0, 90_000), 73_200);
        let at_the_end = FinalSpeechCoverage {
            last_possible_speech_end: Some(89_700),
            ..evidence
        };
        assert_eq!(at_the_end.decode_end(32_000, 90_000), 90_000);
    }
}
