//! Compatibility wrappers for attachment lookup.
//!
//! The lookup logic lives in [`crate::media::manager::AttachmentManager`]; these
//! free functions keep the historical signatures for existing callers and
//! tests. New code should call the manager directly.

use crate::media::manager::{media_ref_rel, AttachmentManager};
use crate::models::MediaAttachment;
use anyhow::Result;

/// Find the most recent user attachment matching a manifest `ref`.
pub fn find_attachment_by_media_ref(
    conversation_id: &str,
    media_ref: &str,
) -> Result<Option<MediaAttachment>> {
    if media_ref_rel(media_ref).is_empty() {
        return Ok(None);
    }
    AttachmentManager::new()?.find_by_media_ref(conversation_id, media_ref)
}

/// 按 `attachmentId` 找附件（委托 [`AttachmentManager::find_by_id`]）。
pub fn find_attachment_by_id(
    conversation_id: &str,
    attachment_id: &str,
) -> Result<Option<MediaAttachment>> {
    let id = attachment_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    AttachmentManager::new()?.find_by_id(conversation_id, id)
}

/// Most recent user-message attachments for a conversation (message JSON).
pub fn conversation_user_attachments(conversation_id: &str) -> Result<Vec<MediaAttachment>> {
    AttachmentManager::new()?.recent_user_attachments(conversation_id, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ask 卡片上传的文件没有 `attachments` 条目；按短 id 必须还能解析到磁盘上那份。
    #[test]
    fn finds_a_file_that_never_entered_a_message() {
        let _data = crate::test_support::isolate_app_data_dir();
        let src_dir = std::env::temp_dir().join(format!("ask-att-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("ticket.pdf");
        std::fs::write(&src, b"hello").unwrap();

        let rel =
            crate::media::store::save_attachment_from_path("conv-lookup-files", &src, "ticket.pdf")
                .expect("附件落盘");
        let short_id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
            .expect("文件名带短 id");

        let found = find_attachment_by_id("conv-lookup-files", &short_id)
            .unwrap()
            .expect("消息里没有，也要能从附件目录找到");
        assert_eq!(found.file_name, "ticket.pdf");
        assert_eq!(found.size_bytes, 5);
        assert_eq!(found.storage_rel_path.as_deref(), Some(rel.as_str()));
        assert!(found.local_abs_path.is_some());

        let _ = std::fs::remove_dir_all(&src_dir);
    }

    /// New id-bucket layout: `pointer-media://data:attachments/{bucket}/{id}_name`
    /// resolves through the attachments table (and not from another conversation).
    #[test]
    fn media_ref_resolves_new_layout_through_table() {
        let _data = crate::test_support::isolate_app_data_dir();
        let rel = crate::media::save_attachment_bytes("conv-lookup-ref", "ignored", b"hello", "ticket.pdf")
            .expect("save attachment");
        let short_id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
            .expect("文件名带短 id");
        assert!(rel.starts_with(&format!("data:attachments/{}/", &short_id[..4])));

        let ref_uri = format!("pointer-media://{rel}");
        let found = find_attachment_by_media_ref("conv-lookup-ref", &ref_uri)
            .unwrap()
            .expect("media ref resolves");
        assert_eq!(found.id, short_id);
        assert_eq!(found.file_name, "ticket.pdf");
        assert_eq!(found.storage_rel_path.as_deref(), Some(rel.as_str()));
        assert!(found.local_abs_path.is_some());

        // Same id from another conversation is not visible.
        assert!(find_attachment_by_media_ref("conv-lookup-ref-other", &ref_uri)
            .unwrap()
            .is_none());
        assert!(find_attachment_by_id("conv-lookup-ref-other", &short_id)
            .unwrap()
            .is_none());

        // Bare display name matches the table row (not present in message JSON).
        let by_name = find_attachment_by_media_ref("conv-lookup-ref", "ticket.pdf")
            .unwrap()
            .expect("bare name resolves from table");
        assert_eq!(by_name.id, short_id);
        assert!(find_attachment_by_media_ref("conv-lookup-ref-other", "ticket.pdf")
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_unknown_id_is_still_none() {
        let _data = crate::test_support::isolate_app_data_dir();
        assert!(
            find_attachment_by_id("conv-lookup-files", "ffffffffffff")
                .unwrap()
                .is_none()
        );
    }

    /// 目录里没有、消息里也没有：明确返回 None，不 panic。
    #[test]
    fn rejects_non_hex_ids_without_touching_the_disk() {
        let _data = crate::test_support::isolate_app_data_dir();
        assert!(find_attachment_by_id("conv-lookup-files", "../etc/passwd")
            .unwrap()
            .is_none());
    }
}
