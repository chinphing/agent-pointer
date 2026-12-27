//! Persist generated media under app data and return local paths for delivery.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::media::store::{media_abs_path_unscoped, save_attachment_bytes_with_source};

pub struct SavedGeneratedFile {
    pub rel: String,
    pub path: PathBuf,
}

pub fn save_generated_bytes(
    conversation_id: &str,
    bytes: &[u8],
    file_name: &str,
) -> Result<SavedGeneratedFile> {
    let rel = save_attachment_bytes_with_source(conversation_id, bytes, file_name, "generated")?;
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
    // 落盘走宿主环境：`dest` 是用户卷的**宿主**路径（`save_generated_bytes` 给的），
    // 沙箱档位下容器里的 `~/.pointer` 就是这棵目录的挂载源。
    crate::env::process_io()
        .write_file(dest, &bytes)
        .with_context(|| format!("write {}", dest.display()))?;
    Ok(())
}
