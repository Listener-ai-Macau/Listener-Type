use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::companion_models::{CompanionModel, ModelFile, TOKENS_FILE, WEIGHTS_FILE};

static DOWNLOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn sensevoice_dir() -> Result<PathBuf> {
    Ok(crate::persistence::local_models_root()?.join(CompanionModel::SenseVoice.provider_id()))
}

pub(super) fn ready_dir() -> Option<PathBuf> {
    let path = sensevoice_dir().ok()?;
    [WEIGHTS_FILE, TOKENS_FILE, "ready"].iter().all(|name| path.join(name).is_file())
        .then_some(path)
}

// An incomplete network transfer never publishes the ready directory.
struct StagedModel(PathBuf);

impl Drop for StagedModel {
    fn drop(&mut self) {
        // Only these files can exist in the freshly created staging directory.
        for name in [WEIGHTS_FILE, TOKENS_FILE, "ready"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(super) async fn install_sensevoice() -> Result<()> {
    let _download = DOWNLOAD.lock().await;
    if ready_dir().is_some() {
        return Ok(());
    }
    let dest = sensevoice_dir()?;
    if dest.exists() {
        bail!("The SenseVoice model directory already exists without a complete model.");
    }
    let parent = dest.parent().context("SenseVoice model has no parent directory")?;
    tokio::fs::create_dir_all(parent).await?;
    let staged = StagedModel(parent.join(format!(".sensevoice-{}", uuid::Uuid::new_v4())));
    tokio::fs::create_dir(&staged.0).await?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()?;
    let assets = CompanionModel::SenseVoice.assets();
    let base = assets.download_base.as_deref().context("SenseVoice download source is missing")?;
    for name in [TOKENS_FILE, WEIGHTS_FILE] {
        download_file(&client, &staged.0, base, name, &assets.files[name])
            .await.with_context(|| format!("Could not prepare SenseVoice {name}"))?;
    }
    tokio::fs::write(staged.0.join("ready"), &assets.files[WEIGHTS_FILE].sha256).await?;
    tokio::fs::rename(&staged.0, &dest).await?;
    let bytes: u64 = assets.files.values().map(|file| file.bytes).sum();
    log::info!("[local-dictation] SenseVoice download verified bytes={bytes}");
    Ok(())
}

async fn download_file(
    client: &reqwest::Client,
    staged: &Path,
    base: &str,
    name: &str,
    asset: &ModelFile,
) -> Result<()> {
    let mut response = client.get(format!("{base}{name}")).send().await?.error_for_status()?;
    if let Some(length) = response.content_length() {
        ensure!(length == asset.bytes, "unexpected model file size");
    }
    let mut file = tokio::fs::File::create(staged.join(name)).await?;
    let mut digest = Sha256::new();
    let mut bytes = 0;
    while let Some(chunk) = response.chunk().await? {
        bytes += chunk.len() as u64;
        ensure!(bytes <= asset.bytes, "model file exceeded its declared size");
        digest.update(&chunk);
        file.write_all(&chunk).await?;
    }
    ensure!(bytes == asset.bytes, "model file ended early");
    ensure!(format!("{:X}", digest.finalize()) == asset.sha256, "model checksum mismatch");
    file.sync_all().await?;
    Ok(())
}
