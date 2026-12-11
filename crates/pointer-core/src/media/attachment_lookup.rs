//! Resolve persisted attachment metadata by `pointer-media://` ref.

use crate::media::path_hint::MEDIA_URI_SCHEME;
use crate::models::MediaAttachment;
use anyhow::Result;

fn rel_from_media_ref(raw: &str) -> &str {
    raw.trim()
        .strip_prefix(MEDIA_URI_SCHEME)
        .unwrap_or(raw.trim())
        .trim_start_matches('/')
}

/// Find the most recent user attachment matching a manifest `ref`.
pub fn find_attachment_by_media_ref(
    conversation_id: &str,
    media_ref: &str,
) -> Result<Option<MediaAttachment>> {
    let rel = rel_from_media_ref(media_ref);
    if rel.is_empty() {
        return Ok(None);
    }
    let tail_id = rel.rsplit('/').next().unwrap_or(rel);
    find_attachment(conversation_id, rel, tail_id, |att| {
        att.storage_rel_path
            .as_deref()
            .is_some_and(|p| p.trim() == rel)
            || att.id == tail_id
            || att
                .storage_rel_path
                .as_deref()
                .is_some_and(|p| p.rsplit('/').next() == Some(tail_id))
            || att.file_name.eq_ignore_ascii_case(tail_id)
            || storage_basename_matches_id_prefix(att, tail_id)
            || tail_id
                .strip_prefix(&format!("{}_", att.id))
                .is_some_and(|rest| !rest.is_empty())
    })
}

/// `482af79dec0f_sample-envd.pdf` 匹配裸文件名 `sample-envd.pdf` 或完整 basename。
fn storage_basename_matches_id_prefix(att: &MediaAttachment, needle: &str) -> bool {
    let Some(base) = att
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(|p| p.rsplit('/').next())
    else {
        return false;
    };
    if base.eq_ignore_ascii_case(needle) {
        return true;
    }
    let prefix = format!("{}_", att.id);
    base.strip_prefix(&prefix)
        .is_some_and(|rest| rest.eq_ignore_ascii_case(needle))
}

/// 按 `attachmentId` 找附件。
///
/// 先查消息里的附件记录（那里有 `derivedText` 等完整元数据）；查不到就按短 id
/// 扫会话附件目录——ask 卡片上传的文件没有 `attachments` 条目，只有磁盘上的
/// `<id>_<原名>`，文件名前缀就是索引。
pub fn find_attachment_by_id(
    conversation_id: &str,
    attachment_id: &str,
) -> Result<Option<MediaAttachment>> {
    let id = attachment_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    if let Some(att) = find_attachment(conversation_id, id, "", |att| att.id == id)? {
        return Ok(Some(att));
    }
    crate::media::store::find_stored_attachment_in_conversation(conversation_id, id)
}

pub fn conversation_user_attachments(conversation_id: &str) -> Result<Vec<MediaAttachment>> {
    let store = crate::conversation_store::global_store()?;
    store.load_recent_user_attachments(conversation_id, 3)
}

fn find_attachment(
    conversation_id: &str,
    needle: &str,
    alt_needle: &str,
    matches: impl Fn(&MediaAttachment) -> bool,
) -> Result<Option<MediaAttachment>> {
    let store = crate::conversation_store::global_store()?;
    store.find_user_attachment(conversation_id, needle, alt_needle, matches)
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
