//! Local persistence: history JSON, user preferences JSON, vocab JSON, and
//! platform-backed credentials vault.
//!
//! Storage roots:
//! - macOS:   `~/Library/Application Support/Listener Type`
//! - Windows: `%APPDATA%\Listener Type`
//! - Linux:   `$XDG_DATA_HOME/Listener Type` or `~/.local/share/Listener Type`
//!
//! Credential storage policy: provider credentials are stored in the OS
//! credential vault (macOS Keychain, Windows Credential Manager, Linux keyring).
//! A legacy plaintext JSON file is read once as a migration source and removed
//! after a successful vault write; new writes never persist plaintext secrets.

#[cfg(test)]
use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::types::{
    builtin_style_pack_for_mode, builtin_style_pack_id, builtin_style_packs,
    default_active_style_pack_id, CorrectionRule, CustomStylePrompts, DictationSession,
    DictionaryEntry, PolishMode, StylePack, StylePackExample, StylePackKind, UserPreferences,
    VocabPresetStore,
};

const HISTORY_CAP: usize = 200;
const HISTORY_FILE: &str = "history.json";
const PREFERENCES_FILE: &str = "preferences.json";
const STYLE_PACKS_FILE: &str = "style-packs.json";
const STYLE_PACK_ASSETS_DIR: &str = "style-pack-assets";
/// 与 Swift `Sources/ListenerTypePersistence/DictionaryStore.swift` 同名，
/// 让旧版词汇表在升级后无缝继承。**不要**改成 `vocab.json`，会丢用户数据。
const VOCAB_FILE: &str = "dictionary.json";
const CORRECTION_RULES_FILE: &str = "correction-rules.json";
const CORRECTION_NUM_TOKEN: &str = "{num}";
const VOCAB_PRESETS_FILE: &str = "vocab-presets.json";
const ATOMIC_WRITE_RETRY_DELAYS_MS: [u64; 6] = [20, 50, 100, 200, 350, 500];

/// 旧版 plaintext JSON 凭据路径。仅作为迁移来源；成功写入系统凭据库后会删除。
const LEGACY_CREDS_DIR: &str = ".listener-type";
const LEGACY_CREDS_FILE: &str = "credentials.json";

#[path = "persistence/credential_scope.rs"]
mod credential_scope;

const KEYRING_CREDENTIALS_ACCOUNT: &str = "credentials.v1";
const KEYRING_CREDENTIALS_CHUNK_PREFIX: &str = "credentials.v1.chunk.";
// Windows Credential Manager caps one credential blob at 2560 bytes. keyring stores
// passwords as UTF-16 on Windows, so keep each JSON chunk comfortably below that.
const KEYRING_CHUNK_MAX_UTF16_UNITS: usize = 1000;

static CREDENTIALS_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn credentials_lock() -> &'static Mutex<()> {
    CREDENTIALS_LOCK.get_or_init(|| Mutex::new(()))
}

/// Process-wide credentials cache.
///
/// Without this cache every `CredentialsVault::get_*` / `snapshot` call hits
/// `load_credentials()` → `load_keyring_credentials()` which reads the
/// manifest entry plus every chunk entry from the OS keyring. On macOS each
/// distinct keychain entry has its own ACL — so an ad-hoc-signed binary (or
/// any binary whose ACL grants haven't been set up yet) prompts on every read
/// of every entry. A single dictation cycle reads credentials 5–10 times,
/// times (1 manifest + N chunks) entries → tens of "Listener Type wants to use
/// the keychain" prompts per recording.
///
/// With this cache the first read populates `Some(CredsRoot)` and every
/// subsequent read in the same process is silent. `save_credentials` keeps
/// the cache in sync after writes so Settings → Recording credential edits
/// take effect immediately.
///
/// Cross-process changes (e.g. user edits via `security` CLI, or another
/// instance of the app — single-instance is enforced but defense in depth)
/// will be invisible until the next process launch. Acceptable trade-off
/// per the credential vault contract: the keyring is owned by this app.
static CREDENTIALS_CACHE: OnceLock<Mutex<Option<CredsRoot>>> = OnceLock::new();

fn credentials_cache() -> &'static Mutex<Option<CredsRoot>> {
    CREDENTIALS_CACHE.get_or_init(|| Mutex::new(None))
}

fn store_credentials_cache(root: &CredsRoot) {
    *credentials_cache().lock() = Some(root.clone());
}

#[cfg(test)]
fn reset_credentials_cache_for_tests() {
    *credentials_cache().lock() = None;
}

// ───────────────────────── path helpers ─────────────────────────

fn app_profile_dir_name() -> &'static str {
    "Listener Type"
}

#[cfg(test)]
thread_local! {
    static TEST_DATA_DIR_OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn default_test_data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::temp_dir().join(format!(
            "listener-type-test-data-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ))
    })
    .clone()
}

fn data_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_DATA_DIR_OVERRIDE.with(|slot| slot.borrow().clone()) {
        return Ok(path);
    }
    // 诊断 / 便携版 / 测试覆盖：显式指定的 data dir 优先（绝对路径）。生产路径不
    // set 这个 env，仍走平台默认（APPDATA / ~/Library/Application Support / XDG_DATA_HOME）。
    // 便携版或排障时可重定向整个用户数据目录，避免污染系统 Application Support。
    if let Ok(custom) = std::env::var("LISTENER_TYPE_DATA_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    #[cfg(test)]
    {
        Ok(default_test_data_dir())
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME").context("HOME not set")?;
            Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(app_profile_dir_name()))
        }

        #[cfg(target_os = "windows")]
        {
            let appdata = std::env::var("APPDATA").context("APPDATA not set")?;
            Ok(PathBuf::from(appdata).join(app_profile_dir_name()))
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
                if !xdg.is_empty() {
                    return Ok(PathBuf::from(xdg).join(app_profile_dir_name()));
                }
            }
            let home = std::env::var("HOME").context("HOME not set")?;
            Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join(app_profile_dir_name()))
        }
    }
}

pub(crate) fn speaker_verification_root() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(root) = std::env::var_os("LISTENER_SPEAKER_MODEL_ROOT") {
        let root=PathBuf::from(root);
        if !root.is_dir() { return Err(anyhow!("explicit saved speaker model root is unavailable")); }
        return Ok(root);
    }
    let dir = data_dir()?.join("models").join("speaker-verification");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub(crate) fn capsule_placement_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("capsule-position.json"))
}

pub(crate) fn ui_locale_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("ui-locale.json"))
}

pub(crate) fn write_ui_locale(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    atomic_write(path, bytes)
}

pub(crate) fn local_device_layouts_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("device-layouts.json"))
}

pub(crate) fn saved_text_drafts_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("saved-text-drafts.json"))
}
pub(crate) fn write_saved_text_drafts(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    atomic_write(path, bytes)
}

pub(crate) fn write_local_device_layouts(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
    atomic_write(path, bytes)
}

pub(crate) fn write_capsule_placement(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write(path, bytes)
}

fn ensure_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("create dir failed: {}", dir.display()))?;
    Ok(())
}

/// 本地 ASR 模型根目录：`<data_dir>/models/qwen3-asr/`。
/// 子目录 = 模型 id（如 `qwen3-asr-0.6b`），存 antirez `download_model.sh`
/// 列出的 5–7 个文件。
pub fn local_models_root() -> Result<PathBuf> {
    let dir = data_dir()?.join("models").join("qwen3-asr");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// Optional content weights are user data; MSI upgrades never remove this cache.
pub(crate) fn content_recovery_model_root() -> Result<PathBuf> {
    let dir = data_dir()?.join("models").join("content-recovery");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// Offline translation is opt-in user data. Merely querying readiness creates
/// no directory, downloads no files, and changes no recording/provider settings.
pub(crate) fn offline_translation_root() -> Result<PathBuf> {
    Ok(data_dir()?.join("models/offline-translation"))
}

/// 录音归档目录：`<data_dir>/recordings/`。
/// 仅当用户开 `prefs.record_audio_for_debug` 时才会有内容（每次会话一个 `<session_id>.wav`）。
/// 同样受 `history_retention_days` 清理（写入新文件时顺手裁旧的）。
pub fn recordings_root() -> Result<PathBuf> {
    let dir = data_dir()?.join("recordings");
    ensure_dir(&dir)?;
    Ok(dir)
}

/// 双重 cap 清理 `recordings/*.wav`，并连带清理同 session 的 ASR trace sidecar：
/// - `retention_days > 0` → 把超过 N 天的删掉（沿用 history 的 retention 逻辑）。
/// - `max_entries == Some(n)` → 按 mtime 倒序保留最新的 n 条（clamp 到 1..=HISTORY_CAP）；
///   `None` 时退回 HISTORY_CAP (200) 硬上限，避免无限增长。
/// 调用方：每次新建一条录音前。失败仅打 warn，避免影响主路径。
pub fn prune_recordings(retention_days: u32, max_entries: Option<u32>) -> Result<()> {
    let dir = match data_dir() {
        Ok(d) => d.join("recordings"),
        Err(_) => return Ok(()),
    };
    if !dir.exists() {
        return Ok(());
    }

    // Reap trace sidecars whose WAV was removed or never completed.
    for entry in fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json")
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".asr-trace.json"))
        {
            let wav = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".asr-trace.json"))
                .map(|n| path.with_file_name(format!("{n}.wav")));
            if wav.as_ref().is_some_and(|p| !p.exists()) {
                let _ = fs::remove_file(path);
            }
        }
    }

    // 第一步：按天清理。仅扫 .wav，跟第二步保持一致；metadata 读不到的文件按"过期"处理
    // —— fs 损坏 / 未来格式不一致的孤儿文件应当被回收而不是无限累积。
    if retention_days > 0 {
        let cutoff = std::time::SystemTime::now()
            - std::time::Duration::from_secs(u64::from(retention_days) * 24 * 3600);
        for entry in fs::read_dir(&dir).context("read recordings dir")?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("wav") {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            if modified < cutoff {
                if let Err(err) = fs::remove_file(&path) {
                    log::warn!("[recordings] prune (days) remove failed for {path:?}: {err}");
                }
                let _ = fs::remove_file(path.with_extension("asr-trace.json"));
            }
        }
    }

    // 第二步：按条数清理。剩下的 wav 按 mtime 倒序，超出 cap 的删掉。
    let cap = max_entries
        .map(|n| (n as usize).clamp(1, HISTORY_CAP))
        .unwrap_or(HISTORY_CAP);
    let mut entries: Vec<(PathBuf, std::time::SystemTime)> = fs::read_dir(&dir)
        .context("read recordings dir")?
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            // 只看 .wav，避免误删未来其他类型的归档文件。
            if path.extension().and_then(|ext| ext.to_str()) != Some("wav") {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect();
    if entries.len() <= cap {
        return Ok(());
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1));
    for (path, _) in entries.into_iter().skip(cap) {
        if let Err(err) = fs::remove_file(&path) {
            log::warn!(
                "[recordings] prune (count) remove failed for {:?}: {err}",
                path
            );
        }
        let _ = fs::remove_file(path.with_extension("asr-trace.json"));
    }
    Ok(())
}

/// 单个 session 的录音文件路径。不保证文件已存在（DictationSession.has_audio_recording
/// 决定文件是否被写过）。前端用 `read_audio_recording` IPC 读字节流喂 HTMLAudio。
pub fn recording_path_for_session(session_id: &str) -> Result<PathBuf> {
    Ok(recordings_root()?.join(format!("{session_id}.wav")))
}

pub fn asr_trace_path_for_session(session_id: &str) -> Result<PathBuf> {
    Ok(recordings_root()?.join(format!("{session_id}.asr-trace.json")))
}

#[cfg(target_os = "windows")]
pub(crate) fn chinese_punctuation_model() -> Result<PathBuf> {
    let models = data_dir()?.join("models");
    let current = models.join("local-punctuation/model.int8.onnx");
    if current.is_file() {
        return Ok(current);
    }
    Ok(models.join("foundry-local/punctuation/model.int8.onnx"))
}

/// Atomic write: write to `*.tmp` first, then replace the target path.
/// Windows falls back to copy-over when an existing file blocks rename.
fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("listener-type-data");
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&tmp_path, contents)
        .with_context(|| format!("write tmp failed: {}", tmp_path.display()))?;
    let attempt_count = ATOMIC_WRITE_RETRY_DELAYS_MS.len() + 1;
    let mut last_error = String::new();
    for attempt in 0..attempt_count {
        match replace_tmp_file(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_error = err.to_string();
                if attempt < ATOMIC_WRITE_RETRY_DELAYS_MS.len() {
                    std::thread::sleep(std::time::Duration::from_millis(
                        ATOMIC_WRITE_RETRY_DELAYS_MS[attempt],
                    ));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(anyhow!(
        "replace failed after {attempt_count} attempts: {last_error}"
    ))
    .with_context(|| format!("replace failed: {}", path.display()))
}

fn replace_tmp_file(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    match fs::rename(tmp_path, path) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            #[cfg(target_os = "windows")]
            {
                match fs::copy(tmp_path, path) {
                    Ok(_) => {
                        let _ = fs::remove_file(tmp_path);
                        Ok(())
                    }
                    Err(copy_err) => {
                        log::debug!(
                            "[persistence] tmp replace failed: rename={rename_err}; copy_fallback={copy_err}"
                        );
                        Err(copy_err)
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(rename_err)
            }
        }
    }
}

fn read_or_default<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let bytes = fs::read(path).with_context(|| format!("read failed: {}", path.display()))?;
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(&bytes)
        .with_context(|| format!("decode failed: {}", path.display()))
}

fn read_preferences(path: &Path) -> Result<UserPreferences> {
    if !path.exists() {
        return Ok(UserPreferences::default());
    }
    let bytes = fs::read(path).with_context(|| format!("read failed: {}", path.display()))?;
    if bytes.is_empty() {
        return Ok(UserPreferences::default());
    }
    let mut prefs = serde_json::from_slice::<UserPreferences>(&bytes)
        .with_context(|| format!("decode failed: {}", path.display()))?;

    // The streaming switch is retired. Persist the normalized value even when
    // an old client had already written its migration marker alongside false.
    let raw_prefs = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
    let local_provider_migrated = raw_prefs
        .as_ref()
        .and_then(|value| value.get("activeAsrProvider"))
        .and_then(|provider| provider.as_str())
        .is_some_and(|provider| provider != prefs.active_asr_provider);
    let retired_local_fields_present = cfg!(target_os = "windows")
        && raw_prefs.as_ref().is_some_and(|value| {
            [
                "foundryLocalAsrModel",
                "foundryLocalRuntimeSource",
                "foundryLocalAsrLanguageHint",
                "foundryLocalAsrKeepLoadedSecs",
            ]
            .iter()
            .any(|key| value.get(key).is_some())
        });
    let streaming_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("streamingInsertDefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    let streaming_insert_enabled = raw_prefs
        .as_ref()
        .and_then(|value| value.get("streamingInsert"))
        .and_then(|flag| flag.as_bool())
        .unwrap_or(false);
    let dictation_input_source_has_user_override_marker = raw_prefs
        .as_ref()
        .and_then(|value| value.get("dictationInputSourceUserOverridden"))
        .is_some();
    let device_status_led_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("deviceStatusLedDefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    let device_key_led_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("deviceKeyLedDefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    let device_led_brightness_102_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("deviceLedBrightness102DefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    let active_asr_provider_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("activeAsrProviderDefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    let remove_filler_words_default_migrated = raw_prefs
        .as_ref()
        .and_then(|value| {
            value
                .get("removeFillerWordsDefaultMigrated")
                .and_then(|flag| flag.as_bool())
        })
        .unwrap_or(false);
    if !active_asr_provider_default_migrated {
        prefs.active_asr_provider_default_migrated = true;
    }
    if !streaming_default_migrated
        || !streaming_insert_enabled
        || !dictation_input_source_has_user_override_marker
        || !device_status_led_default_migrated
        || !device_key_led_default_migrated
        || !device_led_brightness_102_default_migrated
        || !active_asr_provider_default_migrated
        || local_provider_migrated
        || retired_local_fields_present
        || !remove_filler_words_default_migrated
    {
        match serde_json::to_vec_pretty(&prefs)
            .context("encode prefs failed")
            .and_then(|json| atomic_write(path, &json))
        {
            Ok(()) => log::info!("[prefs] migrated default preference markers"),
            Err(err) => log::warn!(
                "[prefs] failed to persist default preference markers for {}: {}",
                path.display(),
                err
            ),
        }
    }

    Ok(prefs)
}

// ───────────────────────── credentials vault ─────────────────────────
//
// 正常读写走系统凭据库；旧 plaintext JSON 只作为迁移来源。为保持多 provider
// schema 与 active provider 状态，凭据库里保存一个 v1 JSON payload；payload 会按平台
// 凭据库限制拆成多个条目，避免 Windows 单条凭据 2560 bytes 限制。
//
// v1 schema：
//   {
//     "version": 1,
//     "active": { "asr": "<id>", "llm": "<id>" },
//     "providers": {
//       "asr": { "<id>": { "appKey", "accessKey", "resourceId", "apiKey", "baseURL", "model", "vocabularyId" } },
//       "llm": { "<id>": { "displayName", "apiKey", "baseURL", "model", "temperature", "extraHeaders" } }
//     }
//   }
//
// "ark.api_key"/"volcengine.app_key" 等账户名按 Swift 语义路由到 active provider。

use std::collections::HashMap;

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
#[allow(non_snake_case)]
struct CredsRoot {
    #[serde(default = "credsroot_default_version")]
    version: u32,
    #[serde(default)]
    active: CredsActive,
    #[serde(default)]
    providers: CredsProviders,
    #[serde(default)]
    marketplace: CredsMarketplace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_account: Option<String>,
}

fn credsroot_default_version() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct CredsActive {
    #[serde(default = "creds_default_asr")]
    asr: String,
    #[serde(default = "creds_default_llm")]
    llm: String,
}

impl Default for CredsActive {
    fn default() -> Self {
        Self {
            asr: creds_default_asr(),
            llm: creds_default_llm(),
        }
    }
}

fn creds_default_asr() -> String {
    "volcengine".into()
}
fn creds_default_llm() -> String {
    "ark".into()
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
struct CredsProviders {
    #[serde(default)]
    asr: HashMap<String, CredsAsrEntry>,
    #[serde(default)]
    llm: HashMap<String, CredsLlmEntry>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
struct CredsMarketplace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    github: Option<MarketplaceGithubCredentials>,
}

impl CredsMarketplace {
    fn is_empty(&self) -> bool {
        self.github
            .as_ref()
            .map(|credentials| credentials.is_empty())
            .unwrap_or(true)
    }
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
#[allow(non_snake_case)]
struct CredsAsrEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    speechApiKey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    apiKey: Option<String>,
    /// Historical vault payloads used `baseUrl`; keep reading them so ASR
    /// endpoints do not silently fall back to the wrong default.
    #[serde(alias = "baseUrl", skip_serializing_if = "Option::is_none")]
    baseURL: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    appKey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accessKey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resourceId: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocabularyId: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxyMode: Option<String>,
    #[serde(alias = "proxyUrl", skip_serializing_if = "Option::is_none")]
    proxyURL: Option<String>,
}

impl CredsAsrEntry {
    fn is_empty(&self) -> bool {
        self.apiKey.as_deref().unwrap_or("").is_empty()
            && self.speechApiKey.as_deref().unwrap_or("").is_empty()
            && self.baseURL.as_deref().unwrap_or("").is_empty()
            && self.model.as_deref().unwrap_or("").is_empty()
            && self.appKey.as_deref().unwrap_or("").is_empty()
            && self.accessKey.as_deref().unwrap_or("").is_empty()
            && self.resourceId.as_deref().unwrap_or("").is_empty()
            && self.vocabularyId.as_deref().unwrap_or("").is_empty()
            && self.proxyMode.as_deref().unwrap_or("").is_empty()
            && self.proxyURL.as_deref().unwrap_or("").is_empty()
    }
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
#[allow(non_snake_case)]
struct CredsLlmEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    displayName: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    apiKey: Option<String>,
    /// Settings UI / older vault writes used `baseUrl` (camelCase Url). Without
    /// this alias, DeepSeek/OpenAI keys stayed valid but the endpoint fell back
    /// to the ARK default → HTTP 401 "API key format is incorrect" (owner
    /// 2026-08-05 sessions). Always serialize as `baseURL` going forward.
    #[serde(alias = "baseUrl", skip_serializing_if = "Option::is_none")]
    baseURL: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extraHeaders: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxyMode: Option<String>,
    #[serde(alias = "proxyUrl", skip_serializing_if = "Option::is_none")]
    proxyURL: Option<String>,
}

impl CredsLlmEntry {
    fn is_empty(&self) -> bool {
        self.displayName.as_deref().unwrap_or("").is_empty()
            && self.apiKey.as_deref().unwrap_or("").is_empty()
            && self.baseURL.as_deref().unwrap_or("").is_empty()
            && self.model.as_deref().unwrap_or("").is_empty()
            && self.temperature.is_none()
            && self
                .extraHeaders
                .as_ref()
                .map(|h| h.is_empty())
                .unwrap_or(true)
            && self.proxyMode.as_deref().unwrap_or("").is_empty()
            && self.proxyURL.as_deref().unwrap_or("").is_empty()
    }
}

fn credentials_path() -> Result<PathBuf> {
    // An opt-in private profile must never read, migrate, or delete the daily
    // profile's old plaintext credentials, even if its own vault is missing or
    // its namespace is invalid. Private credentials stay in its OS vault only.
    if std::env::var_os("LISTENER_TYPE_CREDENTIAL_NAMESPACE").is_some() {
        return Err(anyhow!("private profiles do not use legacy credential files"));
    }
    // macOS / Linux: ~/.listener-type/credentials.json (与 Swift 同源)
    // Windows: %APPDATA%\Listener Type\credentials.json (Windows 没有标准 HOME 环境变量)
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var("APPDATA").context("APPDATA not set")?;
        return Ok(PathBuf::from(appdata)
            .join("Listener Type")
            .join(LEGACY_CREDS_FILE));
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").context("HOME not set")?;
        Ok(PathBuf::from(home)
            .join(LEGACY_CREDS_DIR)
            .join(LEGACY_CREDS_FILE))
    }
}

fn keyring_entry() -> Result<keyring::Entry> {
    keyring_entry_for(KEYRING_CREDENTIALS_ACCOUNT)
}

fn keyring_entry_for(account: &str) -> Result<keyring::Entry> {
    #[cfg(test)]
    if let Some(service) = TEST_CREDENTIAL_SERVICE.with(|value| value.borrow().clone()) {
        return keyring::Entry::new(&service, account).context("open isolated test credential vault");
    }
    let namespace = std::env::var_os("LISTENER_TYPE_CREDENTIAL_NAMESPACE");
    let profile_dir = std::env::var_os("LISTENER_TYPE_DATA_DIR");
    let service = credential_scope::service_name(
        CredentialsVault::SERVICE_NAME,
        namespace.as_deref(),
        profile_dir.as_deref(),
    )
    .map_err(|message| anyhow!(message))?;
    keyring::Entry::new(&service, account)
        .context("open system credential vault")
}

#[cfg(test)]
thread_local! {
    static TEST_CREDENTIAL_SERVICE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn clean_credentials(root: &CredsRoot) -> CredsRoot {
    let mut cleaned = root.clone();
    cleaned.providers.asr.retain(|_, v| !v.is_empty());
    cleaned.providers.llm.retain(|_, v| !v.is_empty());
    if cleaned.marketplace.is_empty() {
        cleaned.marketplace.github = None;
    }
    cleaned
}

fn read_legacy_credentials_file(path: &Path) -> Option<CredsRoot> {
    if !path.exists() {
        return None;
    }
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("[vault] read legacy {} failed: {}", path.display(), e);
            return None;
        }
    };
    match serde_json::from_slice::<CredsRoot>(&bytes) {
        Ok(root) => Some(root),
        Err(e) => {
            log::warn!("[vault] parse legacy {} failed: {}", path.display(), e);
            None
        }
    }
}

fn remove_legacy_credentials_file() -> Result<()> {
    let Ok(path) = credentials_path() else {
        return Ok(());
    };
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("remove legacy credentials file {}", path.display()))?;
    }
    Ok(())
}

fn remove_legacy_credentials_file_best_effort() {
    if let Err(e) = remove_legacy_credentials_file() {
        log::warn!("[vault] remove legacy credentials file failed: {e}");
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CredsChunkManifest {
    listener_type_credentials_storage: String,
    version: u32,
    /// 旧版本（v1 早期）每次 save 都生成新 UUID 作为 chunk account 命名前缀，
    /// 这让 macOS Keychain 的「始终允许」每次保存后失效 → 反复弹 ACL 弹窗。
    /// 现在 save 总用稳定 chunk.{index} 名，此字段仅向后兼容旧 manifest 读取。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
    chunks: usize,
}

/// 旧版（generation=Some）：`credentials.v1.chunk.<UUID>.{index}`
/// 新版（generation=None）：`credentials.v1.chunk.{index}` —— 稳定名，ACL 长期有效
fn chunk_account(generation: Option<&str>, index: usize) -> String {
    match generation {
        Some(gen) => format!("{KEYRING_CREDENTIALS_CHUNK_PREFIX}{gen}.{index}"),
        None => format!("{KEYRING_CREDENTIALS_CHUNK_PREFIX}{index}"),
    }
}

fn chunk_json_payload(json: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_units = 0usize;
    for ch in json.chars() {
        let units = ch.len_utf16();
        if !current.is_empty() && current_units + units > KEYRING_CHUNK_MAX_UTF16_UNITS {
            chunks.push(std::mem::take(&mut current));
            current_units = 0;
        }
        current.push(ch);
        current_units += units;
    }
    if !current.is_empty() || json.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn read_chunk_manifest(json: &str) -> Option<CredsChunkManifest> {
    let manifest = serde_json::from_str::<CredsChunkManifest>(json).ok()?;
    if manifest.listener_type_credentials_storage == "chunked" && manifest.version == 1 {
        Some(manifest)
    } else {
        None
    }
}

fn get_keyring_password(account: &str) -> Result<Option<String>> {
    match keyring_entry_for(account)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => {
            Err(anyhow!(e)).with_context(|| format!("read system credential vault {account}"))
        }
    }
}

fn delete_keyring_password(account: &str) {
    match keyring_entry_for(account).and_then(|entry| {
        entry
            .delete_credential()
            .with_context(|| format!("delete system credential vault {account}"))
    }) {
        Ok(()) | Err(_) => {}
    }
}

fn load_keyring_credentials() -> Result<Option<CredsRoot>> {
    let Some(json_or_manifest) = get_keyring_password(KEYRING_CREDENTIALS_ACCOUNT)? else {
        return Ok(None);
    };

    let manifest = read_chunk_manifest(&json_or_manifest)
        .ok_or_else(|| anyhow!("invalid system credential vault manifest"))?;
    let mut json = String::new();
    for index in 0..manifest.chunks {
        let account = chunk_account(manifest.generation.as_deref(), index);
        let chunk = get_keyring_password(&account)?
            .ok_or_else(|| anyhow!("missing system credential vault chunk {index}"))?;
        json.push_str(&chunk);
    }

    // Windows Credential Manager blobs sometimes carry a trailing NUL that
    // serde rejects as "trailing characters". Strip before parse.
    let json = json.trim_end_matches(['\0', '\u{0}']).trim();
    serde_json::from_str::<CredsRoot>(json)
        .map(Some)
        .context("decode system credential vault payload")
}

fn load_legacy_keyring_credentials() -> CredsRoot {
    match load_legacy_keyring_credentials_for_update() {
        Ok(root) => root,
        Err(e) => {
            log::warn!("[vault] read legacy vault credentials failed: {e}");
            CredsRoot::default()
        }
    }
}

fn load_legacy_keyring_credentials_for_update() -> Result<CredsRoot> {
    let mut root = CredsRoot::default();
    for account in CredentialAccount::all() {
        let legacy_account = account.keyring_account();
        match get_keyring_password(legacy_account) {
            Ok(Some(value)) => write_account(&mut root, *account, Some(value)),
            Ok(None) => {}
            Err(e) => return Err(e.context(format!("read legacy vault {legacy_account}"))),
        }
    }
    Ok(clean_credentials(&root))
}

fn remove_legacy_keyring_credentials() {
    for account in CredentialAccount::all() {
        delete_keyring_password(account.keyring_account());
    }
}

fn load_legacy_credentials() -> Option<CredsRoot> {
    credentials_path()
        .ok()
        .and_then(|p| read_legacy_credentials_file(&p))
}

fn legacy_vault_has_credentials(root: &CredsRoot) -> bool {
    !root.providers.asr.is_empty() || !root.providers.llm.is_empty() || !root.marketplace.is_empty()
}

fn load_legacy_sources_without_migration() -> CredsRoot {
    if let Some(legacy) = load_legacy_credentials() {
        return legacy;
    }

    let legacy_vault = load_legacy_keyring_credentials();
    if legacy_vault_has_credentials(&legacy_vault) {
        return legacy_vault;
    }

    CredsRoot::default()
}

fn migrate_legacy_sources() -> CredsRoot {
    match migrate_legacy_sources_for_update() {
        Ok(root) => root,
        Err(e) => {
            log::warn!("[vault] legacy credential migration failed: {e}");
            load_legacy_sources_without_migration()
        }
    }
}

fn migrate_legacy_sources_for_update() -> Result<CredsRoot> {
    if let Some(legacy) = load_legacy_credentials() {
        save_credentials(&legacy)?;
        remove_legacy_keyring_credentials();
        return Ok(legacy);
    }

    let legacy_vault = load_legacy_keyring_credentials_for_update()?;
    if legacy_vault_has_credentials(&legacy_vault) {
        save_credentials(&legacy_vault)?;
        remove_legacy_keyring_credentials();
        return Ok(legacy_vault);
    }

    Ok(CredsRoot::default())
}

fn load_credentials() -> CredsRoot {
    if let Some(cached) = credentials_cache().lock().as_ref().cloned() {
        return cached;
    }
    match load_keyring_credentials() {
        Ok(Some(root)) => {
            // 不在这里调 remove_legacy_keyring_credentials() —— 它内部对每个
            // 旧 account 各做一次 keyring delete，每次 delete 在 macOS Keychain
            // 上仍要触发 ACL 检查。第一次成功 load 时 legacy entries 通常已经
            // 被 migrate_legacy_sources_for_update 清理过了；这里若再无脑跑，
            // 只会反复弹「Listener Type 想删除 X」十几次。文件 legacy（plaintext
            // JSON）不需要 ACL，可继续 best-effort 删除。
            remove_legacy_credentials_file_best_effort();
            store_credentials_cache(&root);
            root
        }
        Ok(None) => {
            // 没有现成 chunked manifest —— 走 migrate（如果有 legacy 则写入并返回写后的 root）。
            // migrate_legacy_sources 内部 save_credentials 已经会刷 cache，这里再补一次
            // 是为了「无 legacy 也无 manifest」走默认 root 的路径也能进 cache。
            let root = migrate_legacy_sources();
            store_credentials_cache(&root);
            root
        }
        Err(e) => {
            // **不缓存 keyring 错误路径下的 fallback**。Keychain 可能只是临时不可读
            // （用户尚未在第一次弹窗里点同意 / DataProtection 错误 / login keychain
            // 还没 unlock）；如果在这里把 legacy fallback 写进 cache，等用户授权后
            // 我们就再也不会重读 keyring，整个进程生命周期里都拿 stale 数据。下次
            // 调用让它再尝试一次 keyring。pr_agent feedback on PR #394。
            log::warn!("[vault] system credential read failed: {e}");
            load_legacy_sources_without_migration()
        }
    }
}

fn load_credentials_for_update() -> Result<CredsRoot> {
    // Windows tray and helper processes can outlive a credential edit. Never
    // publish a whole cached vault during an unrelated settings save: merge
    // the requested change into the current OS vault, or fail without writing.
    // macOS retains the cache to avoid repeated per-entry Keychain ACL prompts.
    #[cfg(not(target_os = "windows"))]
    if let Some(cached) = credentials_cache().lock().as_ref().cloned() {
        return Ok(cached);
    }
    match load_keyring_credentials() {
        Ok(Some(root)) => {
            // 同 load_credentials：不再每次 update 都尝试 delete legacy keyring
            // entries，避免反复触发 macOS Keychain ACL 弹窗。
            remove_legacy_credentials_file_best_effort();
            store_credentials_cache(&root);
            Ok(root)
        }
        Ok(None) => {
            // migrate_legacy_sources_for_update 内部如果实际 migrate 会调
            // save_credentials，cache 会被刷新；如果只返回 default root（没 legacy），
            // 我们这里再显式 cache 一次防御性补一下。
            let root = migrate_legacy_sources_for_update()?;
            store_credentials_cache(&root);
            Ok(root)
        }
        // 错误路径不缓存 —— 同 load_credentials 注释；让下次读重试 keyring。
        Err(e) => Err(e),
    }
}

fn save_credentials(root: &CredsRoot) -> Result<()> {
    let cleaned = clean_credentials(root);
    let json = serde_json::to_string(&cleaned).context("encode credentials failed")?;
    let previous_manifest = get_keyring_password(KEYRING_CREDENTIALS_ACCOUNT)
        .ok()
        .flatten()
        .and_then(|value| read_chunk_manifest(&value));
    let chunks = chunk_json_payload(&json);

    // 先写所有 chunks（稳定名），再写 manifest —— 保证 partial-write 不会让
    // manifest 指向不完整 chunks。stable name 让 macOS Keychain ACL 一次允许后
    // 长期有效，不再因 UUID 轮换反复弹窗（这是 PR #277 早期 UUID-rotation
    // 设计的回退）。
    for (index, chunk) in chunks.iter().enumerate() {
        let account = chunk_account(None, index);
        keyring_entry_for(&account)?
            .set_password(chunk)
            .with_context(|| format!("write system credential vault chunk {index}"))?;
    }

    let manifest = CredsChunkManifest {
        listener_type_credentials_storage: "chunked".to_string(),
        version: 1,
        generation: None,
        chunks: chunks.len(),
    };
    let manifest_json =
        serde_json::to_string(&manifest).context("encode credential manifest failed")?;
    keyring_entry()?
        .set_password(&manifest_json)
        .context("write system credential vault manifest")?;

    // 清理旧 chunks：
    // 1) 旧 manifest 用 UUID generation → 那一代 chunks 全删（迁移到 stable name）
    // 2) 旧 manifest 也是 stable name，但 chunks 数量比这次多 → 删多余的 idx
    if let Some(previous) = previous_manifest {
        match previous.generation.as_deref() {
            Some(prev_gen) => {
                for index in 0..previous.chunks {
                    delete_keyring_password(&chunk_account(Some(prev_gen), index));
                }
            }
            None => {
                for index in chunks.len()..previous.chunks {
                    delete_keyring_password(&chunk_account(None, index));
                }
            }
        }
    }

    remove_legacy_credentials_file_best_effort();
    // 写完成功后立刻刷新 process cache —— 同进程后续读不再回 Keychain。
    // 见 CREDENTIALS_CACHE 的 doc。
    store_credentials_cache(&cleaned);
    Ok(())
}

fn lookup_account(root: &CredsRoot, account: CredentialAccount) -> Option<String> {
    let asr = root.providers.asr.get(&root.active.asr);
    let llm = root.providers.llm.get(&root.active.llm);
    let pick = |s: &Option<String>| s.as_ref().filter(|v| !v.is_empty()).cloned();
    match account {
        CredentialAccount::VolcengineApiKey => asr.and_then(|e| pick(&e.speechApiKey)),
        CredentialAccount::VolcengineAppKey => {
            asr.and_then(|e| pick(&e.appKey).or_else(|| pick(&e.apiKey)))
        }
        CredentialAccount::VolcengineAccessKey => asr.and_then(|e| pick(&e.accessKey)),
        CredentialAccount::VolcengineResourceId => asr.and_then(|e| pick(&e.resourceId)),
        CredentialAccount::ArkApiKey => llm.and_then(|e| pick(&e.apiKey)),
        CredentialAccount::ArkModelId => llm.and_then(|e| pick(&e.model)),
        CredentialAccount::ArkEndpoint => llm.and_then(|e| pick(&e.baseURL)),
        CredentialAccount::LlmProxyMode => llm.and_then(|e| pick(&e.proxyMode)),
        CredentialAccount::LlmProxyUrl => llm.and_then(|e| pick(&e.proxyURL)),
        CredentialAccount::AsrApiKey => asr.and_then(|e| pick(&e.apiKey)),
        CredentialAccount::AsrEndpoint => asr.and_then(|e| pick(&e.baseURL)),
        CredentialAccount::AsrModel => asr.and_then(|e| pick(&e.model)),
        CredentialAccount::AsrVocabularyId => asr.and_then(|e| pick(&e.vocabularyId)),
        CredentialAccount::AsrProxyMode => asr.and_then(|e| pick(&e.proxyMode)),
        CredentialAccount::AsrProxyUrl => asr.and_then(|e| pick(&e.proxyURL)),
    }
}

fn write_account(root: &mut CredsRoot, account: CredentialAccount, value: Option<String>) {
    let asr_id = root.active.asr.clone();
    let llm_id = root.active.llm.clone();
    let normalized = value.and_then(|v| if v.is_empty() { None } else { Some(v) });
    match account {
        CredentialAccount::VolcengineApiKey => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.speechApiKey = normalized;
        }
        CredentialAccount::VolcengineAppKey => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.appKey = normalized;
        }
        CredentialAccount::VolcengineAccessKey => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.accessKey = normalized;
        }
        CredentialAccount::VolcengineResourceId => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.resourceId = normalized;
        }
        CredentialAccount::ArkApiKey => {
            let entry = root.providers.llm.entry(llm_id).or_default();
            entry.apiKey = normalized;
        }
        CredentialAccount::ArkModelId => {
            let entry = root.providers.llm.entry(llm_id).or_default();
            entry.model = normalized;
        }
        CredentialAccount::ArkEndpoint => {
            let entry = root.providers.llm.entry(llm_id).or_default();
            entry.baseURL = normalized;
        }
        CredentialAccount::LlmProxyMode => {
            let entry = root.providers.llm.entry(llm_id).or_default();
            entry.proxyMode = normalized;
        }
        CredentialAccount::LlmProxyUrl => {
            let entry = root.providers.llm.entry(llm_id).or_default();
            entry.proxyURL = normalized;
        }
        CredentialAccount::AsrApiKey => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.apiKey = normalized;
        }
        CredentialAccount::AsrEndpoint => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.baseURL = normalized;
        }
        CredentialAccount::AsrModel => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.model = normalized;
        }
        CredentialAccount::AsrVocabularyId => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.vocabularyId = normalized;
        }
        CredentialAccount::AsrProxyMode => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.proxyMode = normalized;
        }
        CredentialAccount::AsrProxyUrl => {
            let entry = root.providers.asr.entry(asr_id).or_default();
            entry.proxyURL = normalized;
        }
    }
}

// ───────────────────────── HistoryStore ─────────────────────────

pub struct HistoryStore {
    path: PathBuf,
    lock: Mutex<()>,
    change_notifier: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl HistoryStore {
    pub fn new() -> Result<Self> {
        let dir = data_dir()?;
        ensure_dir(&dir)?;
        Ok(Self {
            path: dir.join(HISTORY_FILE),
            lock: Mutex::new(()),
            change_notifier: Mutex::new(None),
        })
    }

    /// 与 `new()` 相同，但 IO 失败时优雅降级为空历史而不是 panic。
    ///
    /// 返回一个指向空路径的占位实例：读取走 `read_or_default`，对不存在的路径
    /// 返回空 `Vec`；写入会失败，但所有调用方都已吞掉写入错误。用于让 Coordinator
    /// 在 `data_dir` 不可写 / 磁盘满 / 被 EDR 拦截等情况下仍能启动，而不是崩溃。
    pub fn new_or_empty() -> Self {
        match Self::new() {
            Ok(store) => store,
            Err(e) => {
                log::warn!(
                    "[history] init failed, running with empty in-memory history: {}",
                    e
                );
                Self {
                    path: PathBuf::new(),
                    lock: Mutex::new(()),
                    change_notifier: Mutex::new(None),
                }
            }
        }
    }

    pub fn list(&self) -> Result<Vec<DictationSession>> {
        let _guard = self.lock.lock();
        self.read_locked()
    }

    pub fn set_change_notifier(&self, notify: impl Fn() + Send + Sync + 'static) {
        *self.change_notifier.lock() = Some(Box::new(notify));
    }

    pub fn append(&self, session: DictationSession) -> Result<()> {
        self.append_with_retention(session, 0, None)
    }

    /// `retention_days == 0` 跟旧 append 行为一致（不按时间清理）。
    /// `> 0` 时在写入新条目后顺手把超过 N 天的会话裁掉，写入时就完成清理，
    /// 不需要后台轮询。最后再受条数上限约束：
    /// - `max_entries == None` → HISTORY_CAP (200)
    /// - `max_entries == Some(n)` → clamp 到 5..=HISTORY_CAP，避免用户填 0 / 极大值。
    pub fn append_with_retention(
        &self,
        session: DictationSession,
        retention_days: u32,
        max_entries: Option<u32>,
    ) -> Result<()> {
        let _guard = self.lock.lock();
        let mut sessions = self.read_locked()?;
        // Prepend so the newest session is at index 0, matching the Swift impl.
        sessions.insert(0, session);
        if retention_days > 0 {
            let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(retention_days));
            sessions.retain(|s| {
                chrono::DateTime::parse_from_rfc3339(&s.created_at)
                    .map(|t| t.with_timezone(&chrono::Utc) >= cutoff)
                    // 解析失败时保守保留——避免错误的时间戳让用户丢历史。
                    .unwrap_or(true)
            });
        }
        let cap = max_entries
            .map(|n| (n as usize).clamp(5, HISTORY_CAP))
            .unwrap_or(HISTORY_CAP);
        if sessions.len() > cap {
            sessions.truncate(cap);
        }
        self.write_locked(&sessions)
    }

    /// 返回最近 N 分钟内的会话（newest-first）。`minutes == 0` → 空 Vec，
    /// 调用方据此跳过对话感知 polish 路径。
    pub fn recent_within_minutes(&self, minutes: u32) -> Result<Vec<DictationSession>> {
        if minutes == 0 {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock();
        let sessions = self.read_locked()?;
        let cutoff = chrono::Utc::now() - chrono::Duration::minutes(i64::from(minutes));
        // sessions 是 newest-first，超出窗口的会话之后的都更老，take_while 即可。
        let filtered: Vec<DictationSession> = sessions
            .into_iter()
            .take_while(|s| {
                chrono::DateTime::parse_from_rfc3339(&s.created_at)
                    .map(|t| t.with_timezone(&chrono::Utc) >= cutoff)
                    .unwrap_or(false)
            })
            .collect();
        Ok(filtered)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        {
            let _guard = self.lock.lock();
            let mut sessions = self.read_locked()?;
            let original_len = sessions.len();
            sessions.retain(|s| s.id != id);
            if sessions.len() == original_len {
                return Ok(()); // 条目不存在，不动 wav
            }
            self.write_locked(&sessions)?;
        }
        // 同步删该会话的 debug 录音归档：用户删一条历史，录音文件也该一起清掉
        // （隐私预期 + 避免孤儿 wav 占据 recordings cap 挤掉有效录音）。best-effort。
        Self::remove_session_recording(id);
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        {
            let _guard = self.lock.lock();
            self.write_locked(&Vec::<DictationSession>::new())?;
        }
        // 清空历史时同步清掉所有 debug 录音归档：clear 语义是"全部清空"，留着 wav
        // 违背预期，且孤儿 wav 不会被 history append 触发的 prune 回收。best-effort。
        Self::remove_all_recordings();
        Ok(())
    }

    /// best-effort 删除单个 session 的 wav 归档。文件不存在或删除失败都不影响调用方。
    fn remove_session_recording(id: &str) {
        let path = match recording_path_for_session(id) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("[history] recording path for {id} unavailable: {e}");
                return;
            }
        };
        if path.exists() {
            if let Err(err) = fs::remove_file(&path) {
                log::warn!("[history] delete wav failed for {path:?}: {err}");
            }
        }
        if let Ok(trace) = asr_trace_path_for_session(id) {
            let _ = fs::remove_file(trace);
        }
    }

    /// best-effort 删除 recordings 目录下所有 wav。clear 时调用，避免孤儿归档残留。
    fn remove_all_recordings() {
        let dir = match recordings_root() {
            Ok(d) => d,
            Err(_) => return,
        };
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("wav") {
                if let Err(err) = fs::remove_file(&path) {
                    log::warn!("[history] clear wav failed for {path:?}: {err}");
                }
                let _ = fs::remove_file(path.with_extension("asr-trace.json"));
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".asr-trace.json"))
            {
                // Clear diagnostic records even when their WAV is already gone.
                let _ = fs::remove_file(path);
            }
        }
    }

    fn read_locked(&self) -> Result<Vec<DictationSession>> {
        let mut sessions = read_or_default::<Vec<DictationSession>>(&self.path)?;
        // Existing records can contain provider wall time. Derive media time
        // from their own saved PCM evidence without rewriting on a read.
        for session in &mut sessions {
            session.duration_ms = crate::history_metadata::capture_duration_ms(
                session.duration_ms, session.embedded_audio_stats.as_ref());
        }
        Ok(sessions)
    }

    fn write_locked(&self, sessions: &[DictationSession]) -> Result<()> {
        let json = serde_json::to_vec_pretty(sessions).context("encode history failed")?;
        atomic_write(&self.path, &json)?;
        // Invalidate views only after a durable write. No transcript travels in
        // the notification; readers fetch the committed store through list().
        if let Some(notify) = self.change_notifier.lock().as_ref() {
            notify();
        }
        Ok(())
    }
}

// ───────────────────────── PreferencesStore ─────────────────────────

pub struct PreferencesStore {
    path: PathBuf,
    state: Mutex<UserPreferences>,
}

impl PreferencesStore {
    pub fn new() -> Result<Self> {
        let dir = data_dir()?;
        ensure_dir(&dir)?;
        let path = dir.join(PREFERENCES_FILE);
        let prefs = if path.exists() {
            read_preferences(&path).unwrap_or_else(|e| {
                log::warn!(
                    "[prefs] load {} failed, using defaults: {}",
                    path.display(),
                    e
                );
                UserPreferences::default()
            })
        } else {
            UserPreferences::default()
        };
        Ok(Self {
            path,
            state: Mutex::new(prefs),
        })
    }

    pub fn get(&self) -> UserPreferences {
        self.state.lock().clone()
    }

    #[cfg(test)]
    pub fn replace_for_tests(&self, prefs: UserPreferences) {
        *self.state.lock() = prefs;
    }

    pub fn set(&self, mut prefs: UserPreferences) -> Result<()> {
        let mut guard = self.state.lock();
        if !prefs.dictation_input_source_user_overridden {
            // UI/tray saves may carry an older automatic route. Only the
            // readiness router may change that route; other fields still save.
            prefs.dictation_input_source = guard.dictation_input_source;
        }
        let json = serde_json::to_vec_pretty(&prefs).context("encode prefs failed")?;
        atomic_write(&self.path, &json)?;
        *guard = prefs;
        Ok(())
    }

    pub(crate) fn set_automatic_input_source(
        &self, source: crate::types::DictationInputSource,
    ) -> Result<Option<UserPreferences>> {
        let mut guard = self.state.lock();
        if guard.dictation_input_source_user_overridden || guard.dictation_input_source == source {
            return Ok(None);
        }
        let mut prefs = guard.clone();
        prefs.dictation_input_source = source;
        atomic_write(&self.path, &serde_json::to_vec_pretty(&prefs)?)?;
        *guard = prefs.clone();
        Ok(Some(prefs))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StylePackArchiveManifest {
    schema_version: u32,
    id: String,
    name: String,
    description: String,
    author: Option<String>,
    version: String,
    base_mode: PolishMode,
    tags: Vec<String>,
    prompt_file: String,
    examples_file: String,
    icon_file: Option<String>,
    recommended_model: Option<String>,
    compatible_app_version: Option<String>,
    /// Marketplace 上游关系。旧 ZIP 没有此字段时自动为 None；
    /// 兼容早期口误/拼写包里可能出现的 `orion*` 字段名。
    #[serde(
        default,
        alias = "orionPackId",
        alias = "orion_pack_id",
        alias = "origin_pack_id"
    )]
    origin_pack_id: Option<String>,
    #[serde(
        default,
        alias = "orionAuthorLogin",
        alias = "orion_author_login",
        alias = "origin_author_login"
    )]
    origin_author_login: Option<String>,
}

pub struct StylePackStore {
    path: PathBuf,
    asset_root: PathBuf,
    state: Mutex<Vec<StylePack>>,
}

impl StylePackStore {
    pub fn new(prefs: &PreferencesStore) -> Result<Self> {
        let dir = data_dir()?;
        ensure_dir(&dir)?;
        let path = dir.join(STYLE_PACKS_FILE);
        let asset_root = dir.join(STYLE_PACK_ASSETS_DIR);
        ensure_dir(&asset_root)?;

        let mut packs = if path.exists() {
            read_or_default::<Vec<StylePack>>(&path).unwrap_or_else(|error| {
                log::warn!(
                    "[style-packs] load {} failed, using builtin defaults: {}",
                    path.display(),
                    error
                );
                Vec::new()
            })
        } else {
            Vec::new()
        };

        let mut prefs_snapshot = prefs.get();
        let mut changed = migrate_style_packs_from_preferences(&mut packs, &prefs_snapshot);
        if ensure_at_least_one_style_pack_enabled(&mut packs) {
            changed = true;
        }
        let active_pref_for_log = prefs_snapshot.active_style_pack_id.clone();
        let enabled_modes_for_log = prefs_snapshot.enabled_modes.clone();
        if sync_style_pack_preferences(&mut prefs_snapshot, &packs) {
            prefs.set(prefs_snapshot)?;
        }
        if changed {
            write_style_packs_file(&path, &packs)?;
        }
        log::info!(
            "[style-pack] store ready: file={} packs={} changed={} active_pref={} enabled_modes={:?}",
            path.display(),
            packs.len(),
            changed,
            active_pref_for_log,
            enabled_modes_for_log
        );

        Ok(Self {
            path,
            asset_root,
            state: Mutex::new(packs),
        })
    }

    pub fn list(&self) -> Result<Vec<StylePack>> {
        Ok(self.state.lock().clone())
    }

    pub fn list_with_active(&self, active_style_pack_id: &str) -> Result<Vec<StylePack>> {
        let mut packs = self.list()?;
        for pack in &mut packs {
            pack.active = pack.id == active_style_pack_id;
        }
        Ok(packs)
    }

    pub fn get(&self, id: &str) -> Result<StylePack> {
        self.state
            .lock()
            .iter()
            .find(|pack| pack.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("style pack {} not found", id))
    }

    pub fn get_or_default_active(&self, active_style_pack_id: &str) -> Result<StylePack> {
        let packs = self.state.lock().clone();
        if let Some(pack) = packs
            .iter()
            .find(|pack| pack.id == active_style_pack_id && pack.enabled)
            .cloned()
        {
            return Ok(pack);
        }
        if let Some(pack) = packs
            .iter()
            .find(|pack| pack.id == default_active_style_pack_id() && pack.enabled)
            .cloned()
        {
            return Ok(pack);
        }
        packs
            .into_iter()
            .find(|pack| pack.enabled)
            .ok_or_else(|| anyhow!("no enabled style pack available"))
    }

    /// 从模板新建一个 imported 风格包（"+"按钮路径）。
    /// 跟 ZIP 导入不同：没有 manifest.json、没有 assets，纯空白模板。
    /// 调用方负责 set `prefs.active_style_pack_id` 等高层 wiring（这里只管落盘）。
    pub fn create_from_template(&self, template: StylePack) -> Result<StylePack> {
        self.create_from_template_with_enabled(template, true)
    }

    /// A saved text-trial preset is available for explicit trials, but must not
    /// join the hardware/dictation style cycle until separately enabled.
    pub fn create_for_text_trial(&self, template: StylePack) -> Result<StylePack> {
        self.create_from_template_with_enabled(template, false)
    }

    /// Keep visible state aligned with durable metadata. A failed write must
    /// leave creation, edits, enable/reset/delete and import logically untouched.
    fn commit_style_pack_state(&self, state: &mut Vec<StylePack>, next: Vec<StylePack>) -> Result<()> {
        write_style_packs_file(&self.path, &next)?;
        *state = next;
        Ok(())
    }

    fn create_from_template_with_enabled(&self, template: StylePack, enabled: bool) -> Result<StylePack> {
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let base_id = if template.id.trim().is_empty() {
            format!("imported-{}", Uuid::new_v4().simple())
        } else {
            template.id.clone()
        };
        let assigned_id = unique_imported_style_pack_id(&packs, &base_id);
        let now = Utc::now().to_rfc3339();
        let mut pack = template;
        pack.id = assigned_id;
        pack.kind = StylePackKind::Imported;
        pack.created_at = Some(now.clone());
        pack.updated_at = Some(now);
        pack.active = false;
        pack.enabled = enabled;
        packs.push(pack.clone());
        self.commit_style_pack_state(&mut state, packs)?;
        log::info!(
            "[style-pack] created from template id={} base_mode={:?} prompt_chars={} examples={}",
            pack.id,
            pack.base_mode,
            pack.prompt.chars().count(),
            pack.examples.len()
        );
        Ok(pack)
    }

    pub fn upsert(&self, incoming: StylePack) -> Result<StylePack> {
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let index = packs
            .iter()
            .position(|pack| pack.id == incoming.id)
            .ok_or_else(|| anyhow!("style pack {} not found", incoming.id))?;
        let existing = packs[index].clone();
        let updated = merge_style_pack_update(existing, incoming)?;
        packs[index] = updated.clone();
        self.commit_style_pack_state(&mut state, packs)?;
        log::info!(
            "[style-pack] saved id={} kind={:?} base_mode={:?} prompt_chars={} examples={} tags={} version={}",
            updated.id,
            updated.kind,
            updated.base_mode,
            updated.prompt.chars().count(),
            updated.examples.len(),
            updated.tags.len(),
            updated.version
        );
        Ok(updated)
    }

    /// 设置衍生关系；marketplace_install 安装本地包后绑定 upstream id + author。
    /// 单独走这里是为了不让前端通用 save 路径误清这两字段。
    pub fn set_origin(
        &self,
        id: &str,
        origin_pack_id: Option<String>,
        origin_author_login: Option<String>,
    ) -> Result<StylePack> {
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let index = packs
            .iter()
            .position(|pack| pack.id == id)
            .ok_or_else(|| anyhow!("style pack {} not found", id))?;
        packs[index].origin_pack_id = normalize_optional_text(origin_pack_id);
        packs[index].origin_author_login = normalize_optional_text(origin_author_login);
        packs[index].updated_at = Some(Utc::now().to_rfc3339());
        let updated = packs[index].clone();
        self.commit_style_pack_state(&mut state, packs)?;
        Ok(updated)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<StylePack> {
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let index = packs
            .iter()
            .position(|pack| pack.id == id)
            .ok_or_else(|| anyhow!("style pack {} not found", id))?;
        packs[index].enabled = enabled;
        packs[index].updated_at = Some(Utc::now().to_rfc3339());
        if ensure_at_least_one_style_pack_enabled(&mut packs) {
            packs[index].updated_at = Some(Utc::now().to_rfc3339());
        }
        let updated = packs[index].clone();
        self.commit_style_pack_state(&mut state, packs)?;
        log::info!(
            "[style-pack] set_enabled id={} enabled={} base_mode={:?}",
            updated.id,
            updated.enabled,
            updated.base_mode
        );
        Ok(updated)
    }

    pub fn reset_builtin(&self, id: &str) -> Result<StylePack> {
        let mode = builtin_mode_from_style_pack_id(id)
            .ok_or_else(|| anyhow!("style pack {} is not a builtin pack", id))?;
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let index = packs
            .iter()
            .position(|pack| pack.id == id)
            .ok_or_else(|| anyhow!("style pack {} not found", id))?;
        let existing = packs[index].clone();
        let mut reset = builtin_style_pack_for_mode(mode);
        reset.enabled = existing.enabled;
        reset.created_at = existing
            .created_at
            .or_else(|| Some(Utc::now().to_rfc3339()));
        reset.updated_at = Some(Utc::now().to_rfc3339());
        packs[index] = reset.clone();
        self.commit_style_pack_state(&mut state, packs)?;
        log::info!(
            "[style-pack] reset_builtin id={} base_mode={:?} prompt_chars={} examples={}",
            reset.id,
            reset.base_mode,
            reset.prompt.chars().count(),
            reset.examples.len()
        );
        Ok(reset)
    }

    pub fn remove_imported(&self, id: &str) -> Result<()> {
        let mut state = self.state.lock();
        let mut packs = state.clone();
        let index = packs
            .iter()
            .position(|pack| pack.id == id)
            .ok_or_else(|| anyhow!("style pack {} not found", id))?;
        if packs[index].kind == StylePackKind::Builtin {
            return Err(anyhow!("builtin style pack cannot be deleted"));
        }
        let removed = packs[index].clone();
        packs.remove(index);
        if ensure_at_least_one_style_pack_enabled(&mut packs) {
            // write updated fallback state as well
        }
        self.commit_style_pack_state(&mut state, packs)?;
        remove_style_pack_assets(&self.asset_root, &removed);
        log::info!(
            "[style-pack] removed imported id={} base_mode={:?}",
            removed.id,
            removed.base_mode
        );
        Ok(())
    }

    pub fn import_from_zip(&self, zip_path: &Path) -> Result<StylePack> {
        let file = fs::File::open(zip_path)
            .with_context(|| format!("open style pack zip failed: {}", zip_path.display()))?;
        let mut archive = zip::ZipArchive::new(file).context("open style pack zip archive")?;
        let manifest: StylePackArchiveManifest =
            read_zip_json_entry(&mut archive, "manifest.json")?;
        let prompt = read_zip_string_entry(&mut archive, &manifest.prompt_file)?;
        let examples =
            read_zip_json_entry::<Vec<StylePackExample>>(&mut archive, &manifest.examples_file)?;

        let mut state = self.state.lock();
        let mut packs = state.clone();
        let now = Utc::now().to_rfc3339();
        let pack_id = unique_imported_style_pack_id(&packs, &manifest.id);
        let icon_path = if let Some(icon_file) = manifest.icon_file.as_deref() {
            extract_style_pack_icon(&mut archive, &self.asset_root, &pack_id, icon_file)?
        } else {
            None
        };
        let pack = StylePack {
            id: pack_id,
            name: manifest.name.trim().to_string(),
            description: manifest.description.trim().to_string(),
            author: manifest
                .author
                .and_then(|value| normalize_optional_text(Some(value))),
            version: normalize_version(&manifest.version),
            kind: StylePackKind::Imported,
            base_mode: manifest.base_mode,
            prompt,
            examples,
            tags: normalize_tags(&manifest.tags),
            icon_path,
            created_at: Some(now.clone()),
            updated_at: Some(now),
            enabled: true,
            active: false,
            recommended_model: manifest
                .recommended_model
                .and_then(|value| normalize_optional_text(Some(value))),
            compatible_app_version: manifest
                .compatible_app_version
                .and_then(|value| normalize_optional_text(Some(value))),
            origin_pack_id: normalize_optional_text(manifest.origin_pack_id),
            origin_author_login: normalize_optional_text(manifest.origin_author_login),
        };
        packs.insert(0, pack.clone());
        self.commit_style_pack_state(&mut state, packs)?;
        log::info!(
            "[style-pack] imported source={} installed_id={} manifest_id={} base_mode={:?} prompt_chars={} examples={} tags={} icon={}",
            zip_path.display(),
            pack.id,
            manifest.id,
            pack.base_mode,
            pack.prompt.chars().count(),
            pack.examples.len(),
            pack.tags.len(),
            pack.icon_path.is_some()
        );
        Ok(pack)
    }

    pub fn export_to_zip(&self, id: &str, target_path: &Path) -> Result<()> {
        let pack = self.get(id)?;
        if let Some(parent) = target_path.parent() {
            ensure_dir(parent)?;
        }
        let file = fs::File::create(target_path)
            .with_context(|| format!("create style pack zip failed: {}", target_path.display()))?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        let icon_file = pack
            .icon_path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .and_then(|file_name| file_name.to_str())
            .map(|name| format!("assets/{name}"));

        let manifest = StylePackArchiveManifest {
            schema_version: 1,
            id: pack.id.clone(),
            name: pack.name.clone(),
            description: pack.description.clone(),
            author: pack.author.clone(),
            version: pack.version.clone(),
            base_mode: pack.base_mode,
            tags: pack.tags.clone(),
            prompt_file: "prompt.md".into(),
            examples_file: "examples.json".into(),
            icon_file: icon_file.clone(),
            recommended_model: pack.recommended_model.clone(),
            compatible_app_version: pack.compatible_app_version.clone(),
            origin_pack_id: pack.origin_pack_id.clone(),
            origin_author_login: pack.origin_author_login.clone(),
        };

        zip.start_file("manifest.json", options)
            .context("write style pack manifest entry")?;
        zip.write_all(
            serde_json::to_string_pretty(&manifest)
                .context("encode style pack manifest")?
                .as_bytes(),
        )
        .context("write style pack manifest body")?;

        zip.start_file("prompt.md", options)
            .context("write style pack prompt entry")?;
        zip.write_all(pack.prompt.as_bytes())
            .context("write style pack prompt body")?;

        zip.start_file("examples.json", options)
            .context("write style pack examples entry")?;
        zip.write_all(
            serde_json::to_string_pretty(&pack.examples)
                .context("encode style pack examples")?
                .as_bytes(),
        )
        .context("write style pack examples body")?;

        if let (Some(source_icon_path), Some(zip_icon_path)) = (&pack.icon_path, &icon_file) {
            let icon_source = Path::new(source_icon_path);
            if icon_source.exists() {
                zip.start_file(zip_icon_path, options)
                    .context("write style pack icon entry")?;
                let bytes = fs::read(icon_source).with_context(|| {
                    format!("read style pack icon failed: {}", icon_source.display())
                })?;
                zip.write_all(&bytes)
                    .context("write style pack icon body")?;
            }
        }

        zip.finish().context("finalize style pack zip")?;
        log::info!(
            "[style-pack] exported id={} target={} base_mode={:?} prompt_chars={} examples={} icon={}",
            pack.id,
            target_path.display(),
            pack.base_mode,
            pack.prompt.chars().count(),
            pack.examples.len(),
            pack.icon_path.is_some()
        );
        Ok(())
    }
}

fn write_style_packs_file(path: &Path, packs: &[StylePack]) -> Result<()> {
    let json = serde_json::to_vec_pretty(packs).context("encode style packs failed")?;
    atomic_write(path, &json)
}

fn migrate_style_packs_from_preferences(
    packs: &mut Vec<StylePack>,
    prefs: &UserPreferences,
) -> bool {
    let mut changed = false;
    let legacy_prompts = prefs.style_system_prompts.clone();
    for builtin in builtin_style_packs() {
        if let Some(index) = packs.iter().position(|pack| pack.id == builtin.id) {
            let pack = &mut packs[index];
            if pack.kind != StylePackKind::Builtin {
                pack.kind = StylePackKind::Builtin;
                changed = true;
            }
            if pack.name.trim().is_empty() {
                pack.name = builtin.name.clone();
                changed = true;
            }
            if pack.description.trim().is_empty() {
                pack.description = builtin.description.clone();
                changed = true;
            }
            if pack.prompt.trim().is_empty() {
                pack.prompt = builtin.prompt.clone();
                changed = true;
            }
            if pack.examples.is_empty() {
                pack.examples = builtin.examples.clone();
                changed = true;
            }
            if pack.tags.is_empty() {
                pack.tags = builtin.tags.clone();
                changed = true;
            }
            if pack.version.trim().is_empty() {
                pack.version = builtin.version.clone();
                changed = true;
            }
            if pack.author.is_none() {
                pack.author = builtin.author.clone();
                changed = true;
            }
            if pack.compatible_app_version.is_none() {
                pack.compatible_app_version = builtin.compatible_app_version.clone();
                changed = true;
            }
            if pack.created_at.is_none() {
                pack.created_at = Some(Utc::now().to_rfc3339());
                changed = true;
            }
            if pack.base_mode != builtin.base_mode {
                pack.base_mode = builtin.base_mode;
                changed = true;
            }
        } else {
            let mut pack = builtin.clone();
            pack.prompt = legacy_prompts.for_mode(pack.base_mode).to_string();
            pack.enabled = prefs.enabled_modes.contains(&pack.base_mode);
            pack.created_at = Some(Utc::now().to_rfc3339());
            pack.updated_at = Some(Utc::now().to_rfc3339());
            packs.push(pack);
            changed = true;
        }
    }
    packs.sort_by(|left, right| {
        style_pack_sort_key(left)
            .cmp(&style_pack_sort_key(right))
            .then_with(|| left.name.cmp(&right.name))
    });
    changed
}

fn style_pack_sort_key(pack: &StylePack) -> (u8, u8) {
    let kind_rank = match pack.kind {
        StylePackKind::Builtin => 0,
        StylePackKind::Imported => 1,
    };
    let mode_rank = match pack.base_mode {
        PolishMode::Raw => 0,
        PolishMode::Light => 1,
        PolishMode::Structured => 2,
        PolishMode::Formal => 3,
    };
    (kind_rank, mode_rank)
}

fn ensure_at_least_one_style_pack_enabled(packs: &mut [StylePack]) -> bool {
    if packs.iter().any(|pack| pack.enabled) {
        return false;
    }
    if let Some(pack) = packs
        .iter_mut()
        .find(|pack| pack.id == default_active_style_pack_id())
    {
        pack.enabled = true;
        pack.updated_at = Some(Utc::now().to_rfc3339());
        return true;
    }
    if let Some(first) = packs.first_mut() {
        first.enabled = true;
        first.updated_at = Some(Utc::now().to_rfc3339());
        return true;
    }
    false
}

pub fn sync_style_pack_preferences(prefs: &mut UserPreferences, packs: &[StylePack]) -> bool {
    let previous_active_style_pack_id = prefs.active_style_pack_id.clone();
    let previous_default_mode = prefs.default_mode;
    let previous_enabled_modes = prefs.enabled_modes.clone();
    let enabled: Vec<&StylePack> = packs.iter().filter(|pack| pack.enabled).collect();
    let active = packs
        .iter()
        .find(|pack| pack.id == prefs.active_style_pack_id && pack.enabled)
        .or_else(|| {
            packs
                .iter()
                .find(|pack| pack.id == builtin_style_pack_id(prefs.default_mode) && pack.enabled)
        })
        .or_else(|| enabled.first().copied());

    let Some(active_pack) = active else {
        return false;
    };

    let mut changed = false;
    if prefs.active_style_pack_id != active_pack.id {
        prefs.active_style_pack_id = active_pack.id.clone();
        changed = true;
    }
    if prefs.default_mode != active_pack.base_mode {
        prefs.default_mode = active_pack.base_mode;
        changed = true;
    }

    let next_enabled_modes = enabled_modes_from_style_packs(packs);
    if prefs.enabled_modes != next_enabled_modes {
        prefs.enabled_modes = next_enabled_modes;
        changed = true;
    }

    if sync_builtin_style_prompt_preferences(prefs, packs) {
        changed = true;
    }

    if changed {
        log::info!(
            "[style-pack] sync_prefs active:{}->{} default_mode:{:?}->{:?} enabled_modes:{:?}->{:?}",
            previous_active_style_pack_id,
            prefs.active_style_pack_id,
            previous_default_mode,
            prefs.default_mode,
            previous_enabled_modes,
            prefs.enabled_modes
        );
    }

    changed
}

fn sync_builtin_style_prompt_preferences(prefs: &mut UserPreferences, packs: &[StylePack]) -> bool {
    let mut changed = false;
    let mut saw_builtin = false;
    for mode in [
        PolishMode::Raw,
        PolishMode::Light,
        PolishMode::Structured,
        PolishMode::Formal,
    ] {
        let Some(pack) = packs
            .iter()
            .find(|pack| pack.kind == StylePackKind::Builtin && pack.base_mode == mode)
        else {
            continue;
        };
        saw_builtin = true;
        let next_prompt = pack.prompt.clone();
        let current_prompt = prefs.style_system_prompts.for_mode(mode);
        if current_prompt == next_prompt {
            continue;
        }
        match mode {
            PolishMode::Raw => prefs.style_system_prompts.raw = next_prompt,
            PolishMode::Light => prefs.style_system_prompts.light = next_prompt,
            PolishMode::Structured => prefs.style_system_prompts.structured = next_prompt,
            PolishMode::Formal => prefs.style_system_prompts.formal = next_prompt,
        }
        changed = true;
    }

    if saw_builtin && prefs.custom_style_prompts != CustomStylePrompts::default() {
        prefs.custom_style_prompts = CustomStylePrompts::default();
        changed = true;
    }

    changed
}

pub fn enabled_modes_from_style_packs(packs: &[StylePack]) -> Vec<PolishMode> {
    let mut modes = Vec::new();
    for mode in [
        PolishMode::Raw,
        PolishMode::Light,
        PolishMode::Structured,
        PolishMode::Formal,
    ] {
        if packs
            .iter()
            .any(|pack| pack.enabled && pack.base_mode == mode)
        {
            modes.push(mode);
        }
    }
    modes
}

fn builtin_mode_from_style_pack_id(id: &str) -> Option<PolishMode> {
    for mode in [
        PolishMode::Raw,
        PolishMode::Light,
        PolishMode::Structured,
        PolishMode::Formal,
    ] {
        if builtin_style_pack_id(mode) == id {
            return Some(mode);
        }
    }
    None
}

fn merge_style_pack_update(existing: StylePack, incoming: StylePack) -> Result<StylePack> {
    if existing.id != incoming.id {
        return Err(anyhow!("style pack id cannot be changed"));
    }
    let mut updated = existing;
    updated.name = normalize_required_text(&incoming.name, "style pack name")?;
    updated.description = incoming.description.trim().to_string();
    updated.author = normalize_optional_text(incoming.author);
    updated.version = normalize_version(&incoming.version);
    updated.prompt = incoming.prompt;
    updated.examples = normalize_examples(incoming.examples);
    updated.tags = normalize_tags(&incoming.tags);
    updated.recommended_model = normalize_optional_text(incoming.recommended_model);
    updated.compatible_app_version = normalize_optional_text(incoming.compatible_app_version);
    // origin 字段是 marketplace_install 之后的「衍生关系绑定」，**不能**走通用 save 路径覆盖
    // ——否则前端 save 时丢失 originPackId 就会清掉关联。要写 origin 走专用的 set_origin。
    updated.updated_at = Some(Utc::now().to_rfc3339());
    Ok(updated)
}

fn normalize_examples(examples: Vec<StylePackExample>) -> Vec<StylePackExample> {
    examples
        .into_iter()
        .filter_map(|example| {
            let input = example.input.trim().to_string();
            let output = example.output.trim().to_string();
            if input.is_empty() && output.is_empty() {
                return None;
            }
            Some(StylePackExample {
                title: normalize_optional_text(example.title),
                input,
                output,
            })
        })
        .collect()
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() || normalized.iter().any(|existing| existing == trimmed) {
            continue;
        }
        normalized.push(trimmed.to_string());
    }
    normalized
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn normalize_required_text(value: &str, field: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("{field} is empty"));
    }
    Ok(trimmed.to_string())
}

fn normalize_version(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "1.0.0".into()
    } else {
        trimmed.to_string()
    }
}

fn unique_imported_style_pack_id(existing: &[StylePack], requested_id: &str) -> String {
    let base = sanitize_style_pack_id(requested_id);
    if !existing.iter().any(|pack| pack.id == base) {
        return base;
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("{base}-{index}");
        if !existing.iter().any(|pack| pack.id == candidate) {
            return candidate;
        }
        index = index.saturating_add(1);
    }
}

fn sanitize_style_pack_id(requested_id: &str) -> String {
    let mut output = String::new();
    for ch in requested_id.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            output.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | '.') {
            output.push(ch);
        } else if matches!(ch, ' ' | '/' | '\\') {
            output.push('-');
        }
    }
    let compact = output.trim_matches('-').trim_matches('.').trim_matches('_');
    if compact.is_empty() {
        format!("imported-{}", Uuid::new_v4().simple())
    } else if compact.starts_with("builtin.") {
        format!("imported.{compact}")
    } else {
        compact.to_string()
    }
}

fn read_zip_json_entry<T: for<'de> Deserialize<'de>>(
    archive: &mut zip::ZipArchive<fs::File>,
    entry_name: &str,
) -> Result<T> {
    let text = read_zip_string_entry(archive, entry_name)?;
    serde_json::from_str(&text)
        .with_context(|| format!("decode style pack zip entry failed: {entry_name}"))
}

fn read_zip_string_entry(
    archive: &mut zip::ZipArchive<fs::File>,
    entry_name: &str,
) -> Result<String> {
    let mut file = archive
        .by_name(entry_name)
        .with_context(|| format!("missing style pack zip entry: {entry_name}"))?;
    let mut buffer = String::new();
    file.read_to_string(&mut buffer)
        .with_context(|| format!("read style pack zip entry failed: {entry_name}"))?;
    Ok(buffer)
}

fn extract_style_pack_icon(
    archive: &mut zip::ZipArchive<fs::File>,
    asset_root: &Path,
    pack_id: &str,
    entry_name: &str,
) -> Result<Option<String>> {
    let mut file = archive
        .by_name(entry_name)
        .with_context(|| format!("missing style pack icon entry: {entry_name}"))?;
    let file_name = Path::new(entry_name)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid style pack icon file name"))?;
    let target_dir = asset_root.join(pack_id);
    ensure_dir(&target_dir)?;
    let target_path = target_dir.join(file_name);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read style pack icon failed: {entry_name}"))?;
    fs::write(&target_path, &bytes)
        .with_context(|| format!("write style pack icon failed: {}", target_path.display()))?;
    Ok(Some(target_path.to_string_lossy().to_string()))
}

fn remove_style_pack_assets(asset_root: &Path, pack: &StylePack) {
    if let Some(icon_path) = pack.icon_path.as_deref() {
        let path = Path::new(icon_path);
        let _ = fs::remove_file(path);
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir(parent);
        }
    } else {
        let dir = asset_root.join(&pack.id);
        let _ = fs::remove_dir_all(dir);
    }
}

// ───────────────────────── DictionaryStore ─────────────────────────

pub struct DictionaryStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DictionaryStore {
    pub fn new() -> Result<Self> {
        let dir = data_dir()?;
        ensure_dir(&dir)?;
        Ok(Self {
            path: dir.join(VOCAB_FILE),
            lock: Mutex::new(()),
        })
    }

    pub fn list(&self) -> Result<Vec<DictionaryEntry>> {
        let _guard = self.lock.lock();
        self.read_locked()
    }

    pub fn add(&self, phrase: String, note: Option<String>) -> Result<DictionaryEntry> {
        let _guard = self.lock.lock();
        let mut entries = self.read_locked()?;
        let phrase = phrase.trim().to_string();
        if phrase.is_empty() {
            return Err(anyhow!("dictionary phrase must not be empty"));
        }
        // Match the existing hit/preset semantics under the same write lock.
        // Retrying an add must not duplicate a word or reset its user-owned
        // note, enabled state, hit count, spelling or creation time.
        let key = phrase.to_lowercase();
        if let Some(existing) = entries.iter().find(|entry| entry.phrase.trim().to_lowercase() == key) {
            return Ok(existing.clone());
        }
        let entry = DictionaryEntry {
            id: Uuid::new_v4().to_string(),
            phrase,
            note,
            enabled: true,
            hits: 0,
            created_at: Utc::now().to_rfc3339(),
        };
        entries.insert(0, entry.clone());
        self.write_locked(&entries)?;
        Ok(entry)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut entries = self.read_locked()?;
        let before = entries.len();
        entries.retain(|e| e.id != id);
        if entries.len() == before {
            return Ok(());
        }
        self.write_locked(&entries)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _guard = self.lock.lock();
        let mut entries = self.read_locked()?;
        let mut found = false;
        for entry in entries.iter_mut() {
            if entry.id == id {
                entry.enabled = enabled;
                found = true;
                break;
            }
        }
        if !found {
            return Err(anyhow!("dictionary entry {} not found", id));
        }
        self.write_locked(&entries)
    }

    /// 扫描一段最终文本，对每个 enabled 词条按出现次数累加 `hits`。
    ///
    /// 匹配是大小写不敏感的子串扫描：「Hello hello HELLO」算 3 次。
    /// 返回本次累加的总命中数，方便调用方记录到 history.dictionary_entry_count。
    pub fn record_hits(&self, text: &str) -> Result<u64> {
        if text.is_empty() {
            return Ok(0);
        }
        let _guard = self.lock.lock();
        let mut entries = self.read_locked()?;
        if entries.is_empty() {
            return Ok(0);
        }
        let haystack = text.to_lowercase();
        let mut total: u64 = 0;
        let mut changed = false;
        for entry in entries.iter_mut() {
            if !entry.enabled {
                continue;
            }
            let needle = entry.phrase.trim().to_lowercase();
            if needle.is_empty() {
                continue;
            }
            let count = count_occurrences(&haystack, &needle);
            if count > 0 {
                entry.hits = entry.hits.saturating_add(count);
                total = total.saturating_add(count);
                changed = true;
            }
        }
        if changed {
            self.write_locked(&entries)?;
        }
        Ok(total)
    }

    fn read_locked(&self) -> Result<Vec<DictionaryEntry>> {
        read_or_default::<Vec<DictionaryEntry>>(&self.path)
    }

    fn write_locked(&self, entries: &[DictionaryEntry]) -> Result<()> {
        let json = serde_json::to_vec_pretty(entries).context("encode vocab failed")?;
        atomic_write(&self.path, &json)
    }
}

/// 统计 `needle` 在 `haystack` 中的非重叠出现次数。两侧调用前都应已转小写。
fn count_occurrences(haystack: &str, needle: &str) -> u64 {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count: u64 = 0;
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(needle) {
        count = count.saturating_add(1);
        start = start + pos + needle.len();
        if start >= haystack.len() {
            break;
        }
    }
    count
}

pub fn list_vocab_presets() -> Result<VocabPresetStore> {
    let dir = data_dir()?;
    ensure_dir(&dir)?;
    read_or_default::<VocabPresetStore>(&dir.join(VOCAB_PRESETS_FILE))
}

pub fn save_vocab_presets(store: &VocabPresetStore) -> Result<()> {
    let dir = data_dir()?;
    ensure_dir(&dir)?;
    let path = dir.join(VOCAB_PRESETS_FILE);
    let json = serde_json::to_vec_pretty(store).context("encode vocab presets failed")?;
    atomic_write(&path, &json)
}

// ───────────────────────── CorrectionRuleStore ─────────────────────────

pub struct CorrectionRuleStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl CorrectionRuleStore {
    pub fn new() -> Result<Self> {
        let dir = data_dir()?;
        ensure_dir(&dir)?;
        Ok(Self {
            path: dir.join(CORRECTION_RULES_FILE),
            lock: Mutex::new(()),
        })
    }

    pub fn list(&self) -> Result<Vec<CorrectionRule>> {
        let _guard = self.lock.lock();
        self.read_locked()
    }

    pub fn add(&self, pattern: String, replacement: String) -> Result<CorrectionRule> {
        let pattern = pattern.trim().to_string();
        let replacement = replacement.trim().to_string();
        validate_correction_rule_syntax(&pattern, &replacement)?;
        let _guard = self.lock.lock();
        let mut rules = self.read_locked()?;
        let rule = CorrectionRule {
            id: Uuid::new_v4().to_string(),
            pattern,
            replacement,
            enabled: true,
            created_at: Utc::now().to_rfc3339(),
        };
        rules.insert(0, rule.clone());
        self.write_locked(&rules)?;
        Ok(rule)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut rules = self.read_locked()?;
        let before = rules.len();
        rules.retain(|r| r.id != id);
        if rules.len() == before {
            return Ok(());
        }
        self.write_locked(&rules)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _guard = self.lock.lock();
        let mut rules = self.read_locked()?;
        let mut found = false;
        for rule in rules.iter_mut() {
            if rule.id == id {
                rule.enabled = enabled;
                found = true;
                break;
            }
        }
        if !found {
            return Err(anyhow!("correction rule {} not found", id));
        }
        self.write_locked(&rules)
    }

    fn read_locked(&self) -> Result<Vec<CorrectionRule>> {
        read_or_default::<Vec<CorrectionRule>>(&self.path)
    }

    fn write_locked(&self, rules: &[CorrectionRule]) -> Result<()> {
        let json = serde_json::to_vec_pretty(rules).context("encode correction rules failed")?;
        atomic_write(&self.path, &json)
    }
}

fn validate_correction_rule_syntax(pattern: &str, replacement: &str) -> Result<()> {
    if pattern.is_empty() {
        return Err(anyhow!("correction rule pattern is empty"));
    }
    let pattern_token_count = pattern.matches(CORRECTION_NUM_TOKEN).count();
    if pattern_token_count > 1 {
        return Err(anyhow!("unsupported correction rule syntax"));
    }
    if replacement.contains(CORRECTION_NUM_TOKEN) && pattern_token_count == 0 {
        return Err(anyhow!("unsupported correction rule syntax"));
    }
    if pattern_token_count == 1 {
        let Some((prefix, suffix)) = pattern.split_once(CORRECTION_NUM_TOKEN) else {
            return Err(anyhow!("unsupported correction rule syntax"));
        };
        if prefix.is_empty() && suffix.is_empty() {
            return Err(anyhow!("unsupported correction rule syntax"));
        }
    }
    Ok(())
}

// ───────────────────────── CredentialsVault ─────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialAccount {
    VolcengineApiKey,
    VolcengineAppKey,
    VolcengineAccessKey,
    VolcengineResourceId,
    ArkApiKey,
    ArkModelId,
    ArkEndpoint,
    LlmProxyMode,
    LlmProxyUrl,
    /// Active ASR provider's API key (used by Whisper-compatible providers).
    AsrApiKey,
    /// Active ASR provider's base URL.
    AsrEndpoint,
    /// Active ASR provider's model name.
    AsrModel,
    /// Active ASR provider's optional hotword vocabulary ID.
    AsrVocabularyId,
    /// Active ASR provider's network proxy mode.
    AsrProxyMode,
    /// Active ASR provider's custom network proxy URL.
    AsrProxyUrl,
}

impl CredentialAccount {
    /// Account names match the Swift `CredentialAccount` constants exactly so
    /// existing Keychain entries written by the macOS Swift app remain
    /// readable after upgrade.
    pub fn keyring_account(&self) -> &'static str {
        match self {
            CredentialAccount::VolcengineApiKey => "volcengine.api_key",
            CredentialAccount::VolcengineAppKey => "volcengine.app_key",
            CredentialAccount::VolcengineAccessKey => "volcengine.access_key",
            CredentialAccount::VolcengineResourceId => "volcengine.resource_id",
            CredentialAccount::ArkApiKey => "ark.api_key",
            CredentialAccount::ArkModelId => "ark.model_id",
            CredentialAccount::ArkEndpoint => "ark.endpoint",
            CredentialAccount::LlmProxyMode => "llm.proxy_mode",
            CredentialAccount::LlmProxyUrl => "llm.proxy_url",
            CredentialAccount::AsrApiKey => "asr.api_key",
            CredentialAccount::AsrEndpoint => "asr.endpoint",
            CredentialAccount::AsrModel => "asr.model",
            CredentialAccount::AsrVocabularyId => "asr.vocabulary_id",
            CredentialAccount::AsrProxyMode => "asr.proxy_mode",
            CredentialAccount::AsrProxyUrl => "asr.proxy_url",
        }
    }

    pub fn all() -> &'static [CredentialAccount] {
        &[
            CredentialAccount::VolcengineApiKey,
            CredentialAccount::VolcengineAppKey,
            CredentialAccount::VolcengineAccessKey,
            CredentialAccount::VolcengineResourceId,
            CredentialAccount::ArkApiKey,
            CredentialAccount::ArkModelId,
            CredentialAccount::ArkEndpoint,
            CredentialAccount::LlmProxyMode,
            CredentialAccount::LlmProxyUrl,
            CredentialAccount::AsrApiKey,
            CredentialAccount::AsrEndpoint,
            CredentialAccount::AsrModel,
            CredentialAccount::AsrVocabularyId,
            CredentialAccount::AsrProxyMode,
            CredentialAccount::AsrProxyUrl,
        ]
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsSnapshot {
    pub volcengine_api_key: Option<String>,
    pub volcengine_app_key: Option<String>,
    pub volcengine_access_key: Option<String>,
    pub volcengine_resource_id: Option<String>,
    pub asr_api_key: Option<String>,
    pub asr_endpoint: Option<String>,
    pub asr_model: Option<String>,
    pub ark_api_key: Option<String>,
    pub ark_model_id: Option<String>,
    pub ark_endpoint: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceGithubCredentials {
    pub access_token: String,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub login: String,
    #[serde(default)]
    pub expires_at_epoch_secs: Option<i64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub refresh_token_expires_at_epoch_secs: Option<i64>,
    #[serde(default)]
    pub saved_at_epoch_secs: i64,
}

impl MarketplaceGithubCredentials {
    pub fn is_empty(&self) -> bool {
        self.access_token.trim().is_empty()
    }
}

/// 凭据存储——系统凭据库；旧 JSON 文件只作为迁移来源。
pub struct CredentialsVault;

impl CredentialsVault {
    /// 系统凭据库 service name；macOS 下对应 Keychain service。
    pub const SERVICE_NAME: &'static str = "com.listener.type";

    pub fn get(account: CredentialAccount) -> Result<Option<String>> {
        let _guard = credentials_lock().lock();
        Ok(lookup_account(&load_credentials(), account))
    }

    /// Reload the chunked credential document from the OS vault.
    ///
    /// The normal process cache avoids repeated macOS Keychain ACL prompts. On
    /// Windows, however, the settings surface or a validation helper can update
    /// Credential Manager while the long-running tray process still holds the
    /// previous Resource ID. Call this once at a provider-session boundary so
    /// the next recording cannot keep consuming a stale grant until restart.
    #[cfg(target_os = "windows")]
    pub fn refresh_from_system() -> Result<()> {
        let _guard = credentials_lock().lock();
        let root = match load_keyring_credentials()? {
            Some(root) => root,
            None => migrate_legacy_sources_for_update()?,
        };
        store_credentials_cache(&root);
        Ok(())
    }

    pub fn set(account: CredentialAccount, value: &str) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        let v = if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        };
        write_account(&mut root, account, v);
        save_credentials(&root)
    }

    pub fn remove(account: CredentialAccount) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        write_account(&mut root, account, None);
        save_credentials(&root)
    }

    /// Account tokens share the existing chunked OS vault, never Preferences/snapshot IPC.
    pub fn get_cloud_account() -> Result<Option<String>> {
        let _guard = credentials_lock().lock();
        Ok(load_credentials().cloud_account)
    }

    pub fn set_cloud_account(value: Option<String>) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        root.cloud_account = value;
        save_credentials(&root)
    }

    pub fn get_active_asr() -> String {
        let _guard = credentials_lock().lock();
        load_credentials().active.asr
    }

    pub fn set_active_asr_provider(id: &str) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        root.active.asr = id.to_string();
        save_credentials(&root)
    }

    pub fn set_active_llm_provider(id: &str) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        root.active.llm = id.to_string();
        save_credentials(&root)
    }

    pub fn get_active_llm() -> String {
        let _guard = credentials_lock().lock();
        load_credentials().active.llm
    }

    pub fn marketplace_github_credentials() -> Result<Option<MarketplaceGithubCredentials>> {
        let _guard = credentials_lock().lock();
        Ok(load_credentials().marketplace.github)
    }

    pub fn set_marketplace_github_credentials(
        credentials: MarketplaceGithubCredentials,
    ) -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        root.marketplace.github = if credentials.is_empty() {
            None
        } else {
            Some(credentials)
        };
        save_credentials(&root)
    }

    pub fn remove_marketplace_github_credentials() -> Result<()> {
        let _guard = credentials_lock().lock();
        let mut root = load_credentials_for_update()?;
        root.marketplace.github = None;
        save_credentials(&root)
    }

    pub fn snapshot() -> CredentialsSnapshot {
        let _guard = credentials_lock().lock();
        let root = load_credentials();
        CredentialsSnapshot {
            volcengine_api_key: lookup_account(&root, CredentialAccount::VolcengineApiKey),
            volcengine_app_key: lookup_account(&root, CredentialAccount::VolcengineAppKey),
            volcengine_access_key: lookup_account(&root, CredentialAccount::VolcengineAccessKey),
            volcengine_resource_id: lookup_account(&root, CredentialAccount::VolcengineResourceId),
            asr_api_key: lookup_account(&root, CredentialAccount::AsrApiKey),
            asr_endpoint: lookup_account(&root, CredentialAccount::AsrEndpoint),
            asr_model: lookup_account(&root, CredentialAccount::AsrModel),
            ark_api_key: lookup_account(&root, CredentialAccount::ArkApiKey),
            ark_model_id: lookup_account(&root, CredentialAccount::ArkModelId),
            ark_endpoint: lookup_account(&root, CredentialAccount::ArkEndpoint),
        }
    }
}

#[cfg(test)]
mod speech_api_key_tests {
    use super::*;
    #[test]
    fn speech_api_key_is_independent_of_legacy_app_and_other_providers() {
        let mut root = CredsRoot::default();
        root.active.asr = "volcengine".into();
        write_account(&mut root, CredentialAccount::AsrApiKey, Some("legacy-app-id".into()));
        write_account(&mut root, CredentialAccount::VolcengineAccessKey, Some("legacy-token".into()));
        assert_eq!(lookup_account(&root, CredentialAccount::VolcengineAppKey).as_deref(), Some("legacy-app-id"));
        assert_eq!(lookup_account(&root, CredentialAccount::VolcengineApiKey), None);
        write_account(&mut root, CredentialAccount::VolcengineApiKey, Some("new-speech-key".into()));
        let roundtrip: CredsRoot = serde_json::from_str(&serde_json::to_string(&root).unwrap()).unwrap();
        assert_eq!(lookup_account(&roundtrip, CredentialAccount::VolcengineApiKey).as_deref(), Some("new-speech-key"));
        assert_eq!(lookup_account(&roundtrip, CredentialAccount::VolcengineAppKey).as_deref(), Some("legacy-app-id"));
        assert_eq!(lookup_account(&roundtrip, CredentialAccount::VolcengineAccessKey).as_deref(), Some("legacy-token"));
        root.active.asr = "whisper".into();
        assert_eq!(lookup_account(&root, CredentialAccount::VolcengineApiKey), None);
        write_account(&mut root, CredentialAccount::AsrApiKey, Some("other-provider-key".into()));
        root.active.asr = "volcengine".into();
        assert_eq!(lookup_account(&root, CredentialAccount::VolcengineApiKey).as_deref(), Some("new-speech-key"));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        asr_trace_path_for_session, chunk_json_payload, data_dir, list_vocab_presets,
        prune_recordings, read_preferences, recording_path_for_session, recordings_root,
        save_vocab_presets, sync_style_pack_preferences, validate_correction_rule_syntax,
        HistoryStore, KEYRING_CHUNK_MAX_UTF16_UNITS,
    };
    use crate::types::DictationSession;
    use crate::types::{builtin_style_packs, CustomStylePrompts, VocabPreset, VocabPresetStore};
    use std::fs;
    use std::path::PathBuf;

    #[test]
    #[ignore = "diagnostic: list configured LLM providers (presence only, no secrets)"]
    fn diagnostic_llm_provider_presence() {
        let root = super::load_credentials();
        println!("active llm provider = {}", root.active.llm);
        for (id, entry) in &root.providers.llm {
            println!(
                "llm provider {id}: apiKey={} baseURL={} model={:?}",
                if entry.apiKey.as_deref().unwrap_or("").is_empty() {
                    "MISSING"
                } else {
                    "set"
                },
                if entry.baseURL.as_deref().unwrap_or("").is_empty() {
                    "MISSING"
                } else {
                    "set"
                },
                entry.model.as_deref().unwrap_or("<none>")
            );
        }
    }

    #[test]
    fn default_test_data_dir_is_process_scoped_and_outside_production_profile() {
        let resolved = data_dir().expect("test data dir");
        assert!(resolved.starts_with(std::env::temp_dir()));
        assert!(resolved
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("listener-type-test-data-")));
    }

    /// RAII guard: use a thread-local data root so parallel coordinator tests
    /// never observe or delete this test's temporary directory.
    struct DataDirGuard {
        path: PathBuf,
        previous: Option<PathBuf>,
    }
    impl Drop for DataDirGuard {
        fn drop(&mut self) {
            super::TEST_DATA_DIR_OVERRIDE.with(|slot| {
                slot.replace(self.previous.take());
            });
            let _ = fs::remove_dir_all(&self.path);
        }
    }
    fn scoped_data_dir() -> DataDirGuard {
        let tmp: PathBuf =
            std::env::temp_dir().join(format!("listener-type-data-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).expect("create temp data dir");
        let previous = super::TEST_DATA_DIR_OVERRIDE.with(|slot| slot.replace(Some(tmp.clone())));
        DataDirGuard {
            path: tmp,
            previous,
        }
    }

    #[test]
    fn dictionary_retry_preserves_persisted_word_and_user_settings() {
        let root = scoped_data_dir();
        let store = super::DictionaryStore::new().unwrap();
        let first = store.add("  Listener  ".into(), Some("my original note".into())).unwrap();
        assert_eq!(first.phrase, "Listener");
        assert_eq!(store.record_hits("Listener LISTENER").unwrap(), 2);
        store.set_enabled(&first.id, false).unwrap();
        let before = fs::read(root.path.join(super::VOCAB_FILE)).unwrap();
        let retry = store.add(" listener ".into(), Some("must not overwrite".into())).unwrap();
        assert_eq!(retry.id, first.id);
        assert_eq!(retry.note, first.note);
        assert_eq!(retry.created_at, first.created_at);
        assert_eq!(retry.phrase, "Listener");
        assert_eq!(retry.hits, 2);
        assert!(!retry.enabled);
        assert_eq!(fs::read(root.path.join(super::VOCAB_FILE)).unwrap(), before);
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(store.add(" \t\n ".into(), None).is_err());
        assert_eq!(fs::read(root.path.join(super::VOCAB_FILE)).unwrap(), before);
    }

    #[test]
    fn dictionary_concurrent_adds_keep_one_identity_and_distinct_words() {
        let _root = scoped_data_dir();
        let store = std::sync::Arc::new(super::DictionaryStore::new().unwrap());
        let threads: Vec<_> = (0..8).map(|index| {
            let store = store.clone();
            std::thread::spawn(move || store.add(if index % 2 == 0 { "Denzic" } else { " denzic " }.into(), None).unwrap().id)
        }).collect();
        let ids: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        assert!(ids.iter().all(|id| id == &ids[0]));
        store.add("Denzic Pro".into(), None).unwrap();
        store.add("你好".into(), None).unwrap();
        assert_eq!(store.list().unwrap().len(), 3);
    }

    fn make_session(id: &str) -> DictationSession {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","createdAt":"2026-07-26T00:00:00Z","rawTranscript":"r","finalText":"f","mode":"raw","insertStatus":"copiedFallback"}}"#
        ))
        .expect("parse DictationSession")
    }

    #[test]
    fn history_media_duration_normalizes_legacy_rows_without_rewriting() {
        let _guard = scoped_data_dir();
        let store = HistoryStore::new().expect("history");
        let mut legacy = make_session("legacy");
        legacy.duration_ms = Some(2_527);
        let mut stats = crate::embedded_audio::collect_notifications(std::iter::empty::<&[u8]>())
            .expect("collector").stats();
        stats.reconstructed_pcm_bytes = 926_498;
        legacy.embedded_audio_stats = Some(stats);
        let mut no_media_evidence = make_session("unknown");
        no_media_evidence.duration_ms = Some(7_000);
        let original = serde_json::to_vec(&vec![legacy, no_media_evidence]).unwrap();
        fs::write(&store.path, &original).expect("write legacy fixture");
        let rows = store.list().expect("read history");
        assert_eq!(rows[0].duration_ms, Some(28_953));
        assert_eq!(rows[0].id, "legacy");
        assert_eq!(rows[0].raw_transcript, "r");
        assert_eq!(rows[0].final_text, "f");
        assert_eq!(rows[1].duration_ms, Some(7_000));
        assert_eq!(fs::read(&store.path).unwrap(), original);
    }

    #[test]
    fn history_notifies_only_after_committed_changes() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let _guard = scoped_data_dir();
        let store = HistoryStore::new().expect("history");
        let count = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&count);
        let path = store.path.clone();
        store.set_change_notifier(move || {
            // The event must follow replacement of the complete JSON file.
            let bytes = fs::read(&path).expect("committed history exists");
            serde_json::from_slice::<Vec<DictationSession>>(&bytes).expect("complete history");
            observed.fetch_add(1, Ordering::SeqCst);
        });
        store.append(make_session("a")).expect("append");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        store.delete("a").expect("delete");
        assert_eq!(count.load(Ordering::SeqCst), 2);
        store.delete("missing").expect("absent delete");
        assert_eq!(count.load(Ordering::SeqCst), 2);
        store.clear().expect("clear");
        assert_eq!(count.load(Ordering::SeqCst), 3);
        fs::remove_file(&store.path).expect("remove test file");
        fs::create_dir(&store.path).expect("block atomic replacement");
        assert!(store.clear().is_err());
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn diagnostic_trace_cleanup_follows_recordings_and_removes_orphans() {
        let _guard = scoped_data_dir();
        let store = HistoryStore::new().expect("history");
        for id in ["paired", "orphan"] {
            store.append(make_session(id)).expect("append");
            fs::write(asr_trace_path_for_session(id).unwrap(), b"{}").unwrap();
        }
        fs::write(recording_path_for_session("paired").unwrap(), b"wav").unwrap();
        store.delete("paired").unwrap();
        store.delete("orphan").unwrap();
        assert!(!asr_trace_path_for_session("paired").unwrap().exists());
        assert!(!asr_trace_path_for_session("orphan").unwrap().exists());

        for id in ["a", "b", "orphan"] {
            fs::write(asr_trace_path_for_session(id).unwrap(), b"{}").unwrap();
        }
        for id in ["a", "b"] {
            fs::write(recording_path_for_session(id).unwrap(), b"wav").unwrap();
        }
        prune_recordings(0, Some(1)).unwrap();
        assert!(!asr_trace_path_for_session("orphan").unwrap().exists());
        for id in ["a", "b"] {
            assert_eq!(
                recording_path_for_session(id).unwrap().exists(),
                asr_trace_path_for_session(id).unwrap().exists()
            );
        }
        let unrelated = recordings_root().unwrap().join("unrelated.json");
        fs::write(&unrelated, b"{}").unwrap();
        fs::write(asr_trace_path_for_session("orphan").unwrap(), b"{}").unwrap();
        store.clear().unwrap();
        for id in ["a", "b", "orphan"] {
            assert!(!asr_trace_path_for_session(id).unwrap().exists());
        }
        assert!(unrelated.exists());
    }

    #[test]
    fn creds_llm_entry_accepts_legacy_base_url_alias() {
        // Owner vault used `baseUrl` while the Rust field is `baseURL`. Without
        // the alias, DeepSeek keys were sent to the ARK default host → 401.
        let entry: super::CredsLlmEntry = serde_json::from_str(
            r#"{"apiKey":"sk-test","baseUrl":"https://api.deepseek.com/v1","model":"deepseek-v4-flash"}"#,
        )
        .expect("parse CredsLlmEntry with baseUrl alias");
        assert_eq!(
            entry.baseURL.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(entry.apiKey.as_deref(), Some("sk-test"));
        let encoded = serde_json::to_string(&entry).expect("serialize");
        assert!(
            encoded.contains("baseURL"),
            "serialize must emit baseURL, got {encoded}"
        );
        assert!(
            !encoded.contains("baseUrl"),
            "serialize must not keep legacy baseUrl key, got {encoded}"
        );
    }

    /// 删一条历史时，对应的 debug 录音归档也必须被清掉（隐私预期 + 避免孤儿 wav）。
    #[test]
    fn history_delete_removes_session_recording_wav() {
        let _guard = scoped_data_dir();
        let store = HistoryStore::new().expect("history store");
        let id = "11111111-1111-1111-1111-111111111111";
        store.append(make_session(id)).expect("append");
        let wav = recording_path_for_session(id).expect("recording path");
        fs::write(&wav, b"RIFFfake").expect("write wav");
        assert!(wav.exists());
        assert_eq!(store.list().expect("list").len(), 1);

        store.delete(id).expect("delete");

        assert!(
            store.list().expect("list after").is_empty(),
            "history entry should be deleted"
        );
        assert!(
            !wav.exists(),
            "delete must also remove the session wav recording"
        );
    }

    /// 清空全部历史时，recordings 下所有 wav 也必须被清掉，不能留孤儿归档。
    #[test]
    fn history_clear_removes_all_recordings() {
        let _guard = scoped_data_dir();
        let store = HistoryStore::new().expect("history store");
        let recordings = recordings_root().expect("recordings root");
        fs::write(
            recordings.join("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa.wav"),
            b"x",
        )
        .expect("write wav a");
        fs::write(
            recordings.join("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb.wav"),
            b"y",
        )
        .expect("write wav b");

        store.clear().expect("clear");

        assert!(
            store.list().expect("list").is_empty(),
            "history should be empty"
        );
        let remaining: Vec<_> = fs::read_dir(&recordings)
            .expect("read dir after")
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("wav"))
            .collect();
        assert!(
            remaining.is_empty(),
            "clear must remove all wav recordings, found {remaining:?}"
        );
    }

    #[test]
    fn credential_payload_chunks_stay_under_windows_blob_limit() {
        let payload = format!(
            "{}{}{}",
            "a".repeat(KEYRING_CHUNK_MAX_UTF16_UNITS + 25),
            "😀".repeat(20),
            "b".repeat(KEYRING_CHUNK_MAX_UTF16_UNITS + 25)
        );
        let chunks = chunk_json_payload(&payload);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), payload);
        assert!(chunks
            .iter()
            .all(|chunk| chunk.encode_utf16().count() <= KEYRING_CHUNK_MAX_UTF16_UNITS));
    }

    #[test]
    fn legacy_streaming_insert_false_is_migrated_and_marker_is_persisted() {
        let tmp: PathBuf =
            std::env::temp_dir().join(format!("listener-type-prefs-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        fs::write(
            &path,
            r#"{
                "streamingInsert": false,
                "streamingInsertSaveClipboard": true
            }"#,
        )
        .expect("write legacy prefs");

        let prefs = read_preferences(&path).expect("read prefs");
        assert!(prefs.streaming_insert);
        assert!(prefs.streaming_insert_default_migrated);

        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                .expect("decode saved prefs");
        assert_eq!(
            saved
                .get("streamingInsert")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        assert_eq!(
            saved
                .get("streamingInsertDefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );

        // Already-migrated false was the Owner's actual setting. Normalize it
        // durably without changing independent output/clipboard preferences.
        let mut previously_migrated = saved;
        previously_migrated["streamingInsert"] = serde_json::json!(false);
        previously_migrated["copyDictationToClipboard"] = serde_json::json!(false);
        previously_migrated["copyFinalTextWithoutPasteConfirmation"] = serde_json::json!(false);
        previously_migrated["sendKeyAfterDictation"] = serde_json::json!(false);
        fs::write(&path, serde_json::to_vec_pretty(&previously_migrated).unwrap()).unwrap();
        let normalized = read_preferences(&path).expect("read previously migrated prefs");
        assert!(normalized.streaming_insert);
        assert!(!normalized.copy_dictation_to_clipboard);
        assert!(!normalized.copy_final_text_without_paste_confirmation);
        assert!(!normalized.send_key_after_dictation);
        let persisted = fs::read(&path).expect("read normalized prefs");
        let normalized_json: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert_eq!(normalized_json["streamingInsert"], true);
        for (key, value) in previously_migrated.as_object().unwrap() {
            if key != "streamingInsert" {
                assert_eq!(&normalized_json[key], value, "unexpected change: {key}");
            }
        }
        read_preferences(&path).expect("reread normalized prefs");
        assert_eq!(fs::read(&path).unwrap(), persisted);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn incorrect_filler_default_is_disabled_once_and_marker_is_persisted() {
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "listener-type-filler-prefs-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        fs::write(&path, r#"{"removeFillerWords":true}"#).expect("write legacy prefs");

        let prefs = read_preferences(&path).expect("read prefs");
        assert!(!prefs.remove_filler_words);
        assert!(prefs.remove_filler_words_default_migrated);

        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                .expect("decode saved prefs");
        assert_eq!(
            saved
                .get("removeFillerWords")
                .and_then(|value| value.as_bool()),
            Some(false)
        );
        assert_eq!(
            saved
                .get("removeFillerWordsDefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_asr_provider_marker_migration_preserves_existing_provider() {
        use crate::asr::local::companion_models::{PARAFORMER_PROVIDER_ID, SENSEVOICE_PROVIDER_ID};

        let tmp = std::env::temp_dir().join(format!(
            "listener-type-asr-provider-marker-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        for provider in ["volcengine", SENSEVOICE_PROVIDER_ID, PARAFORMER_PROVIDER_ID] {
            let original = serde_json::json!({ "activeAsrProvider": provider });
            fs::write(&path, serde_json::to_vec(&original).unwrap()).expect("write legacy prefs");

            let prefs = read_preferences(&path).expect("read prefs");
            assert_eq!(prefs.active_asr_provider, provider);
            assert!(prefs.active_asr_provider_default_migrated);

            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                    .expect("decode saved prefs");
            assert_eq!(saved["activeAsrProvider"].as_str(), Some(provider));
            assert_eq!(saved["activeAsrProviderDefaultMigrated"].as_bool(), Some(true));
            assert_eq!(read_preferences(&path).unwrap().active_asr_provider, provider);
        }
        fs::remove_dir_all(tmp).expect("remove test prefs");
    }

    #[test]
    fn legacy_windows_whisper_selection_migrates_to_the_companion_provider() {
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "listener-type-asr-provider-prefs-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        fs::write(
            &path,
            r#"{
                "activeAsrProvider": "foundry-local-whisper",
                "activeLlmProvider": "ark"
            }"#,
        )
        .expect("write legacy prefs");

        let prefs = read_preferences(&path).expect("read prefs");
        let expected = if cfg!(target_os = "windows") {
            crate::asr::local::companion_models::PARAFORMER_PROVIDER_ID
        } else {
            crate::asr::local::companion_models::RETIRED_WHISPER_PROVIDER_ID
        };
        assert_eq!(
            prefs.active_asr_provider,
            expected
        );
        assert!(prefs.active_asr_provider_default_migrated);

        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                .expect("decode saved prefs");
        assert_eq!(
            saved
                .get("activeAsrProvider")
                .and_then(|value| value.as_str()),
            Some(expected)
        );
        assert_eq!(
            saved
                .get("activeAsrProviderDefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_status_led_all_full_default_is_migrated_and_marker_is_persisted() {
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "listener-type-status-led-prefs-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        fs::write(
            &path,
            r#"{
                "deviceStatusLedBrightnessPercent": 100,
                "deviceKeyLedBrightnessPercent": 100,
                "deviceKnobLedBrightnessPercent": 100,
                "deviceEdgeLedBrightnessPercent": 100
            }"#,
        )
        .expect("write legacy prefs");

        let prefs = read_preferences(&path).expect("read prefs");
        assert_eq!(prefs.device_status_led_brightness_percent, 50);
        assert_eq!(prefs.device_key_led_brightness_percent, 80);
        assert_eq!(prefs.device_knob_led_brightness_percent, 100);
        assert_eq!(prefs.device_edge_led_brightness_percent, 100);
        assert!(prefs.device_status_led_default_migrated);
        assert!(prefs.device_key_led_default_migrated);
        assert!(prefs.device_led_brightness_102_default_migrated);

        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                .expect("decode saved prefs");
        assert_eq!(
            saved
                .get("deviceStatusLedBrightnessPercent")
                .and_then(|value| value.as_u64()),
            Some(50)
        );
        assert_eq!(
            saved
                .get("deviceKeyLedBrightnessPercent")
                .and_then(|value| value.as_u64()),
            Some(80)
        );
        assert_eq!(
            saved
                .get("deviceStatusLedDefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        assert_eq!(
            saved
                .get("deviceKeyLedDefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );
        assert_eq!(
            saved
                .get("deviceLedBrightness102DefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legacy_status_key_led_fifty_default_is_migrated_and_marker_is_persisted() {
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "listener-type-status-key-led-50-prefs-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let path = tmp.join("preferences.json");
        fs::write(
            &path,
            r#"{
                "deviceStatusLedBrightnessPercent": 50,
                "deviceKeyLedBrightnessPercent": 50,
                "deviceKnobLedBrightnessPercent": 100,
                "deviceEdgeLedBrightnessPercent": 100,
                "deviceStatusLedDefaultMigrated": true,
                "deviceKeyLedDefaultMigrated": true,
                "deviceLowPowerIdleMinutes": 3,
                "devicePluggedLowPowerEnabled": true
            }"#,
        )
        .expect("write legacy prefs");

        let prefs = read_preferences(&path).expect("read prefs");
        assert_eq!(prefs.device_status_led_brightness_percent, 50);
        assert_eq!(prefs.device_key_led_brightness_percent, 80);
        assert_eq!(prefs.device_knob_led_brightness_percent, 100);
        assert_eq!(prefs.device_edge_led_brightness_percent, 100);
        assert_eq!(prefs.device_low_power_idle_minutes, 3);
        assert_eq!(prefs.device_plugged_low_power_idle_minutes, 3);
        assert_eq!(prefs.device_battery_low_power_idle_minutes, 3);
        assert!(prefs.device_led_brightness_102_default_migrated);

        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read saved prefs"))
                .expect("decode saved prefs");
        assert_eq!(
            saved
                .get("deviceStatusLedBrightnessPercent")
                .and_then(|value| value.as_u64()),
            Some(50)
        );
        assert_eq!(
            saved
                .get("deviceKeyLedBrightnessPercent")
                .and_then(|value| value.as_u64()),
            Some(80)
        );
        assert_eq!(
            saved
                .get("deviceLowPowerIdleMinutes")
                .and_then(|value| value.as_u64()),
            Some(3)
        );
        assert_eq!(
            saved
                .get("devicePluggedLowPowerIdleMinutes")
                .and_then(|value| value.as_u64()),
            Some(3)
        );
        assert_eq!(
            saved
                .get("deviceBatteryLowPowerIdleMinutes")
                .and_then(|value| value.as_u64()),
            Some(3)
        );
        assert_eq!(
            saved
                .get("deviceLedBrightness102DefaultMigrated")
                .and_then(|value| value.as_bool()),
            Some(true)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn vocab_presets_roundtrip_json_file() {
        let tmp: PathBuf =
            std::env::temp_dir().join(format!("listener-type-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).expect("create temp dir");
        // Linux path helper uses XDG_DATA_HOME first.
        unsafe {
            std::env::set_var("XDG_DATA_HOME", &tmp);
        }
        let store = VocabPresetStore {
            custom: vec![VocabPreset {
                id: "test".into(),
                name: "测试".into(),
                phrases: vec!["PR".into(), "CI".into()],
            }],
            overrides: vec![],
            disabled_builtin_preset_ids: vec!["chef".into()],
        };
        save_vocab_presets(&store).expect("save presets");
        let loaded = list_vocab_presets().expect("list presets");
        assert_eq!(loaded.custom.len(), 1);
        assert_eq!(loaded.custom[0].id, "test");
        assert_eq!(
            loaded.custom[0].phrases,
            vec!["PR".to_string(), "CI".to_string()]
        );
        assert_eq!(loaded.disabled_builtin_preset_ids, vec!["chef".to_string()]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn correction_rule_syntax_rejects_silent_noops() {
        assert!(validate_correction_rule_syntax("{num}粒", "{num}例").is_ok());
        assert!(validate_correction_rule_syntax("几粒", "几例").is_ok());
        assert!(validate_correction_rule_syntax("", "几例").is_err());
        assert!(validate_correction_rule_syntax("{num}", "{num}例").is_err());
        assert!(validate_correction_rule_syntax("{num}到{num}粒", "{num}例").is_err());
        assert!(validate_correction_rule_syntax("几粒", "{num}例").is_err());
    }

    #[test]
    fn failed_trial_style_write_must_not_leave_a_ghost_preset_in_memory() {
        use super::StylePackStore;
        use crate::types::{PolishMode, StylePackKind};
        use parking_lot::Mutex;
        use uuid::Uuid;
        let root = std::env::temp_dir().join(format!("listener-style-write-failure-{}", Uuid::new_v4().simple()));
        let blocked_path = root.join("style-packs.json");
        fs::create_dir_all(&blocked_path).expect("owned directory rejects metadata replacement");
        let icon = root.join("assets/imported-existing/icon.png");
        fs::create_dir_all(icon.parent().expect("owned icon parent")).expect("icon directory");
        fs::write(&icon, b"owned test marker").expect("owned icon");
        let mut initial = builtin_style_packs();
        initial[0].prompt = "previously saved custom wording".into();
        let mut existing = initial[1].clone();
        existing.id = "imported-existing".into();
        existing.kind = StylePackKind::Imported;
        existing.icon_path = Some(icon.to_string_lossy().to_string());
        initial.push(existing.clone());
        let before = serde_json::to_value(&initial).expect("original state");
        let store = StylePackStore { path: blocked_path, asset_root: root.join("assets"), state: Mutex::new(initial.clone()) };
        let template = initial.iter().find(|pack| pack.base_mode == PolishMode::Light).expect("template").clone();
        let zip_path = root.join("owned-import.zip");
        store.export_to_zip("builtin.raw", &zip_path).expect("owned valid import fixture");
        let mut observations = Vec::new();
        macro_rules! must_rollback {
            ($name:expr, $mutation:expr) => {{
                let result = $mutation;
                let after = serde_json::to_value(store.list().expect("state after failed mutation")).expect("state JSON");
                observations.push(($name, result.is_err() && after == before));
            }};
        }
        must_rollback!("trial create", store.create_for_text_trial(template.clone()));
        must_rollback!("normal create", store.create_from_template(template));
        let mut edited = existing.clone();
        edited.prompt = "new unsaved wording".into();
        must_rollback!("edit", store.upsert(edited));
        must_rollback!("origin", store.set_origin(&existing.id, Some("remote-id".into()), Some("author".into())));
        must_rollback!("enable", store.set_enabled("builtin.light", false));
        must_rollback!("reset", store.reset_builtin("builtin.raw"));
        must_rollback!("delete", store.remove_imported(&existing.id));
        let icon_kept_after_failed_delete = icon.exists();
        must_rollback!("import", store.import_from_zip(&zip_path));
        assert!(root.starts_with(std::env::temp_dir()));
        fs::remove_dir_all(root).expect("remove owned failure directory");
        assert!(observations.iter().all(|(_, kept)| *kept), "failed persistence changed visible state: {observations:?}");
        assert!(icon_kept_after_failed_delete, "failed delete must retain the old asset");
    }

    #[test]
    fn text_trial_templates_stay_out_of_daily_cycle_and_keep_normal_creation_compatible() {
        use super::{read_or_default, StylePackStore};
        use crate::types::{PolishMode, StylePack, UserPreferences};
        use parking_lot::Mutex;
        use uuid::Uuid;
        let root = std::env::temp_dir().join(format!("listener-trial-style-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("private test directory");
        let mut packs = builtin_style_packs();
        for pack in &mut packs { pack.enabled = pack.base_mode == PolishMode::Raw; }
        let store = StylePackStore { path: root.join("style-packs.json"), asset_root: root.join("assets"), state: Mutex::new(packs.clone()) };
        let mut prefs = UserPreferences::default();
        prefs.active_style_pack_id = "builtin.raw".into();
        prefs.default_mode = PolishMode::Raw;
        sync_style_pack_preferences(&mut prefs, &packs);
        let before = serde_json::to_value(&prefs).expect("baseline preferences");
        let template = packs.iter().find(|pack| pack.base_mode == PolishMode::Light).expect("light template").clone();
        let trial = store.create_for_text_trial(template.clone()).expect("trial preset");
        assert!(!trial.enabled && !trial.active);
        assert_eq!(store.get(&trial.id).expect("trial remains addressable").prompt, template.prompt);
        let persisted: Vec<StylePack> = read_or_default(&store.path).expect("saved trial preset");
        assert!(!persisted.iter().find(|pack| pack.id == trial.id).expect("persisted trial").enabled);
        assert!(!sync_style_pack_preferences(&mut prefs, &store.list().expect("list after trial")));
        assert_eq!(serde_json::to_value(&prefs).expect("after trial"), before);
        let ordinary = store.create_from_template(template).expect("ordinary creation");
        assert!(ordinary.enabled && !ordinary.active);
        assert!(sync_style_pack_preferences(&mut prefs, &store.list().expect("normal list")));
        assert!(prefs.enabled_modes.contains(&PolishMode::Light));
        assert!(root.starts_with(std::env::temp_dir()));
        fs::remove_dir_all(root).expect("remove owned test directory");
    }

    #[test]
    fn sync_style_pack_preferences_uses_builtin_store_prompts_as_source_of_truth() {
        let mut prefs = crate::types::UserPreferences {
            style_system_prompts: crate::types::StyleSystemPrompts {
                raw: "stale raw".into(),
                light: "stale light".into(),
                structured: "stale structured".into(),
                formal: "stale formal".into(),
            },
            custom_style_prompts: CustomStylePrompts {
                raw: String::new(),
                light: "legacy extra instruction".into(),
                structured: String::new(),
                formal: String::new(),
            },
            ..Default::default()
        };
        let mut packs = builtin_style_packs();
        let light = packs
            .iter_mut()
            .find(|pack| pack.id == "builtin.light")
            .expect("builtin light pack");
        light.prompt = "fresh light prompt from store".into();

        assert!(sync_style_pack_preferences(&mut prefs, &packs));
        assert_eq!(prefs.style_system_prompts.raw, packs[0].prompt);
        assert_eq!(
            prefs.style_system_prompts.light,
            "fresh light prompt from store"
        );
        assert_eq!(prefs.style_system_prompts.structured, packs[2].prompt);
        assert_eq!(prefs.style_system_prompts.formal, packs[3].prompt);
        assert_eq!(prefs.custom_style_prompts, CustomStylePrompts::default());
    }
}

#[cfg(all(test, target_os = "windows"))]
#[test]
#[ignore = "native isolated Credential Manager namespace; no real app credentials"]
fn native_unrelated_settings_save_preserves_newer_resource_credentials() {
    let service = format!("com.listener.type.test.resource.{}", uuid::Uuid::new_v4());
    TEST_CREDENTIAL_SERVICE.with(|value| *value.borrow_mut() = Some(service));
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            delete_keyring_password("credentials.v1");
            for i in 0..3 { delete_keyring_password(&format!("credentials.v1.chunk.{i}")); }
            *credentials_cache().lock() = None;
            TEST_CREDENTIAL_SERVICE.with(|value| *value.borrow_mut() = None);
        }
    }
    let _cleanup = Cleanup;
    let mut old = CredsRoot::default();
    write_account(&mut old, CredentialAccount::VolcengineAppKey, Some("test-old-app".into()));
    write_account(&mut old, CredentialAccount::VolcengineAccessKey, Some("test-old-secret".into()));
    write_account(&mut old, CredentialAccount::VolcengineResourceId, Some("volc.seedasr.sauc.duration".into()));
    save_credentials(&old).unwrap();
    let mut newer = old.clone();
    write_account(&mut newer, CredentialAccount::VolcengineAppKey, Some("test-new-app".into()));
    write_account(&mut newer, CredentialAccount::VolcengineAccessKey, Some("test-new-secret".into()));
    write_account(&mut newer, CredentialAccount::VolcengineResourceId, Some("volc.bigasr.sauc.duration".into()));
    save_credentials(&newer).unwrap();
    // A long-running tray process still has its old cache when a native helper
    // has updated the vault. Saving an unrelated preference syncs active IDs.
    store_credentials_cache(&old);
    CredentialsVault::set_active_asr_provider("volcengine").unwrap();
    CredentialsVault::set_active_llm_provider("deepseek").unwrap();
    let actual = load_keyring_credentials().unwrap().unwrap();
    assert_eq!(lookup_account(&actual, CredentialAccount::VolcengineAppKey), Some("test-new-app".into()));
    assert_eq!(lookup_account(&actual, CredentialAccount::VolcengineAccessKey), Some("test-new-secret".into()));
    assert_eq!(lookup_account(&actual, CredentialAccount::VolcengineResourceId), Some("volc.bigasr.sauc.duration".into()));
    println!("isolated_native_vault=true;newer_app_token_resource_retained=true;user_credentials_touched=false");
}
