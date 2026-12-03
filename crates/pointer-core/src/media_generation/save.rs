//! Persist generated media under app data and return local paths for delivery.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

use crate::media::store::{media_abs_path_unscoped, save_attachment_bytes};

pub struct SavedGeneratedFile {
    pub rel: String,
    pub path: PathBuf,
}

pub fn save_generated_bytes(
    conversation_id: &str,
    bytes: &[u8],
    file_name: &str,
) -> Result<SavedGeneratedFile> {
    let rel = save_attachment_bytes(conversation_id, "generated", bytes, file_name)?;
    // 刚写入的产物：归属由 rel 自带的会话段决定，不需要（也不应该）读线程身份。
    let path = media_abs_path_unscoped(&rel)?;
    log::info!("generated media saved conversation={conversation_id} rel={rel}");
    Ok(SavedGeneratedFile { rel, path })
}

pub async fn download_url_to_file(client: &reqwest::Client, url: &str, dest: &Path) -> Result<()> {
    let resp = client
        .get(url)
        .send()
        .await
        .context("download generated media")?;
    if !resp.status().is_success() {
        anyhow::bail!("download failed HTTP {}", resp.status());
    }
    let bytes = resp.bytes().await.context("read download body")?;
    fs::write(dest, &bytes).with_context(|| format!("write {}", dest.display()))?;
    Ok(())
}
