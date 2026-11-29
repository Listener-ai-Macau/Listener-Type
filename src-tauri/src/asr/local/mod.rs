//! 本地 ASR 引擎入口。
//!
//! macOS 使用 Qwen3-ASR，Windows 使用共享的 Companion 本地模型适配层。

pub mod cache;
pub mod download;
#[cfg(target_os = "windows")]
pub(crate) mod companion_provider;
#[cfg(target_os = "windows")]
mod wake_audio;
mod local_provider;
pub mod models;
pub mod paraformer;
pub(crate) mod companion_models;
#[cfg(target_os = "windows")]
mod companion_download;
#[cfg(target_os = "windows")]
pub(crate) mod punctuation;
pub mod test_run;
pub mod wake_helper;

pub use cache::LocalAsrCache;

#[cfg(target_os = "macos")]
mod qwen_engine;
#[cfg(target_os = "macos")]
mod qwen_ffi;

#[cfg(target_os = "macos")]
pub use local_provider::LocalQwenAsr;
#[cfg(target_os = "macos")]
pub use qwen_engine::QwenAsrEngine;

#[cfg(target_os = "macos")]
pub use download::{DownloadManager, Mirror};
#[cfg(target_os = "macos")]
pub use models::{ModelId, ModelStatus};

/// 本地 Qwen3-ASR 在 active_asr 字段里的标识；与前端 ASR_PRESETS 的 id 对齐。
pub const PROVIDER_ID: &str = "local-qwen3";

pub fn is_local_qwen3(id: &str) -> bool {
    id == PROVIDER_ID
}
