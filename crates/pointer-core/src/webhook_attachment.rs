//! Webhook multipart upload and attachment reference validation.

use anyhow::{anyhow, Result};
use base64::Engine;
use serde::Serialize;

use crate::media::layout::parse_storage_rel;
use crate::media::reply_attachments::{infer_attachment_kind, infer_attachment_mime};
use crate::media::store::{
    media_abs_path_unscoped, save_attachment_bytes_with_source,
    short_attachment_id_from_sandbox_rel, SESSION_SANDBOXES_PREFIX,
};
use crate::models::MediaAttachment;
use crate::storage::sanitize_storage_dir_segment;

/// Max upload size for `POST /api/webhooks/:src/upload` (aligned with IM inbound).
pub const MAX_WEBHOOK_UPLOAD_BYTES: usize = 30 * 1024 * 1024;

/// Max decoded size for inline `contentBase64` on webhook JSON bodies.
pub const MAX_WEBHOOK_INLINE_BASE64_BYTES: usize = 6 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookUploadResponse {
    pub attachment_id: String,
    pub storage_rel_path: String,
    pub kind: String,
    pub mime_type: String,
    pub file_name: String,
    pub size_bytes: u64,
}

/// Persist one webhook upload under `conversation-media/{conversationId}/`.
pub fn save_webhook_upload(
    conversation_id: &str,
    file_name: &str,
    mime_hint: Option<&str>,
    bytes: &[u8],
) -> Result<WebhookUploadResponse> {
    if bytes.is_empty() {
        anyhow::bail!("empty file");
    }
    if bytes.len() > MAX_WEBHOOK_UPLOAD_BYTES {
        anyhow::bail!("file too large (max {} bytes)", MAX_WEBHOOK_UPLOAD_BYTES);
    }
    let file_name = file_name.trim();
    if file_name.is_empty() {
        anyhow::bail!("fileName required");
    }
    let kind = infer_attachment_kind(file_name);
    let mime_type = infer_attachment_mime(file_name, mime_hint);
    let storage_rel_path =
        save_attachment_bytes_with_source(conversation_id, bytes, file_name, "webhook")?;
    let attachment_id = short_attachment_id_from_sandbox_rel(&storage_rel_path)
        .ok_or_else(|| anyhow!("saved webhook attachment has no short ID"))?;
    log::info!(
        "webhook upload: saved {} ({} bytes) -> {}",
        file_name,
        bytes.len(),
        storage_rel_path
    );
    Ok(WebhookUploadResponse {
        attachment_id,
        storage_rel_path,
        kind,
        mime_type,
        file_name: file_name.to_string(),
        size_bytes: bytes.len() as u64,
    })
}

/// Ensure webhook JSON `attachments` reference only this conversation's stored files.
pub fn validate_webhook_attachments(
    conversation_id: &str,
    attachments: &[MediaAttachment],
) -> Result<()> {
    for att in attachments {
        if let Some(raw) = att
            .content_base64
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .map_err(|e| anyhow!("attachment {} invalid base64: {e}", att.file_name))?;
            if bytes.is_empty() {
                anyhow::bail!("attachment {} empty base64 payload", att.file_name);
            }
            if bytes.len() > MAX_WEBHOOK_INLINE_BASE64_BYTES {
                anyhow::bail!(
                    "attachment {} too large for inline base64 (max {} bytes); use upload endpoint",
                    att.file_name,
                    MAX_WEBHOOK_INLINE_BASE64_BYTES
                );
            }
            continue;
        }
        if att
            .remote_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let rel = att
            .storage_rel_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "attachment {} requires storageRelPath, contentBase64, or remoteUrl",
                    att.file_name
                )
            })?;
        validate_storage_rel_for_conversation(conversation_id, rel)?;
        // webhook 入站没有会话身份；归属已由上面按 conversation 校验过，
        // 这里显式走「不再校验用户」的解析，而不是靠媒体守卫静默放行。
        let path = media_abs_path_unscoped(rel)?;
        // 存在性问宿主环境：`local_abs_path` 口径的路径在宿主上（会话环境只挂该用户两棵树）。
        if !crate::media::store::is_file_in(crate::env::process_io().as_ref(), &path) {
            anyhow::bail!(
                "attachment file not found: {} (upload first via POST /api/webhooks/:src/upload)",
                att.file_name
            );
        }
    }
    Ok(())
}

fn validate_storage_rel_for_conversation(conversation_id: &str, rel: &str) -> Result<()> {
    let rel = rel.trim().trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") {
        anyhow::bail!("invalid storageRelPath");
    }
    if rel.starts_with(SESSION_SANDBOXES_PREFIX) {
        if short_attachment_id_from_sandbox_rel(rel).is_some() {
            return Ok(());
        }
        anyhow::bail!("invalid sandbox attachment storageRelPath");
    }
    let conv = sanitize_storage_dir_segment(conversation_id.trim());
    if conv.is_empty() {
        anyhow::bail!("invalid conversationId");
    }
    // New id-bucket layout (`data:attachments/{id[..4]}/{id}_{name}`): the second
    // segment is an id prefix, so ownership comes from the attachments row.
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(rel) {
        if let Some(id) = crate::media::layout::bucketed_attachment_id_from_user_rel(&stored) {
            let manager = crate::media::manager::AttachmentManager::new()?;
            let record = manager
                .get(&id)?
                .ok_or_else(|| anyhow!("unknown attachment id `{id}`"))?;
            let scope = crate::media::scope::MediaScope::for_conversation(conversation_id)?;
            if !crate::media::manager::record_visible_to_scope(&record, &scope) {
                anyhow::bail!(
                    "storageRelPath must be under this webhook conversation (attachment `{id}` belongs to another owner)"
                );
            }
            return Ok(());
        }
    }
    let parsed = parse_storage_rel(rel)?;
    if parsed.conversation_segment != conv {
        anyhow::bail!(
            "storageRelPath must be under this webhook conversation (expected segment `{conv}`, got `{}`; pass upload response `conversationId` on trigger)",
            parsed.conversation_segment
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn rejects_foreign_storage_rel_path() {
        let err = validate_webhook_attachments(
            "webhook:ci:20260629",
            &[MediaAttachment {
                id: "a1".into(),
                kind: "file".into(),
                mime_type: "application/octet-stream".into(),
                file_name: "x.bin".into(),
                size_bytes: 0,
                storage_rel_path: Some("other_conv/a1_x.bin".into()),
                content_base64: None,
                derived_text: None,
                local_abs_path: None,
                remote_url: None,
                oss_object_key: None,
            }],
        )
        .unwrap_err();
        assert!(err.to_string().contains("under this webhook conversation"));
    }

    #[test]
    fn rejects_foreign_storage_rel_path_new_layout() {
        let err = validate_webhook_attachments(
            "webhook:ci:20260707",
            &[MediaAttachment {
                id: "a1".into(),
                kind: "file".into(),
                mime_type: "application/octet-stream".into(),
                file_name: "x.bin".into(),
                size_bytes: 0,
                storage_rel_path: Some("_anonymous/other_conv/a1_x.bin".into()),
                content_base64: None,
                derived_text: None,
                local_abs_path: None,
                remote_url: None,
                oss_object_key: None,
            }],
        )
        .unwrap_err();
        assert!(err.to_string().contains("under this webhook conversation"));
    }

    /// webhook 入站附件落盘走**用户卷环境**：字节落在 `env.data_root()` 下，
    /// 用同一个环境能原样读回来（容器档位下 `~/.pointer` 就是这棵目录的挂载源）。
    #[test]
    fn webhook_upload_lands_in_the_user_volume_env() {
        let _data_dir_guard = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());

        let conv = format!("webhook_env_{}", Uuid::new_v4());
        let saved =
            save_webhook_upload(&conv, "note.txt", Some("text/plain"), b"via-env").expect("save");

        // 落盘坐标由环境给：新布局 `data_root()/attachments/{id[..4]}/{id}_{name}`，
        // 与 rel 的编码一致（第二段是 id 前缀，不是会话 id）。
        let env = crate::env::session_env::user_host_view_env_for("", &conv)
            .expect("user volume env");
        let bucket = &saved.attachment_id[..4];
        let file_name = saved
            .storage_rel_path
            .rsplit('/')
            .next()
            .expect("stored file name");
        assert_eq!(
            saved.storage_rel_path,
            format!("data:attachments/{bucket}/{file_name}")
        );
        let file = env
            .data_root()
            .join("attachments")
            .join(bucket)
            .join(file_name);
        assert_eq!(
            env.read_file(&file).expect("read via env"),
            b"via-env",
            "webhook 落盘必须在用户卷环境里读得到: {}",
            file.display()
        );

        // 归属判定落在同一棵卷上（`resolve_user_rel_host` 也走环境）。
        validate_webhook_attachments(
            &conv,
            &[MediaAttachment {
                id: saved.attachment_id.clone(),
                kind: saved.kind.clone(),
                mime_type: saved.mime_type.clone(),
                file_name: saved.file_name.clone(),
                size_bytes: saved.size_bytes,
                storage_rel_path: Some(saved.storage_rel_path.clone()),
                content_base64: None,
                derived_text: None,
                local_abs_path: None,
                remote_url: None,
                oss_object_key: None,
            }],
        )
        .expect("validate via env");

        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn save_and_validate_roundtrip() {
        // `app_data_dir()` is process-global and other tests swap it mid-run, so hold
        // the data-dir lock and install our own root: the sandbox path and the
        // app-data prefix have to come from the same directory inside one test,
        // otherwise the storage rel path lands "outside app data".
        let _data_dir_guard = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());

        let conv = format!("webhook_test_{}", Uuid::new_v4());
        let saved = save_webhook_upload(&conv, "note.txt", Some("text/plain"), b"hello").unwrap();
        assert_eq!(saved.kind, "document");
        validate_webhook_attachments(
            &conv,
            &[MediaAttachment {
                id: saved.attachment_id.clone(),
                kind: saved.kind.clone(),
                mime_type: saved.mime_type.clone(),
                file_name: saved.file_name.clone(),
                size_bytes: saved.size_bytes,
                storage_rel_path: Some(saved.storage_rel_path.clone()),
                content_base64: None,
                derived_text: None,
                local_abs_path: None,
                remote_url: None,
                oss_object_key: None,
            }],
        )
        .unwrap();
        let abs = media_abs_path_unscoped(&saved.storage_rel_path).unwrap();
        assert!(abs.is_file());
        assert!(
            saved.storage_rel_path.starts_with("data:attachments/"),
            "expected user data attachment rel, got {}",
            saved.storage_rel_path
        );

        // Clear before the temp dir drops: a leftover path breaks unrelated tests.
        crate::storage::clear_test_app_data_dir();
    }
}
