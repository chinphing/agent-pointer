//! Per-`session_user_id` layout under the Pointer app data directory.

use std::path::PathBuf;

use crate::session_sandbox::ANONYMOUS_SEGMENT;
use crate::storage::sanitize_storage_dir_segment;

/// Directory name segment for one `session_user_id` (flat, cross-platform).
pub fn user_storage_segment(session_user_id: &str) -> String {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        ANONYMOUS_SEGMENT.to_string()
    } else {
        sanitize_storage_dir_segment(uid)
    }
}

/// Session user id persisted on a conversation.
///
/// `Ok("")` is a **real** answer: this conversation is anonymous. `Err` means the
/// conversation store is unavailable or the row cannot be read — callers must not
/// turn that into "anonymous", because that silently switches the user tree
/// (memory / media / stream routing) to the anonymous one.
pub fn session_user_id_for_conversation(conversation_id: &str) -> anyhow::Result<String> {
    crate::conversation_store::global_store()?.session_user_id(conversation_id)
}

/// 解析聊天媒体应落到哪个用户树。
///
/// `data:workspaces/...`、`home:...` 这类用户卷路径没有会话段，不能从路径
/// 本身推出归属；而 Web 请求的登录身份可能是管理员 / `local-admin`，不一定是
/// 会话 owner。优先按会话行里的 `session_user_id` 解析，查不到再回退请求身份。
pub fn media_actor_for_conversation(
    request_user_id: &str,
    conversation_id: Option<&str>,
) -> String {
    let request = request_user_id.trim();
    let Some(conversation_id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return request.to_string();
    };
    match session_user_id_for_conversation(conversation_id) {
        Ok(owner) => owner.trim().to_string(),
        Err(error) => {
            log::warn!(
                "media actor: conversation owner lookup failed conv={conversation_id}: {error:#}"
            );
            request.to_string()
        }
    }
}

pub fn memories_root_dir() -> anyhow::Result<PathBuf> {
    Ok(crate::storage::pointer_home_dir()?.join("memories"))
}

pub fn memories_dir_for(session_user_id: &str) -> anyhow::Result<PathBuf> {
    crate::user_data_paths::memories_host_dir(session_user_id, "")
}

/// Persist platform `session_user_id` on a conversation before attachment save or chat.
pub fn ensure_conversation_session_user(
    conversation_id: &str,
    session_user_id: &str,
) -> anyhow::Result<()> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        anyhow::bail!("请先登录 Pointer 账户");
    }
    crate::conversation_store::global_store()?
        .ensure_session_user_id(conversation_id, uid)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「查不到」必须报错，不能被当成匿名用户（`Ok("")`）。
    #[test]
    fn session_user_id_lookup_reports_unavailable_store_instead_of_anonymous() {
        let _unavailable = crate::conversation_store::TestStoreUnavailable::set();
        let error = session_user_id_for_conversation("conv-store-unavailable")
            .expect_err("unavailable store must be an error, not an anonymous empty id");
        assert!(
            format!("{error:#}").contains("global store 不可用"),
            "unexpected error: {error:#}"
        );
    }

    /// 会话确实是匿名时，`Ok("")` 仍是正常路径。
    #[test]
    fn session_user_id_lookup_keeps_anonymous_as_ok() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let uid = session_user_id_for_conversation("conv-anonymous-is-normal")
            .expect("an anonymous conversation is `Ok(\"\")`, not an error");
        assert_eq!(uid, "");
    }

    #[test]
    fn anonymous_user_uses_anonymous_segment() {
        assert_eq!(user_storage_segment(""), ANONYMOUS_SEGMENT);
        assert_eq!(user_storage_segment("   "), ANONYMOUS_SEGMENT);
    }

    #[test]
    fn im_user_id_is_flat_segment() {
        let seg = user_storage_segment("user@im.wechat");
        assert!(!seg.contains('/'));
        assert!(!seg.contains(':'));
    }
}
