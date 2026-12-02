pub(crate) const PARAFORMER_PROVIDER_ID: &str = "companion-paraformer-large";
pub(crate) const SENSEVOICE_PROVIDER_ID: &str = "companion-sensevoice";
pub(crate) const RETIRED_WHISPER_PROVIDER_ID: &str = "foundry-local-whisper";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompanionModel {
    Paraformer,
    SenseVoice,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CompanionPreview {
    Deferred,
    Decoded(String),
}

#[cfg(target_os = "windows")]
pub(super) const WEIGHTS_FILE: &str = "model.int8.onnx";
#[cfg(target_os = "windows")]
pub(super) const TOKENS_FILE: &str = "tokens.txt";

#[cfg(target_os = "windows")]
#[derive(serde::Deserialize)]
pub(super) struct ModelFile {
    pub(super) sha256: String,
    pub(super) bytes: u64,
}

#[cfg(target_os = "windows")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelAssets {
    pub(super) files: std::collections::BTreeMap<String, ModelFile>,
    pub(super) download_base: Option<String>,
    pub(super) windows_extended_graph: Option<ModelFile>,
}

#[cfg(target_os = "windows")]
static MODEL_ASSETS: std::sync::LazyLock<std::collections::BTreeMap<String, ModelAssets>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../resources/models/companion-model-assets.json"))
            .expect("valid bundled Companion model asset manifest")
    });

impl CompanionModel {
    pub(crate) fn from_provider(id: &str) -> Option<Self> {
        match canonical_provider(id.trim()) {
            PARAFORMER_PROVIDER_ID => Some(Self::Paraformer),
            SENSEVOICE_PROVIDER_ID => Some(Self::SenseVoice),
            _ => None,
        }
    }

    pub(crate) fn provider_id(self) -> &'static str {
        match self {
            Self::Paraformer => PARAFORMER_PROVIDER_ID,
            Self::SenseVoice => SENSEVOICE_PROVIDER_ID,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Paraformer => "Paraformer Large",
            Self::SenseVoice => "SenseVoice",
        }
    }

    #[cfg(target_os = "windows")]
    fn bundled_dir(self) -> Option<std::path::PathBuf> {
        let root = std::env::current_exe().ok()?.parent()?.join("resources/models");
        #[cfg(test)]
        let root = std::env::var_os("LISTENER_TEST_LOCAL_MODEL_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or(root);
        let dir = root.join(self.provider_id());
        self.assets().files.keys().all(|name| dir.join(name).is_file())
            .then_some(dir)
    }

    #[cfg(target_os = "windows")]
    fn model_dir(self) -> Option<std::path::PathBuf> {
        self.bundled_dir().or_else(|| {
            (self == Self::SenseVoice).then(super::companion_download::ready_dir).flatten()
        })
    }

    #[cfg(target_os = "windows")]
    pub(super) fn assets(self) -> &'static ModelAssets {
        &MODEL_ASSETS[self.provider_id()]
    }
}

pub(crate) fn is_provider(id: &str) -> bool {
    CompanionModel::from_provider(id).is_some()
}

pub(crate) fn canonical_provider(id: &str) -> &str {
    if id.trim().eq_ignore_ascii_case(PARAFORMER_PROVIDER_ID)
        || (cfg!(target_os = "windows")
            && (id.trim().eq_ignore_ascii_case(RETIRED_WHISPER_PROVIDER_ID) || super::is_local_qwen3(id)))
    {
        PARAFORMER_PROVIDER_ID
    } else if id.trim().eq_ignore_ascii_case(SENSEVOICE_PROVIDER_ID) {
        SENSEVOICE_PROVIDER_ID
    } else {
        id
    }
}

#[cfg(target_os = "windows")]
const SAMPLE_RATE: usize = 16_000;
#[cfg(target_os = "windows")]
pub(crate) const MAX_CHUNK_PCM_BYTES: usize = 20 * SAMPLE_RATE * 2;
#[cfg(target_os = "windows")]
pub(crate) const MAX_LIVE_PHRASE_PCM_BYTES: usize = 60 * SAMPLE_RATE * 2;

#[cfg(target_os = "windows")]
pub(crate) fn sensevoice_wake_ready() -> bool {
    CompanionModel::SenseVoice.model_dir().is_some()
}

pub(crate) fn bundled_available() -> bool {
    #[cfg(target_os = "windows")]
    return CompanionModel::Paraformer.bundled_dir().is_some();
    #[cfg(not(target_os = "windows"))]
    false
}

/// Use the multilingual model for new profiles when its files are ready.
pub(crate) fn default_companion_provider() -> Option<&'static str> {
    #[cfg(target_os = "windows")]
    {
        if CompanionModel::SenseVoice.model_dir().is_some() {
            return Some(SENSEVOICE_PROVIDER_ID);
        }
        if bundled_available() {
            return Some(PARAFORMER_PROVIDER_ID);
        }
    }
    None
}

#[cfg(target_os = "windows")]
pub(crate) async fn prepare_for_selection(kind: CompanionModel) -> Result<(), String> {
    if kind == CompanionModel::SenseVoice && kind.model_dir().is_none() {
        super::companion_download::install_sensevoice().await.map_err(|error| format!("{error:#}"))?;
    }
    prepare(kind).await
}

#[cfg(target_os = "windows")]
fn is_flat_or_isolated_transient(pcm: &[u8]) -> bool {
    const FLAT_CONTEXT: usize = SAMPLE_RATE / 10;
    const MAX_TRANSIENT: usize = 3 * SAMPLE_RATE / 1_000;

    if pcm.len() % 2 != 0 {
        return false;
    }
    let mut samples = pcm.chunks_exact(2);
    let Some(baseline) = samples.next() else { return false };
    let Some(first_change) = samples.position(|sample| sample != baseline) else { return true };
    let leading_flat = first_change + 1;
    if leading_flat < FLAT_CONTEXT {
        return false;
    }
    // An isolated few-millisecond disturbance in an otherwise fixed signal
    // has no surrounding voiced audio. Read exact samples so faint speech
    // remains eligible even if an impulse dwarfs its amplitude.
    let trailing_flat = samples.rev().take_while(|sample| *sample == baseline).count();
    trailing_flat >= FLAT_CONTEXT && pcm.len() / 2 - leading_flat - trailing_flat <= MAX_TRANSIENT
}

// Same quiet-boundary search used by Companion. Every source sample belongs
// to one segment. The final shorter segment is passed through unchanged.
#[cfg(target_os = "windows")]
pub(crate) fn segment_end(pcm: &[u8]) -> usize {
    if pcm.len() <= MAX_CHUNK_PCM_BYTES {
        return pcm.len();
    }
    let preferred = 16 * SAMPLE_RATE;
    let radius = SAMPLE_RATE * 12 / 100;
    let earliest = 14 * SAMPLE_RATE;
    let latest = 20 * SAMPLE_RATE - SAMPLE_RATE / 5;
    let step = SAMPLE_RATE / 5;
    (earliest..=latest)
        .step_by(step)
        .min_by_key(|&sample| {
            let energy: u64 = pcm[(sample - radius)*2..(sample + radius)*2]
                .chunks_exact(2)
                .map(|x| u64::from(i16::from_le_bytes([x[0], x[1]]).unsigned_abs()))
                .sum();
            let distance_penalty = (sample.abs_diff(preferred) as u64) / 20;
            energy * 5 + distance_penalty * 12
        })
        .unwrap_or(preferred) * 2
}

/// SenseVoice chooses a language for each decode. A clear pause inside an
/// editor phrase is a safe boundary to recognize the languages independently.
#[cfg(target_os = "windows")]
fn sensevoice_segment_end(pcm: &[u8]) -> usize {
    const FRAME_SAMPLES: usize = SAMPLE_RATE / 50;
    const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
    const QUIET_FRAMES: usize = 20;
    const MIN_SPEECH_FRAMES: usize = 25;
    const MIN_AVERAGE_SIGNAL: u32 = 160;

    let max_end = segment_end(pcm);
    let mut voiced_frames = 0;
    let mut quiet_frames = 0;
    for (index, frame) in pcm[..max_end].chunks_exact(FRAME_BYTES).enumerate() {
        let average = frame.chunks_exact(2)
            .map(|bytes| u32::from(i16::from_le_bytes([bytes[0], bytes[1]]).unsigned_abs()))
            .sum::<u32>() / FRAME_SAMPLES as u32;
        if average > MIN_AVERAGE_SIGNAL {
            if voiced_frames >= MIN_SPEECH_FRAMES && quiet_frames >= QUIET_FRAMES
                && pcm.len().saturating_sub(index * FRAME_BYTES) >= MIN_SPEECH_FRAMES * FRAME_BYTES
            {
                // Give both utterances context and leave every sample in exactly one window.
                return (index - quiet_frames / 2) * FRAME_BYTES;
            }
            voiced_frames += 1;
            quiet_frames = 0;
        } else if voiced_frames != 0 {
            quiet_frames += 1;
        }
    }
    max_end
}

#[cfg(target_os = "windows")]
fn is_empty_local_decode(text: &str) -> bool {
    // The local recognizer can emit sentence punctuation by itself on noise.
    // Keep words and meaningful symbols, including a spoken ASCII "I".
    text.chars().all(|ch| ch.is_whitespace() || matches!(
        ch, '.' | ',' | '?' | '!' | ';' | ':' | '、' | '。' | '，' | '？' | '！' | '；' | '：' | '…' | '．'
    ))
}

#[cfg(target_os = "windows")]
fn decode_segments(
    kind: CompanionModel,
    mut remaining: &[u8],
    mut decode: impl FnMut(&[u8]) -> Result<String, String>,
) -> Result<(String, usize, usize), String> {
    let mut joined = String::new();
    let mut segments = 0;
    let mut empty_segments = 0;
    while !remaining.is_empty() {
        let end = match kind {
            CompanionModel::Paraformer => segment_end(remaining),
            CompanionModel::SenseVoice => sensevoice_segment_end(remaining),
        };
        let (segment, rest) = remaining.split_at(end);
        remaining = rest;
        if is_flat_or_isolated_transient(segment) {
            continue;
        }
        let text = decode(segment)?;
        let text = text.trim();
        if is_empty_local_decode(text) {
            empty_segments += 1;
        } else {
            // A decoding window is a transport for model input, not a
            // sentence or paragraph boundary.
            super::companion_provider::append_local_phrase(&mut joined, text);
            segments += 1;
        }
    }
    Ok((joined, segments, empty_segments))
}

#[cfg(target_os = "windows")]
mod windows {
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;

    use super::{decode_segments, is_flat_or_isolated_transient, is_empty_local_decode, CompanionModel, CompanionPreview};
    use crate::asr::local::paraformer::SherpaOfflineRecognizer;

    struct LocalModel {
        kind: CompanionModel,
        runtime: SherpaOfflineRecognizer,
    }

    // Sherpa's recognizer and streams are used serially under MODEL with the
    // bundled CPU runtime. No stream or pointer leaves the blocking worker.
    unsafe impl Send for LocalModel {}

    static MODEL: Mutex<Option<LocalModel>> = Mutex::new(None);

    fn with_model<T>(kind: CompanionModel, run: impl FnOnce(&SherpaOfflineRecognizer) -> Result<T, String>) -> Result<T, String> {
        let mut slot = MODEL.lock();
        if slot.as_ref().is_some_and(|model| model.kind != kind) {
            // Retain only the selected recognizer. A pause in usage must not
            // put model construction on the next user's recording path.
            drop(slot.take());
        }
        if slot.is_none() {
            let path = kind.model_dir()
                .ok_or_else(|| format!("{} files are missing. Install Listener Type with the model.", kind.label()))?;
            let model = SherpaOfflineRecognizer::load_companion(&path, kind)?;
            model.warm_up()?;
            *slot = Some(LocalModel {
                kind,
                runtime: model,
            });
            log::info!("[local-dictation] verified CPU model ready provider={}", kind.provider_id());
        }
        let model = slot.as_ref().expect("local model initialized");
        run(&model.runtime)
    }

    pub(crate) fn with_sensevoice_wake_recognizer<T>(
        active: impl Fn() -> bool,
        decode: impl FnOnce(&SherpaOfflineRecognizer) -> Result<T, String>,
    ) -> Result<T, String> {
        // Serialize cold loads and reuse the active SenseVoice dictation slot
        // when possible. An existing Mandarin dictation model stays intact.
        static WAKE_DECODE: Mutex<()> = Mutex::new(());
        let _wake = WAKE_DECODE.try_lock().ok_or("local_wake_helper_busy")?;
        if !active() {
            return Err("wake candidate retired".into());
        }
        if let Some(slot) = MODEL.try_lock() {
            if let Some(model) = slot.as_ref().filter(|model| model.kind == CompanionModel::SenseVoice) {
                return decode(&model.runtime);
            }
        } else {
            return Err("local_wake_helper_busy".into());
        }
        let kind = CompanionModel::SenseVoice;
        let path = kind.model_dir().ok_or_else(|| "请先在本地语音识别设置中下载 SenseVoice。".to_string())?;
        let model = SherpaOfflineRecognizer::load_companion(&path, kind)?;
        if !active() {
            return Err("wake candidate retired".into());
        }
        decode(&model)
    }

    pub(crate) async fn prepare(kind: CompanionModel) -> Result<(), String> {
        tokio::task::spawn_blocking(move || with_model(kind, |_| Ok(())))
            .await.map_err(|error| error.to_string())?
    }

    /// A preview only borrows an already warm and currently available recognizer.
    pub(crate) async fn preview(kind: CompanionModel, pcm: Vec<u8>) -> Result<CompanionPreview, String> {
        if pcm.is_empty() || is_flat_or_isolated_transient(&pcm) {
            return Ok(CompanionPreview::Decoded(String::new()));
        }
        tokio::task::spawn_blocking(move || {
            let Some(slot) = MODEL.try_lock() else { return Ok(CompanionPreview::Deferred); };
            let Some(model) = slot.as_ref().filter(|model| model.kind == kind) else {
                return Ok(CompanionPreview::Deferred);
            };
            let result = if kind == CompanionModel::SenseVoice {
                decode_segments(kind, &pcm, |segment| model.runtime.decode_companion_dictation(segment))
                    .map(|(text, _, _)| text)
            } else {
                model.runtime.decode_companion_dictation(&pcm)
            };
            result.map(|text| CompanionPreview::Decoded(
                if is_empty_local_decode(&text) { String::new() } else { text }
            ))
        })
        .await
        .map_err(|error| error.to_string())?
    }

    #[tokio::test]
    async fn companion_preview_distinguishes_busy_slot_from_silent_audio() {
        let slot = MODEL.lock();
        let kind = CompanionModel::SenseVoice;
        let pcm = [20_u8, 0, 19, 0].repeat(256);
        assert_eq!(preview(kind, pcm).await.unwrap(), CompanionPreview::Deferred);
        assert_eq!(
            preview(kind, vec![0; 1024]).await.unwrap(),
            CompanionPreview::Decoded(String::new()),
        );
        drop(slot);
    }

    #[tokio::test]
    async fn companion_live_decode_does_not_queue_behind_a_cold_or_busy_recognizer() {
        let _initializing = MODEL.lock();
        let result = transcribe_live(
            CompanionModel::Paraformer,
            [20_u8, 0, 19, 0].repeat(256),
            Duration::from_secs(2),
            || true,
        )
        .await;
        assert_eq!(result.unwrap(), CompanionPreview::Deferred);
    }

    #[tokio::test]
    #[ignore = "requires bundled companion models and neutral PCM fixture"]
    async fn companion_preview_recovers_the_same_pcm_after_model_contention() {
        let pcm = std::fs::read(
            std::env::var_os("LISTENER_PREVIEW_CONTENTION_PCM").unwrap()
        ).unwrap();
        for kind in [CompanionModel::SenseVoice, CompanionModel::Paraformer] {
            prepare(kind).await.unwrap();
            let clean = preview(kind, pcm.clone()).await.unwrap();
            assert!(matches!(&clean, CompanionPreview::Decoded(text) if !text.trim().is_empty()));
            {
                let _busy = MODEL.lock();
                assert_eq!(
                    preview(kind, pcm.clone()).await.unwrap(),
                    CompanionPreview::Deferred,
                );
            }
            assert_eq!(preview(kind, pcm.clone()).await.unwrap(), clean);
            let timeout = Duration::from_secs(10);
            let live = transcribe_live(kind, pcm.clone(), timeout, || true).await.unwrap();
            assert_eq!(
                live,
                CompanionPreview::Decoded(transcribe(kind, pcm.clone().into(), timeout).await.unwrap()),
            );
            assert_eq!(
                transcribe_live(kind, pcm.clone(), timeout, || false).await.unwrap(),
                CompanionPreview::Deferred,
                "A queued result for a finished recording must not occupy the model",
            );
        }
    }

    /// In-progress text may be retried. It must not queue behind initialization
    /// or another decode and occupy the recognizer after this recording ends.
    pub(crate) async fn transcribe_live(
        kind: CompanionModel,
        pcm: Vec<u8>,
        timeout: Duration,
        owns_recording: impl Fn() -> bool + Send + 'static,
    ) -> Result<CompanionPreview, String> {
        if pcm.is_empty() || pcm.len() % 2 != 0 {
            return Err("invalid PCM for local dictation".into());
        }
        if is_flat_or_isolated_transient(&pcm) {
            return Ok(if owns_recording() {
                CompanionPreview::Decoded(String::new())
            } else {
                CompanionPreview::Deferred
            });
        }
        let deadline = Instant::now() + timeout;
        let decode = tokio::task::spawn_blocking(move || {
            let Some(slot) = MODEL.try_lock() else {
                return Ok(CompanionPreview::Deferred);
            };
            let Some(model) = slot.as_ref().filter(|model| model.kind == kind) else {
                return Ok(CompanionPreview::Deferred);
            };
            if !owns_recording() {
                return Ok(CompanionPreview::Deferred);
            }
            let text = decode_transcript(kind, &pcm, deadline, &model.runtime, "live");
            text.map(CompanionPreview::Decoded)
        });
        tokio::time::timeout(timeout, decode)
            .await
            .map_err(|_| "Local transcription timed out".to_string())?
            .map_err(|error| error.to_string())?
    }

    fn decode_transcript(
        kind: CompanionModel,
        pcm: &[u8],
        deadline: Instant,
        model: &SherpaOfflineRecognizer,
        stage: &str,
    ) -> Result<String, String> {
        let started = Instant::now();
        let (text, segments, empty_segments) = decode_segments(kind, pcm, |segment| {
            if Instant::now() >= deadline {
                return Err("Local transcription timed out".into());
            }
            model.decode_companion_dictation(segment)
        })?;
        log::info!(
            "[local-dictation] {stage} decode provider={} audio_ms={} inference_ms={} segments={segments} empty_segments={empty_segments} chars={}",
            kind.provider_id(), pcm.len() / 32, started.elapsed().as_millis(), text.chars().count()
        );
        Ok(text)
    }

    pub(crate) async fn transcribe(
        kind: CompanionModel,
        pcm: std::sync::Arc<[u8]>,
        timeout: Duration,
    ) -> Result<String, String> {
        if pcm.is_empty() || pcm.len() % 2 != 0 {
            return Err("invalid PCM for local dictation".into());
        }
        if is_flat_or_isolated_transient(&pcm) {
            return Ok(String::new());
        }
        let deadline = Instant::now() + timeout;
        let decode = tokio::task::spawn_blocking(move || {
            with_model(kind, |model| decode_transcript(kind, &pcm, deadline, model, "final"))
        });
        tokio::time::timeout(timeout, decode)
            .await
            .map_err(|_| "Local transcription timed out".to_string())?
            .map_err(|error| error.to_string())?
    }

    /// File work yields the shared recognizer between decode windows so a
    /// live session can take over. The caller keeps the request until the
    /// worker exits, including cancellation during a native decode.
    pub(crate) async fn transcribe_file(
        kind: CompanionModel,
        pcm: Vec<u8>,
        check_current: impl Fn() -> Result<(), String> + Send + 'static,
    ) -> Result<String, String> {
        tokio::task::spawn_blocking(move || {
            check_current()?;
            let (text, _, _) = decode_segments(kind, &pcm, |segment| {
                check_current()?;
                with_model(kind, |model| {
                    check_current()?;
                    model.decode_companion_dictation(segment)
                })
                .map_err(|error| {
                    if error.starts_with("audio_file_") {
                        error
                    } else {
                        log::warn!("[audio-file] local model failed: {error}");
                        "audio_file_local_model".to_owned()
                    }
                })
            })?;
            check_current()?;
            Ok(text)
        })
        .await
        .map_err(|error| {
            log::warn!("[audio-file] local worker failed: {error}");
            "audio_file_local_model".to_owned()
        })?
    }

    #[cfg(test)]
    #[test]
    #[ignore = "requires local SenseVoice weights and neutral PCM"]
    fn multilingual_captured_wake_preserves_the_first_body_word() {
        let dir = std::path::PathBuf::from(std::env::var_os("LISTENER_TEST_SENSEVOICE_WAKE_DIR").unwrap());
        for (file, phrase, first_body) in [
            ("en_wake_and_body", "Hello Listener", &["please"][..]),
            ("mix_wake_and_body", "小C比", &["你"][..]),
            ("public_yue", "呢幾個字", &["都"][..]),
        ] {
            let pcm = std::fs::read(dir.join(format!("{file}.pcm"))).unwrap();
            let candidate_len = pcm.len().min(3 * 32_000);
            let result = crate::wake_multilingual::confirm(&pcm[..candidate_len], phrase, None).unwrap();
            assert!(result.matched, "{file}: expected prefix");
            let endpoint = result.keyword_end_seconds.unwrap();
            let offset = ((endpoint * 16_000.0).round() as usize) * 2;
            let body = with_model(CompanionModel::SenseVoice, |model|
                model.decode_companion_dictation(&pcm[offset..])).unwrap();
            println!("{file}: end={endpoint:.3}s body={body:?}");
            let body = body.to_lowercase();
            assert!(first_body.iter().any(|first| body.trim_start().starts_with(first)), "{file}: {body:?}");
            let wrong_phrase = crate::wake_multilingual::confirm(&pcm[..candidate_len], "Hello Listeners", None).unwrap();
            assert!(!wrong_phrase.matched, "{file}: wrong phrase");
        }
    }

    #[cfg(test)]
    #[tokio::test]
    #[ignore = "requires existing local SenseVoice weights and public/synthetic PCM"]
    async fn sensevoice_wake_probe_reuses_the_dictation_model_and_returns_source_times() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("LISTENER_TEST_SENSEVOICE_WAKE_DIR").unwrap()
        );
        release().await;
        prepare(CompanionModel::SenseVoice).await.unwrap();
        let initial = with_model(CompanionModel::SenseVoice, |model| {
            Ok(model as *const SherpaOfflineRecognizer as usize)
        }).unwrap();
        for (name, accepted, window_ms) in [
            ("en_wake_and_body", &["hellolistener"][..], 880),
            ("mix_wake_and_body", &["小c比", "小c笔"][..], 880),
            ("public_yue", &["呢几个字", "呢幾個字"][..], 1_680),
        ] {
            let pcm = std::fs::read(dir.join(format!("{name}.pcm"))).unwrap();
            let pcm = &pcm[..window_ms * 32];
            let started = Instant::now();
            let result = with_model(CompanionModel::SenseVoice, |model| {
                assert_eq!(model as *const SherpaOfflineRecognizer as usize, initial);
                model.probe_wake_candidate(pcm)
            }).unwrap();
            let text = result.text.chars().filter(|ch| ch.is_alphanumeric())
                .flat_map(char::to_lowercase).collect::<String>();
            assert!(accepted.iter().any(|phrase| text.starts_with(phrase)), "{name}: {text}");
            assert!(!result.tokens.is_empty(), "{name}");
            assert_eq!(result.tokens.len(), result.timestamps.len(), "{name}");
            assert!(result.timestamps.iter().all(|&time| {
                time.is_finite() && time >= 0.0 && time <= window_ms as f32 / 1000.0
            }), "{name}: {:?}", result.timestamps);
            assert!(result.timestamps.windows(2).all(|pair| pair[0] <= pair[1]), "{name}");
            println!("{name}: inference={}ms tokens={} first={:.2}s last={:.2}s",
                started.elapsed().as_millis(), result.tokens.len(), result.timestamps[0],
                result.timestamps.last().unwrap());
        }
        release().await;
        assert!(MODEL.lock().is_none());
    }

    #[cfg(test)]
    #[tokio::test]
    #[ignore = "requires verified Companion models and public SenseVoice PCM fixtures"]
    async fn sensevoice_decodes_mandarin_english_and_cantonese_on_the_shared_runtime() {
        let dir = std::path::PathBuf::from(std::env::var_os("LISTENER_TEST_SENSEVOICE_PCM_DIR").unwrap());
        prepare(CompanionModel::Paraformer).await.unwrap();
        assert_eq!(MODEL.lock().as_ref().unwrap().kind, CompanionModel::Paraformer);

        let mut mixed = Vec::new();
        for language in ["zh", "en", "yue"] {
            let pcm = std::fs::read(dir.join(format!("{language}.pcm"))).unwrap();
            let text = transcribe(CompanionModel::SenseVoice, pcm.clone().into(), Duration::from_secs(10))
                .await.unwrap();
            assert!(!text.is_empty(), "{language} transcript was empty");
            if language == "en" {
                assert!(text.chars().any(|ch| ch.is_ascii_alphabetic()));
            } else {
                assert!(text.chars().any(|ch| ('\u{3400}'..='\u{9fff}').contains(&ch)));
            }
            println!("{language}: {text}");
            mixed.extend(pcm);
            mixed.extend(vec![0; 16_000]);
        }
        let text = transcribe(CompanionModel::SenseVoice, mixed.into(), Duration::from_secs(10))
            .await.unwrap();
        assert!(text.chars().any(|ch| ch.is_ascii_alphabetic()), "{text}");
        assert!(text.chars().any(|ch| ('\u{3400}'..='\u{9fff}').contains(&ch)), "{text}");
        println!("mixed: {text}");
        assert_eq!(MODEL.lock().as_ref().unwrap().kind, CompanionModel::SenseVoice);
        prepare(CompanionModel::Paraformer).await.unwrap();
        assert_eq!(MODEL.lock().as_ref().unwrap().kind, CompanionModel::Paraformer);
    }

    pub(crate) async fn release() {
        let _ = tokio::task::spawn_blocking(|| drop(MODEL.lock().take())).await;
    }

}

#[cfg(target_os = "windows")]
pub(crate) use windows::{prepare, preview, release, transcribe, transcribe_file, transcribe_live, with_sensevoice_wake_recognizer};

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    fn nonflat_pcm(seconds: usize) -> Vec<u8> {
        [800_i16.to_le_bytes(), (-800_i16).to_le_bytes()].concat()
            .repeat(seconds * SAMPLE_RATE / 2)
    }

    #[test]
    fn companion_flat_pcm_guard_does_not_discard_low_amplitude_voice() {
        let mut pcm = vec![0; SAMPLE_RATE * 2];
        assert!(is_flat_or_isolated_transient(&pcm));
        pcm[842] = 1;
        assert!(!is_flat_or_isolated_transient(&pcm));
        assert!(!is_flat_or_isolated_transient(&[]));
        assert!(!is_flat_or_isolated_transient(&[0]));
        assert!(is_flat_or_isolated_transient(&800_i16.to_le_bytes().repeat(512)));
    }

    #[test]
    fn companion_keeps_recognized_speech_when_the_next_segment_is_blank() {
        let pcm = nonflat_pcm(22);
        for blank in ["", "。", ". …"] {
            let mut responses = ["这两句已经识别出来了。", blank].into_iter();
            let (text, segments, empty_segments) = decode_segments(CompanionModel::Paraformer, &pcm, |_| {
                Ok(responses.next().expect("two segments").to_owned())
            })
            .expect("blank recognition is a successful segment");
            assert_eq!(text, "这两句已经识别出来了。");
            assert_eq!((segments, empty_segments), (1, 1));
            assert!(responses.next().is_none());
        }
    }

    #[test]
    fn companion_chunk_boundaries_do_not_create_line_breaks_inside_speech() {
        let pcm = nonflat_pcm(22);
        for (before, after, joined) in [
            ("看看还能不能再把", "分数扣少一点。", "看看还能不能再把分数扣少一点。"),
            ("Please confirm", "the final numbers.", "Please confirm the final numbers."),
        ] {
            let mut responses = [before, after].into_iter();
            let result = decode_segments(CompanionModel::Paraformer, &pcm, |_| {
                Ok(responses.next().expect("two segments").to_owned())
            }).unwrap();
            assert_eq!(result, (joined.to_owned(), 2, 0));
        }
    }

    #[test]
    fn companion_only_sentence_punctuation_is_blank_but_words_and_symbols_are_kept() {
        let pcm = nonflat_pcm(1);
        for kind in [CompanionModel::Paraformer, CompanionModel::SenseVoice] {
            assert_eq!(decode_segments(kind, &pcm, |_| Ok("。?!".into())).unwrap(), ("".into(), 0, 1));
            for output in ["I.", "好。", "C++", "%", "1.5"] {
                let decoded = decode_segments(kind, &pcm, |_| Ok(output.to_owned())).unwrap();
                assert_eq!(decoded, (output.to_owned(), 1, 0));
            }
        }
    }

    #[test]
    fn companion_long_capture_keeps_the_tail_and_bounds_each_chunk() {
        let mut pcm = Vec::new();
        for _ in 0..(45 * SAMPLE_RATE + 5) {
            pcm.extend_from_slice(&800_i16.to_le_bytes());
        }
        pcm[16 * SAMPLE_RATE * 2..16 * SAMPLE_RATE * 2 + SAMPLE_RATE].fill(0);
        let mut cursor = 0;
        let mut chunks = 0;
        while cursor < pcm.len() {
            let size = segment_end(&pcm[cursor..]);
            assert!(size > 0 && size <= MAX_CHUNK_PCM_BYTES && size % 2 == 0);
            cursor += size;
            chunks += 1;
        }
        assert_eq!(cursor, pcm.len());
        assert_eq!(chunks, 3);
    }
}
