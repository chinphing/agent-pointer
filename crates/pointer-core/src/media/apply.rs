//! Persist user message attachments before the LLM round (no auto understanding).

use crate::media::filename::normalize_inbound_filename;
use crate::media::store::{
    read_media_bytes, save_attachment_bytes, short_attachment_id_from_sandbox_rel,
};
use crate::models::{ChatMessage, MediaAttachment, ModelSettings, Role};
use anyhow::{Context, Result};
use base64::Engine;

pub const INLINE_IMAGE_MAX_BYTES: usize = 1024 * 1024;
pub const HARD_IMAGE_MAX_BYTES: usize = 6 * 1024 * 1024;

fn load_attachment_bytes(att: &MediaAttachment) -> Result<Vec<u8>> {
    if let Some(raw) = att
        .content_base64
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .context("decode attachment base64");
    }
    if let Some(rel) = att
        .storage_rel_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return read_media_bytes(rel);
    }
    anyhow::bail!(
        "attachment {} has no content_base64 or storage_rel_path",
        att.file_name
    );
}

/// Stat the host file behind `storage_rel_path` using the same host resolution
/// as `local_abs_path` (`media_abs_path_unscoped` + `process_io`). `None` when
/// the path is invalid or the file is missing.
fn stat_storage_rel_path(rel: &str) -> Option<u64> {
    let io = crate::env::process_io();
    let path = crate::media::store::media_abs_path_unscoped(rel).ok()?;
    if !crate::media::store::is_file_in(io.as_ref(), &path) {
        return None;
    }
    io.metadata(&path).ok().map(|meta| meta.len)
}

/// Save wire bytes to conversation-media; do not mutate message content.
fn process_attachment_persist_only(conversation_id: &str, att: &mut MediaAttachment) -> Result<()> {
    let rel = att
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // 快路径：storageRelPath 非空且宿主文件可 stat（cron 任务附件等已落盘复用）
    // → 跳过 load_attachment_bytes 的整份字节读取，只补 id / 大小 / 文件名。
    let stored_len = rel.as_deref().and_then(stat_storage_rel_path);
    let size_bytes = match (rel, stored_len) {
        (Some(_), Some(len)) => len,
        (rel, _) => {
            let bytes = load_attachment_bytes(att)?;
            if rel.is_none() {
                let saved =
                    save_attachment_bytes(conversation_id, &att.id, &bytes, &att.file_name)?;
                att.storage_rel_path = Some(saved);
            }
            bytes.len() as u64
        }
    };
    if let Some(short_id) = att
        .storage_rel_path
        .as_deref()
        .and_then(short_attachment_id_from_sandbox_rel)
    {
        att.id = short_id;
    } else if att
        .storage_rel_path
        .as_deref()
        .is_some_and(|rel| rel.starts_with(crate::media::store::SESSION_SANDBOXES_PREFIX))
    {
        log::warn!(
            "media: sandbox attachment has no recognizable short ID: {}",
            att.storage_rel_path.as_deref().unwrap_or_default()
        );
    }
    att.content_base64 = None;
    att.size_bytes = size_bytes;
    att.file_name = normalize_inbound_filename(&att.file_name);
    Ok(())
}

fn attachment_has_remote_url(att: &MediaAttachment) -> bool {
    att.remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
}

/// Persist wire attachments and write `MEDIA:…?attachmentId=` into user `content`
/// so model I/O matches persisted text (no separate API attachment manifest).
pub async fn apply_media_to_history(
    history: &mut [ChatMessage],
    _settings: &ModelSettings,
    _run_id: &str,
    conversation_id: &str,
    _api_key: &str,
    _cancel: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    // `local_abs_path` 是**宿主**位置（服务端拿它读字节）：存在性问宿主环境。
    let io = crate::env::process_io();
    for msg in history.iter_mut() {
        if !matches!(msg.role, Role::User) {
            continue;
        }
        let Some(mut attachments) = msg.attachments.take() else {
            continue;
        };
        if attachments.is_empty() {
            continue;
        }

        for att in attachments.iter_mut() {
            let is_oss_video = att.kind == "video" && attachment_has_remote_url(att);
            if is_oss_video {
                att.content_base64 = None;
                if let Some(rel) = att
                    .storage_rel_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    // 该附件属于本条消息（rel 自带会话段），不读线程身份。
                    match crate::media::store::media_abs_path_unscoped(rel) {
                        Ok(path) if crate::media::store::is_file_in(io.as_ref(), &path) => {
                            att.local_abs_path = Some(path.display().to_string());
                        }
                        Ok(path) => {
                            log::warn!(
                                "media: OSS video {} local backup missing at {} ({})",
                                att.file_name,
                                rel,
                                path.display()
                            );
                            att.storage_rel_path = None;
                        }
                        Err(e) => {
                            log::warn!(
                                "media: OSS video {} invalid storage_rel_path {rel}: {e:#}",
                                att.file_name
                            );
                            att.storage_rel_path = None;
                        }
                    }
                }
                att.file_name = normalize_inbound_filename(&att.file_name);
                continue;
            }
            if let Err(e) = process_attachment_persist_only(conversation_id, att) {
                log::warn!(
                    "media: persist attachment {} failed: {:#}",
                    att.file_name,
                    e
                );
            } else if let Some(rel) = att
                .storage_rel_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                // Host location for server IO. The model marker is built from
                // the storage key and the current session root, not this path.
                if let Ok(path) = crate::media::store::media_abs_path_unscoped(rel) {
                    if crate::media::store::is_file_in(io.as_ref(), &path) {
                        att.local_abs_path = Some(path.display().to_string());
                    }
                }
            }
        }

        let env = crate::env::session_env::env_for_conversation(conversation_id);
        msg.content = crate::media::ensure_user_content_media_markers(
            &msg.content,
            &attachments,
            env.as_deref(),
        );
        msg.attachments = Some(attachments);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::isolate_app_data_dir;

    fn stored_attachment(conv: &str, name: &str, bytes: &[u8]) -> MediaAttachment {
        let rel = crate::media::save_attachment_bytes(conv, "ignored", bytes, name).expect("save");
        MediaAttachment {
            id: "client-temp-id".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: name.into(),
            size_bytes: 0,
            storage_rel_path: Some(rel),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        }
    }

    /// Fast path: `storageRelPath` points at an existing host file → no byte
    /// read (no `contentBase64` needed); id / size / filename filled from file.
    #[test]
    fn persist_only_reuses_stored_file_without_reading_bytes() {
        let _data = isolate_app_data_dir();
        let conv = "cronjob-job-apply";
        let stored = stored_attachment(conv, "notes.txt", b"hello world");
        let mut att = stored.clone();
        att.id = "client-temp-id".into();
        // Garbage inline payload: if the byte path were taken, decoding would
        // fail — the fast path must never look at it.
        att.content_base64 = Some("!!!not-base64!!!".into());

        process_attachment_persist_only(conv, &mut att).expect("persist");

        assert_eq!(
            att.id,
            crate::media::store::short_attachment_id_from_sandbox_rel(
                stored.storage_rel_path.as_deref().unwrap()
            )
            .unwrap(),
            "id is derived from the stored rel"
        );
        assert_eq!(att.size_bytes, 11);
        assert!(att.content_base64.is_none());
        assert_eq!(att.storage_rel_path, stored.storage_rel_path);
        assert_eq!(att.file_name, "notes.txt");
    }

    /// Missing host file → fall back to the byte path (inline base64 → save).
    #[test]
    fn persist_only_falls_back_to_bytes_when_file_missing() {
        let _data = isolate_app_data_dir();
        let conv = "cronjob-job-apply-missing";
        let mut att = MediaAttachment {
            id: "deadbeef0001".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "inline.txt".into(),
            size_bytes: 0,
            storage_rel_path: Some("data:attachments/0000/deadbeef0001_gone.txt".into()),
            content_base64: Some(base64::engine::general_purpose::STANDARD.encode("abc")),
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        };

        process_attachment_persist_only(conv, &mut att).expect("persist");

        assert_eq!(att.size_bytes, 3);
        let rel = att.storage_rel_path.clone().expect("saved rel");
        assert!(rel.contains("data:attachments/"), "rel={rel}");
        assert_eq!(
            att.id,
            crate::media::store::short_attachment_id_from_sandbox_rel(&rel).unwrap()
        );
        assert!(att.content_base64.is_none());
    }

    /// A stale inline payload must not override the size of the file on disk.
    #[test]
    fn persist_only_prefers_stored_file_size_over_inline_base64() {
        let _data = isolate_app_data_dir();
        let conv = "cronjob-job-apply-stale";
        let stored = stored_attachment(conv, "stale.txt", b"0123456789");
        let mut att = stored.clone();
        att.content_base64 =
            Some(base64::engine::general_purpose::STANDARD.encode("short"));

        process_attachment_persist_only(conv, &mut att).expect("persist");

        assert_eq!(att.size_bytes, 10);
        assert!(att.content_base64.is_none());
    }
}
