//! Shared, strict lexical confirmation for computer and Listener microphone candidates.
use std::sync::LazyLock;

use ferrous_opencc::{config::BuiltinConfig, OpenCC};

pub(crate) fn is_han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}')
}

pub(crate) fn normalize(input: &str) -> Result<String, String> {
    let mut phrase = String::new();
    let mut space = false;
    let mut previous_latin = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            space = previous_latin;
            continue;
        }
        let latin = ch.is_ascii_alphabetic();
        if !latin && !is_han(ch) {
            return Err("唤醒词可使用汉字和英文字母。".into());
        }
        if latin && space {
            phrase.push(' ');
        }
        phrase.push(ch);
        previous_latin = latin;
        space = false;
    }
    let count = phrase.chars().filter(|ch| *ch != ' ').count();
    let limit = if phrase.chars().all(is_han) { 16 } else { 32 };
    if !(1..=limit).contains(&count) {
        return Err(format!("唤醒词应为 1 到 {limit} 个字或字母。"));
    }
    Ok(phrase)
}

pub(crate) fn validate(input: &str, multilingual: bool) -> Result<String, String> {
    let phrase = normalize(input)?;
    if !multilingual && !phrase.chars().all(is_han) {
        return Err("英文或中英混合唤醒词请选择多语言模式。".into());
    }
    if multilingual {
        let units = words(&phrase);
        let single_short_unit = units.len() == 1
            && units[0].chars().count() < 4;
        if single_short_unit {
            return Err("多语言唤醒词至少使用两个字，或一个包含四个字母的英文词。".into());
        }
    }
    Ok(phrase)
}

fn words(text: &str) -> Vec<String> {
    static SIMPLIFIED: LazyLock<Option<OpenCC>> =
        LazyLock::new(|| OpenCC::from_config(BuiltinConfig::T2s).ok());
    let text = SIMPLIFIED.as_ref().map_or_else(|| text.to_owned(), |cc| cc.convert(text));
    let mut words = Vec::new();
    let mut latin = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '\'' | '’') && !latin.is_empty() {
            latin.push(ch.to_ascii_lowercase());
        } else {
            if !latin.is_empty() {
                words.push(std::mem::take(&mut latin));
            }
            if is_han(ch) || ch.is_alphanumeric() {
                words.push(ch.to_string());
            }
        }
    }
    if !latin.is_empty() {
        words.push(latin);
    }
    words
}

#[cfg(target_os = "windows")]
pub(crate) fn confirmation_pcm_limit(phrase: &str) -> usize {
    // The common short commands still use the original three-second window.
    // Longer valid custom phrases share the firmware's five-second audio cap.
    let speech_ms = phrase.chars().filter(|ch| !ch.is_whitespace())
        .map(|ch| if is_han(ch) { 260 } else { 150 }).sum::<usize>();
    (speech_ms + 600).clamp(3_000, 5_000) * 32
}

#[cfg(target_os = "windows")]
pub(crate) struct Confirmation {
    pub(crate) matched: bool,
    pub(crate) transcript_chars: usize,
    pub(crate) keyword_end_seconds: Option<f32>,
    pub(crate) activation_text: Option<crate::transcript_boundary::LocalActivationTextEvidence>,
    pub(crate) inference_ms: u64,
    pub(crate) examined_pcm_bytes: usize,
}

#[cfg(target_os = "windows")]
pub(crate) fn confirm(
    pcm: &[u8],
    phrase: &str,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Confirmation, String> {
    use std::sync::atomic::Ordering;
    let live = || cancelled.is_none_or(|token| !token.load(Ordering::Acquire));
    let started = std::time::Instant::now();
    let mut confirmation = Confirmation {
        matched: false,
        transcript_chars: 0,
        keyword_end_seconds: None,
        activation_text: None,
        inference_ms: 0,
        examined_pcm_bytes: 0,
    };
    let pcm = &pcm[..pcm.len().min(confirmation_pcm_limit(phrase)) & !1];
    if !live() || pcm.len() < 8_000 {
        return Ok(confirmation);
    }
    let command = words(phrase);
    let mixed_han_ending = phrase.chars().any(|ch| ch.is_ascii_alphabetic())
        && phrase.chars().last().is_some_and(is_han);
    crate::asr::local::companion_models::with_sensevoice_wake_recognizer(live, |model| {
        let mut windows = vec![pcm.len()];
        if mixed_han_ending {
            // A following Mandarin sentence can turn a spoken letter into a Han
            // character in the full transcript. Recheck only from the same
            // utterance start and still require an exact lexical match.
            windows.extend([960, 1280, 1760].map(|ms| ms * 32).into_iter().filter(|&end| end < pcm.len()));
        }
        for end in windows {
            if !live() {
                break;
            }
            let transcript = model.probe_wake_candidate(&pcm[..end])?;
            confirmation.examined_pcm_bytes = confirmation.examined_pcm_bytes.max(end);
            confirmation.transcript_chars = transcript.text.chars().count();
            let observed = words(&transcript.text);
            if command.is_empty() || !observed.starts_with(&command) {
                continue;
            }
            let duration = end as f32 / 32_000.0;
            let Some(boundary) = keyword_boundary(&command, &transcript.tokens, &transcript.timestamps, duration) else {
                continue;
            };
            // Allow the ending to settle before firing on a stand-alone word.
            if observed.len() == command.len() && duration - boundary < 0.20 {
                continue;
            }
            confirmation.keyword_end_seconds = Some(boundary);
            confirmation.matched = true;
            confirmation.activation_text = crate::transcript_boundary::LocalActivationTextEvidence::from_verifier_text(
                &transcript.text, phrase);
            break;
        }
        confirmation.inference_ms = started.elapsed().as_millis() as u64;
        Ok(confirmation)
    })
}

#[cfg(target_os = "windows")]
fn keyword_boundary(command: &[String], tokens: &[String], times: &[f32], duration: f32) -> Option<f32> {
    if tokens.len() != times.len() || !times.iter().all(|t| t.is_finite() && (0.0..=duration).contains(t))
        || !times.windows(2).all(|pair| pair[0] <= pair[1])
    {
        return None;
    }
    let mut prefix = String::new();
    for (index, token) in tokens.iter().enumerate() {
        // SenseVoice uses sentencepiece word separators and may emit punctuation.
        prefix.push_str(&token.replace('▁', " "));
        if words(&prefix) != command {
            continue;
        }
        let keyword_onset = times[index];
        let body_onset = tokens[index + 1..].iter().zip(&times[index + 1..])
            .find(|(token, _)| !words(token).is_empty()).map(|(_, time)| *time);
        // Keep one 60 ms recognizer frame ahead of the first body token.
        // Its estimated onset can be later than the actual start of the word.
        let cut = match body_onset {
            Some(body) => (keyword_onset + 0.09).min((body - 0.06).max(keyword_onset)),
            None => keyword_onset + 0.12,
        };
        return Some(cut.min(duration));
    }
    None
}

/// The idle microphone runs VAD only. Utterance-start windows are bounded and
/// attempted at a few PCM landmarks, then the next utterance gets a fresh gate.
#[cfg(target_os = "windows")]
pub(crate) struct SpeechGate {
    vad: crate::speech_vad_windows::VadRuntime,
    pending: Vec<u8>,
    accepted_end: u64,
    vad_origin: u64,
    utterance_floor: u64,
    utterance_start: Option<u64>,
    next_probe: usize,
    probe_ms: Vec<u64>,
    limit: u64,
}

#[cfg(target_os = "windows")]
impl SpeechGate {
    pub(crate) fn new(phrase: &str) -> Result<Self, String> {
        use crate::speech_vad_windows::{ensure_vad_model, VadRuntime, VAD_MIN_SPEECH_SECONDS};
        let limit = confirmation_pcm_limit(phrase) as u64;
        let mut probe_ms = vec![1120, 1760, 2720];
        if limit > 3 * 32_000 {
            probe_ms.push(limit / 32 - 160);
        }
        let model = ensure_vad_model()?;
        let root = crate::persistence::speaker_verification_root().map_err(|error| error.to_string())?;
        Ok(Self { vad: VadRuntime::load(&root, &model, VAD_MIN_SPEECH_SECONDS)?,
            pending: Vec::new(), accepted_end: 0, vad_origin: 0, utterance_floor: 0,
            utterance_start: None, next_probe: 0, probe_ms, limit })
    }

    pub(crate) fn accepted_end(&self) -> u64 {
        self.accepted_end
    }

    pub(crate) fn accept(&mut self, start: u64, pcm: &[u8]) -> Option<(u64, u64)> {
        const FRAME_BYTES: usize = crate::speech_vad_windows::VAD_WINDOW_SAMPLES * 2;
        // The detector needs several speech frames before it reports active.
        // Keep audio from before that report, including the first phoneme.
        const START_LOOKBACK_BYTES: u64 = 18 * FRAME_BYTES as u64;
        if start != self.accepted_end {
            self.vad.reset();
            self.pending.clear();
            self.vad_origin = start;
            self.utterance_floor = start;
            self.utterance_start = None;
            self.next_probe = 0;
        }
        let origin = start.saturating_sub(self.pending.len() as u64);
        self.accepted_end = start + pcm.len() as u64;
        self.pending.extend_from_slice(pcm);
        let mut probe = None;
        let mut frames = self.pending.chunks_exact(FRAME_BYTES);
        for (index, frame) in frames.by_ref().enumerate() {
            let end = origin + ((index + 1) * FRAME_BYTES) as u64;
            let mut samples = [0.0; FRAME_BYTES / 2];
            for (out, sample) in samples.iter_mut().zip(frame.chunks_exact(2)) {
                *out = i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32768.0;
            }
            self.vad.accept(&samples);
            for (_, speech_end) in self.vad.drain_speech_ranges(self.vad_origin / 2) {
                self.utterance_floor = self.utterance_floor.max((speech_end * 2).min(end));
            }
            if self.vad.detected() {
                let start = end.saturating_sub(START_LOOKBACK_BYTES).max(self.utterance_floor);
                let began = *self.utterance_start.get_or_insert(start);
                if self.probe_ms.get(self.next_probe).is_some_and(|threshold| end - began >= threshold * 32) {
                    probe = Some((began, end.min(began + self.limit)));
                    self.next_probe += 1;
                }
            } else if let Some(began) = self.utterance_start.take() {
                if self.next_probe < self.probe_ms.len() && end - began <= self.limit {
                    probe = Some((began, end));
                }
                self.next_probe = 0;
            }
        }
        self.pending = frames.remainder().to_vec();
        probe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_full_phrases_without_joining_english_words() {
        assert_eq!(validate("Hello   Listener", true).unwrap(), "Hello Listener");
        assert_eq!(validate("小 C 比", true).unwrap(), "小C比");
        assert!(validate("Hello Listener", false).is_err());
        assert!(validate("C", true).is_err());
        assert_eq!(words("你好，開始錄音"), words("你好开始录音"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn recorded_token_boundaries_keep_the_next_word() {
        let cases = [
            ("Hello Listener", &["H", "ello", ",", " listen", "er", " please"][..],
                &[0.12, 0.30, 0.36, 0.42, 0.66, 0.84][..], 1.12, 0.75),
            ("小C比", &["小", "C", "比", "。"][..],
                &[0.12, 0.30, 0.60, 0.84][..], 0.96, 0.72),
            ("呢幾個字", &["呢", "几", "个", "字", "都"][..],
                &[0.78, 1.08, 1.26, 1.44, 1.62][..], 2.08, 1.53),
        ];
        for (phrase, tokens, times, duration, expected) in cases {
            let tokens = tokens.iter().map(|token| token.to_string()).collect::<Vec<_>>();
            let boundary = keyword_boundary(&words(phrase), &tokens, times, duration).unwrap();
            assert!((boundary - expected).abs() < 0.001, "{phrase}: {boundary}");
            let mut backwards = times.to_vec();
            backwards.reverse();
            assert!(keyword_boundary(&words(phrase), &tokens, &backwards, duration).is_none());
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn longer_custom_commands_extend_only_their_own_pcm_window() {
        assert_eq!(confirmation_pcm_limit("Hello Listener"), 3 * 32_000);
        assert_eq!(confirmation_pcm_limit("開始錄音"), 3 * 32_000);
        assert!(confirmation_pcm_limit("小助手請幫我打開聽寫工具") > 3 * 32_000);
        assert_eq!(confirmation_pcm_limit(&"A".repeat(32)), 5 * 32_000);
    }

    #[test]
    fn transcript_requires_complete_english_words_from_the_start() {
        let phrase = words("Hello Listener");
        assert!(words("Hello, listener, please write.").starts_with(&phrase));
        for negative in ["Hello listeners.", "Hello listener's notes", "Say hello listener"] {
            assert!(!words(negative).starts_with(&phrase), "{negative}");
        }
    }
}
