use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Context, Result};
use libloading::Library;
use parking_lot::Mutex;

const MODEL_SHA256: &str = "65a3fb9f5ad7bfb96bf69e0dc4481df97f6ee60513c1d94ce981ba6effd524b1";
const MAX_CHARS: usize = 2_000;

#[repr(C)]
struct PunctuationModelConfig {
    ct_transformer: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
struct PunctuationConfig {
    model: PunctuationModelConfig,
}

type Destroy = unsafe extern "C" fn(*const c_void);
type AddPunct = unsafe extern "C" fn(*const c_void, *const c_char) -> *const c_char;
type FreeText = unsafe extern "C" fn(*const c_char);

struct Punctuation {
    handle: NonNull<c_void>,
    destroy: Destroy,
    add_punct: AddPunct,
    free_text: FreeText,
    _library: Library,
}

// The handle is used only under the process-wide mutex. Moving it between
// workers does not change the CPU ONNX session or permit concurrent calls.
unsafe impl Send for Punctuation {}

impl Drop for Punctuation {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.handle.as_ptr()) };
    }
}

impl Punctuation {
    fn open(path: &Path) -> Result<Self> {
        let actual = crate::speech_vad_windows::sha256_file(path).map_err(|err| anyhow!(err))?;
        anyhow::ensure!(
            actual.eq_ignore_ascii_case(MODEL_SHA256),
            "local punctuation model hash mismatch"
        );
        crate::speech_vad_windows::pin_bundled_vad_onnx_runtime().map_err(|err| anyhow!(err))?;
        let runtime = crate::speech_vad_windows::bundled_vad_runtime_root()
            .context("bundled speech runtime is missing")?;
        let path = CString::new(path.to_string_lossy().as_bytes())?;
        let config = PunctuationConfig {
            model: PunctuationModelConfig {
                ct_transformer: path.as_ptr(),
                num_threads: 1,
                debug: 0,
                provider: c"cpu".as_ptr(),
            },
        };
        unsafe {
            let library = Library::new(runtime.join("sherpa-onnx-c-api.dll"))?;
            let create = library
                .get::<unsafe extern "C" fn(*const PunctuationConfig) -> *mut c_void>(
                    b"SherpaOnnxCreateOfflinePunctuation\0",
                )?;
            let destroy = *library.get(b"SherpaOnnxDestroyOfflinePunctuation\0")?;
            let add_punct = *library.get(b"SherpaOfflinePunctuationAddPunct\0")?;
            let free_text = *library.get(b"SherpaOfflinePunctuationFreeText\0")?;
            let handle =
                NonNull::new(create(&config)).context("create local punctuation session")?;
            Ok(Self {
                handle,
                destroy,
                add_punct,
                free_text,
                _library: library,
            })
        }
    }

    fn propose(&self, text: &str) -> Result<String> {
        let input = CString::new(text)?;
        unsafe {
            let ptr = (self.add_punct)(self.handle.as_ptr(), input.as_ptr());
            anyhow::ensure!(!ptr.is_null(), "local punctuation returned no result");
            let result = CStr::from_ptr(ptr).to_str().map(str::to_owned);
            (self.free_text)(ptr);
            Ok(result?)
        }
    }
}

fn is_chinese(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{2fa1f}')
}

fn is_model_punctuation(c: char) -> bool {
    matches!(
        c,
        ',' | '.' | '?' | '!' | ';' | ':' | '，' | '。' | '？' | '！' | '；' | '：' | '、'
    )
}

fn is_existing_punctuation(c: char) -> bool {
    is_model_punctuation(c)
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '（' | '）' | '「' | '」' | '“' | '”' | '‘' | '’' | '《' | '》' | '…' | '—'
        )
}

// Keep the original bytes and only fill punctuation gaps. The model may
// change casing or spaces, and may split an existing decimal or time.
fn merge_punctuation(original: &str, proposed: &str, preview: bool) -> String {
    let proposed_content: Vec<_> = proposed
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace() && !is_existing_punctuation(*c))
        .collect();
    let original_content: Vec<_> = original
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace() && !is_existing_punctuation(*c))
        .collect();
    if original_content.len() != proposed_content.len()
        || original_content
            .iter()
            .zip(&proposed_content)
            .any(|((_, left), (_, right))| !left.eq_ignore_ascii_case(right))
    {
        return original.to_owned();
    }

    let mut out = String::with_capacity(original.len());
    let mut offset = 0;
    for (index, (&(start, c), &(prediction_start, prediction))) in
        original_content.iter().zip(&proposed_content).enumerate()
    {
        let end = start + c.len_utf8();
        let prediction_end = prediction_start + prediction.len_utf8();
        let next = original_content.get(index + 1);
        let original_gap = &original[end..next.map_or(original.len(), |(pos, _)| *pos)];
        let predicted_gap = &proposed[prediction_end
            ..proposed_content
                .get(index + 1)
                .map_or(proposed.len(), |(pos, _)| *pos)];
        out.push_str(&original[offset..end]);
        offset = end;
        let inside_ascii = next.is_some_and(|(_, next)| {
            (c.is_ascii_alphanumeric() && next.is_ascii_alphanumeric() && original_gap.is_empty())
                || (c.is_ascii_digit() && next.is_ascii_digit())
        });
        if (next.is_some() || !preview)
            && !inside_ascii
            && !original_gap.contains(['\n', '\r'])
            && !original_gap.chars().any(is_existing_punctuation)
        {
            if let Some(mark) = predicted_gap.chars().find(|c| is_model_punctuation(*c)) {
                out.push(mark);
            }
        }
    }
    out.push_str(&original[offset..]);
    out
}

fn punctuation_model_path() -> Option<std::path::PathBuf> {
    crate::persistence::chinese_punctuation_model()
        .ok()
        .filter(|path| path.is_file())
}

#[derive(Default)]
struct PunctuationSlot {
    model: Option<Punctuation>,
    warmup: Option<Arc<()>>,
}

impl PunctuationSlot {
    fn ensure_model(&mut self) -> Option<&Punctuation> {
        self.warmup = None;
        if self.model.is_none() && LOAD_FAILED.get().is_none() {
            let path = punctuation_model_path()?;
            match Punctuation::open(&path) {
                Ok(model) => {
                    log::info!("[local-punctuation] verified Chinese model loaded");
                    self.model = Some(model);
                }
                Err(error) => {
                    let _ = LOAD_FAILED.set(());
                    log::warn!("[local-punctuation] unavailable: {error:#}");
                }
            }
        }
        self.model.as_ref()
    }

    fn complete_warmup(&mut self, request: &Arc<()>) {
        if self.warmup.as_ref().is_some_and(|pending| Arc::ptr_eq(pending, request)) {
            let _ = self.ensure_model();
        }
    }
}

static PUNCTUATION: Mutex<PunctuationSlot> = Mutex::new(PunctuationSlot {
    model: None,
    warmup: None,
});
static LOAD_FAILED: OnceLock<()> = OnceLock::new();

pub(crate) async fn release_punctuation() {
    let _ = tokio::task::spawn_blocking(|| {
        let released = std::mem::take(&mut *PUNCTUATION.lock());
        drop(released);
    }).await;
}

fn warmup_for_live_text(slot: &mut PunctuationSlot) {
    if slot.warmup.is_some() || LOAD_FAILED.get().is_some() {
        return;
    }

    let request = Arc::new(());
    slot.warmup = Some(Arc::clone(&request));
    // Live text can be displayed or written while the optional model is prepared.
    let _worker = tokio::task::spawn_blocking(move || {
        // A final formatter or resource release can supersede a queued warmup.
        PUNCTUATION.lock().complete_warmup(&request);
    });
}

#[derive(Clone, Copy)]
enum PunctuationUse {
    Preview,
    SealedPhrase,
    Final,
}

pub(crate) async fn restore_chinese_punctuation(text: String, preview: bool) -> String {
    let usage = if preview { PunctuationUse::Preview } else { PunctuationUse::Final };
    format_chinese_punctuation(text, usage).await
}

pub(crate) async fn restore_chinese_phrase_punctuation(text: String) -> String {
    format_chinese_punctuation(text, PunctuationUse::SealedPhrase).await
}

async fn format_chinese_punctuation(text: String, usage: PunctuationUse) -> String {
    if !text.chars().any(is_chinese) || text.chars().take(MAX_CHARS + 1).count() > MAX_CHARS {
        return text;
    }
    let wait_for_formatter = matches!(usage, PunctuationUse::Final);
    if !wait_for_formatter {
        let Some(mut slot) = PUNCTUATION.try_lock() else {
            return text;
        };
        if slot.model.is_none() {
            warmup_for_live_text(&mut slot);
            return text;
        }
    }

    let work = text.clone();
    match tokio::task::spawn_blocking(move || {
        let prediction = if wait_for_formatter {
            PUNCTUATION.lock().ensure_model()?.propose(&work)
        } else {
            PUNCTUATION.try_lock()?.model.as_ref()?.propose(&work)
        }.ok()?;
        Some(merge_punctuation(&work, &prediction, matches!(usage, PunctuationUse::Preview)))
    })
    .await
    {
        Ok(Some(result)) => result,
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_punctuation_only_adds_marks_to_original_text() {
        let text = "报价12.5美元到货11:30，你看行吗";
        assert_eq!(
            merge_punctuation(text, "报价12. 5美元，到货11: 30，你看行吗？", false),
            "报价12.5美元，到货11:30，你看行吗？"
        );
        assert_eq!(
            merge_punctuation(text, "报价12.6美元到货11:30，你看行吗？", false),
            text
        );
        assert_eq!(
            merge_punctuation("我用Listener转写", "我用listener，转写。", false),
            "我用Listener，转写。"
        );
    }

    #[test]
    fn local_punctuation_preview_does_not_add_a_final_mark() {
        assert_eq!(
            merge_punctuation("你好你看行吗", "你好，你看行吗？", true),
            "你好，你看行吗"
        );
        assert_eq!(
            merge_punctuation("你看行吗？", "你看行吗。", true),
            "你看行吗？"
        );
    }

    #[tokio::test]
    async fn local_punctuation_live_text_keeps_going_when_formatter_is_busy() {
        // Simulate initialization or formatting that is already in progress.
        let slot = PUNCTUATION.lock();
        let source = "你好现在有用吗".to_string();
        let preview = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            restore_chinese_punctuation(source.clone(), true),
        ).await;
        let phrase = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            restore_chinese_phrase_punctuation(source.clone()),
        ).await;
        drop(slot);
        assert_eq!(preview.expect("preview waited for the formatter"), source);
        assert_eq!(phrase.expect("sealed phrase waited for the formatter"), source);
    }

    #[test]
    fn local_punctuation_released_or_superseded_warmup_cannot_reload() {
        let earlier = Arc::new(());
        let current = Arc::new(());
        let mut slot = PunctuationSlot {
            model: None,
            warmup: Some(Arc::clone(&current)),
        };
        slot.complete_warmup(&earlier);
        assert!(Arc::ptr_eq(slot.warmup.as_ref().unwrap(), &current));

        drop(std::mem::take(&mut slot));
        slot.complete_warmup(&current);
        assert!(slot.model.is_none());
        assert!(slot.warmup.is_none());
    }

    #[tokio::test]
    #[ignore = "requires the verified optional CT-Transformer model in the local cache"]
    async fn local_punctuation_cold_preview_emits_text_and_warms_for_the_next_preview() {
        use std::time::Duration;

        punctuation_model_path().expect("provide the real CT-Transformer fixture");
        release_punctuation().await;

        let raw = "你好现在有用吗就是在这个预览那些东西能出得来吗".to_string();
        assert_eq!(restore_chinese_punctuation(raw.clone(), true).await, raw);

        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if PUNCTUATION.try_lock().is_some_and(|slot| slot.model.is_some()) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the scheduled preview warmup did not finish");

        let preview = restore_chinese_punctuation(raw.clone(), true).await;
        let phrase = restore_chinese_phrase_punctuation(raw.clone()).await;
        let final_text = restore_chinese_punctuation(raw.clone(), false).await;
        assert_eq!(phrase, final_text);
        let writing = |text: &str| -> String {
            text.chars().filter(|ch| !is_model_punctuation(*ch)).collect()
        };
        assert_ne!(preview, raw);
        assert_eq!(writing(&preview), raw);
        assert_eq!(writing(&final_text), raw);
        assert_eq!(final_text.strip_suffix('？'), Some(preview.as_str()));
        release_punctuation().await;
    }

    #[test]
    #[ignore = "requires the verified optional CT-Transformer model in the local cache"]
    fn local_punctuation_runtime_restores_chinese() {
        let Some(model) = punctuation_model_path() else {
            return;
        };
        let punctuator = Punctuation::open(&model).unwrap();
        let raw = "你好现在有用吗就是在这个预览那些东西能出得来吗";
        let suggestion = punctuator.propose(raw).unwrap();
        let final_text = merge_punctuation(raw, &suggestion, false);
        assert!(final_text.ends_with('？'), "{final_text}");
        assert!(
            final_text.contains('，') || final_text.matches('？').count() == 2,
            "{final_text}"
        );
    }
}
