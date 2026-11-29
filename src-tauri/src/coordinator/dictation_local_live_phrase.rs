use crate::transcript_boundary::{content_key, is_decorative};
use std::collections::VecDeque;

const PCM_BYTES_PER_MS: usize = 32;
const CHECK_INTERVAL_MS: u64 = 1_600;
const MIN_OBSERVED_MS: u64 = 3_600;
const MIN_BEFORE_CUT_MS: u64 = 1_800;
const MIN_AFTER_CUT_MS: u64 = 1_100;
const MAX_AFTER_CUT_MS: u64 = 3_000;
const GAP_WINDOW_MS: usize = 80;
const MIN_PREFIX_CHARS: usize = 8;
const MIN_SUFFIX_CHARS: usize = 4;

#[derive(Clone, Default)]
pub(super) struct LivePhraseObservations {
    start_ms: u64,
    keys: VecDeque<String>,
    next_check_ms: u64,
}

impl LivePhraseObservations {
    pub(super) fn observe(&mut self, start_ms: u64, end_ms: u64, text: &str) -> bool {
        if start_ms != self.start_ms {
            *self = Self { start_ms, ..Self::default() };
        }
        if self.keys.len() == 3 {
            self.keys.pop_front();
        }
        self.keys.push_back(content_key(text));
        if self.keys.len() != 3
            || end_ms.saturating_sub(start_ms) < MIN_OBSERVED_MS
            || end_ms < self.next_check_ms
        {
            return false;
        }
        self.next_check_ms = end_ms.saturating_add(CHECK_INTERVAL_MS);
        let whole = &self.keys[2];
        // No independent split can pass if the recent decodes disagree
        // within the required prefix or the whole has no room for its tail.
        let Some((prefix_end, _)) = whole.char_indices().nth(MIN_PREFIX_CHARS) else {
            return false;
        };
        whole[prefix_end..].chars().take(MIN_SUFFIX_CHARS).count() == MIN_SUFFIX_CHARS
            && self.keys.iter().all(|prior| prior.starts_with(&whole[..prefix_end]))
    }

    pub(super) fn prefix_and_expected_suffix<'a>(
        &self, whole: &'a str, before: &str,
    ) -> Option<(&'a str, String)> {
        let before = content_key(before);
        let whole_key = content_key(whole);
        let suffix = whole_key.strip_prefix(&before)?;
        if self.keys.len() != 3
            || before.chars().count() < MIN_PREFIX_CHARS
            || suffix.chars().count() < MIN_SUFFIX_CHARS
            || !self.keys.iter().all(|prior| prior.starts_with(&before))
        {
            return None;
        }
        let mut key_len = 0;
        for (offset, ch) in whole.char_indices() {
            if is_decorative(ch) {
                continue;
            }
            key_len += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            if key_len == before.len() {
                let end = offset + ch.len_utf8();
                // A match after removing spaces cannot prove an English
                // word boundary. Preserve numbers and ASCII words in full.
                let later = &whole[end..];
                if ch.is_ascii_alphanumeric()
                    && later.chars().find(|ch| !is_decorative(*ch))
                        .is_some_and(|ch| ch.is_ascii_alphanumeric())
                    && !later.starts_with(char::is_whitespace)
                {
                    return None;
                }
                return Some((&whole[..end], suffix.to_owned()));
            }
        }
        None
    }
}

/// Pick quiet places to test independent decodes. Energy alone cannot seal
/// source audio or decide whether a quiet word belongs in the final result.
pub(super) fn live_phrase_candidate_cuts(pcm: &[u8]) -> impl Iterator<Item = usize> {
    let end_ms = (pcm.len() / PCM_BYTES_PER_MS) as u64;
    let earliest = MIN_BEFORE_CUT_MS.max(end_ms.saturating_sub(MAX_AFTER_CUT_MS));
    let latest = end_ms.saturating_sub(MIN_AFTER_CUT_MS);
    let radius = GAP_WINDOW_MS / 2 * PCM_BYTES_PER_MS;
    let mut ranked: Vec<_> = (earliest..latest)
        .step_by(20)
        .map(|ms| ms as usize * PCM_BYTES_PER_MS)
        .map(|sample| {
            let energy = pcm[sample - radius..sample + radius].chunks_exact(2)
                .map(|word| i64::from(i16::from_le_bytes([word[0], word[1]])).pow(2))
                .sum::<i64>();
            (energy, sample)
        })
        .collect();
    ranked.sort_unstable();
    let first = ranked.first().copied();
    let alternate = first.and_then(|(_, cut)| ranked.into_iter().find(|(_, other)| {
        cut.abs_diff(*other) >= 160 * PCM_BYTES_PER_MS
    }));
    first.into_iter().chain(alternate).map(|(_, cut)| cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agreed_prefix<'a>(
        evidence: &LivePhraseObservations, whole: &'a str, before: &str, after: &str,
    ) -> Option<&'a str> {
        let (prefix, expected) = evidence.prefix_and_expected_suffix(whole, before)?;
        (content_key(after) == expected).then_some(prefix)
    }

    #[test]
    fn independent_decodes_need_an_agreeing_prefix_and_complete_tail() {
        let mut evidence = LivePhraseObservations::default();
        assert!(!evidence.observe(0, 2_100, "今天下午把会议记录读"));
        assert!(!evidence.observe(0, 2_800, "今天下午把会议记录读一遍好"));
        assert!(evidence.observe(0, 4_200, "今天下午把会议记录读一遍好了再说"));
        assert_eq!(agreed_prefix(&evidence, "今天下午把会议记录读一遍好了再说",
            "今天下午把会议记录", "读一遍好了再说"), Some("今天下午把会议记录"));
        assert_eq!(agreed_prefix(&evidence, "今天下午把会议记录读一遍好了再说",
            "今天上午把会议记录", "读一遍好了再说"), None);
        assert_eq!(agreed_prefix(&evidence, "今天下午把会议记录读一遍好了再说",
            "今天下午把会议记录", "好了再说"), None);
        // The complete current view can still disagree with older speech.
        assert_eq!(agreed_prefix(&evidence, "今天上午把会议记录读一遍好了再说",
            "今天上午把会议记录", "读一遍好了再说"), None);
    }

    #[test]
    fn exact_content_agreement_does_not_cut_an_english_word() {
        let mut evidence = LivePhraseObservations::default();
        evidence.observe(0, 2_200, "Please reopen the Listener");
        evidence.observe(0, 2_800, "Please reopen the Listener app");
        evidence.observe(0, 4_200, "Please reopen the Listener application");
        assert_eq!(agreed_prefix(&evidence, "Please reopen the Listener application",
            "Please reopen the Lis", "tener application"), None);
        assert_eq!(agreed_prefix(&evidence, "Please reopen the Listener application",
            "Please reopen the Listener", "application"), Some("Please reopen the Listener"));
    }

    #[test]
    fn cut_search_and_recheck_are_bounded_to_current_audio() {
        let mut pcm = [0x18_u8, 0x20].repeat(5_200 * 16);
        pcm[2_700 * 32..2_840 * 32].fill(0);
        let candidates: Vec<_> = live_phrase_candidate_cuts(&pcm).collect();
        assert_eq!(candidates.len(), 2);
        assert!((2_740..=2_800).contains(&(candidates[0] / 32)));
        assert!(candidates[0].abs_diff(candidates[1]) >= 160 * 32);
        assert!(live_phrase_candidate_cuts(&[0; 2_000 * 32]).next().is_none());
        let mut evidence = LivePhraseObservations::default();
        evidence.observe(0, 2_100, "第一份完整会议记录");
        assert!(!evidence.observe(0, 2_800, "第一份完整会议记录"));
        assert!(evidence.observe(0, 4_400, "第一份完整会议记录和具体决议"));
        assert!(!evidence.observe(0, 5_200, "第一份完整会议记录和具体决议继续"));
        assert!(!evidence.observe(4_400, 8_000, "后面的会议记录完全不同"));
    }

    #[test]
    fn incompatible_or_short_observations_skip_the_split_search() {
        let mut evidence = LivePhraseObservations::default();
        evidence.observe(0, 2_100, "今天上午把会议记录给我看");
        evidence.observe(0, 2_800, "今天下午把会议记录给我看");
        assert!(!evidence.observe(0, 3_600, "今天下午把会议记录给我看"));
        evidence.observe(0, 4_400, "今天下午把会议记录给我看");
        assert!(evidence.observe(0, 5_200, "今天下午把会议记录给我看"));

        let mut evidence = LivePhraseObservations::default();
        evidence.observe(0, 2_100, "今天下午把会议记录给我");
        evidence.observe(0, 2_800, "今天下午把会议记录给我");
        assert!(!evidence.observe(0, 3_600, "今天下午把会议记录给我"));
        assert!(evidence.observe(0, 5_200, "今天下午把会议记录给我看"));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    #[ignore = "installed verified recognition models and neutral continuous speech PCM"]
    async fn native_continuous_speech_has_an_agreed_prefix_and_preserves_model_final() {
        use crate::asr::local::companion_models::{
            prepare, transcribe, transcribe_live, CompanionModel, CompanionPreview,
        };
        let audio = std::fs::read(std::env::var_os("LISTENER_LIVE_PHRASE_REPLAY").unwrap()).unwrap();
        let timeout = std::time::Duration::from_secs(20);
        for kind in [CompanionModel::Paraformer, CompanionModel::SenseVoice] {
            prepare(kind).await.unwrap();
            let mut observations = LivePhraseObservations::default();
            let mut agreed = None;
            for end in (2_000..=6_800).step_by(800) {
                let pcm = &audio[..end * PCM_BYTES_PER_MS];
                let CompanionPreview::Decoded(whole) =
                    transcribe_live(kind, pcm.to_vec(), timeout, || true).await.unwrap()
                else { panic!("the isolated model is ready"); };
                if !observations.observe(0, end as u64, &whole) {
                    continue;
                }
                for cut in live_phrase_candidate_cuts(pcm) {
                    let CompanionPreview::Decoded(before) =
                        transcribe_live(kind, pcm[..cut].to_vec(), timeout, || true).await.unwrap()
                    else { panic!("the isolated model is ready"); };
                    let Some((prefix, expected)) = observations.prefix_and_expected_suffix(&whole, &before)
                    else { continue; };
                    let CompanionPreview::Decoded(after) =
                        transcribe_live(kind, pcm[cut..].to_vec(), timeout, || true).await.unwrap()
                    else { panic!("the isolated model is ready"); };
                    if content_key(&after) == expected {
                        agreed = Some((end, content_key(prefix)));
                        break;
                    }
                }
                if agreed.is_some() {
                    break;
                }
            }
            let (at, prefix) = agreed.expect("continuous fixture can write before its ending");
            let final_body = transcribe(kind, audio.clone().into(), timeout).await.unwrap();
            let final_key = content_key(&final_body);
            assert!(final_key.starts_with(&prefix) && final_key.len() > prefix.len(), "{kind:?}: {at}");
            println!("{kind:?}: agreed_at_ms={at} recorded_ms={} prefix_chars={} final_chars={}",
                audio.len() / PCM_BYTES_PER_MS, prefix.chars().count(), final_key.chars().count());
        }
    }
}
