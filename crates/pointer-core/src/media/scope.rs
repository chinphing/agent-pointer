//! Attachment ownership scope: who owns an attachment and which user volume
//! tree its bytes live in.
//!
//! - [`MediaScope::User`]: logged-in session user (`conversations.session_user_id`
//!   non-empty). Volume root is the per-user tree (`users/<key>/…` or the host
//!   home in the local tier).
//! - [`MediaScope::Anonymous`]: no login — the tree is keyed by conversation
//!   (`users/anon/{conversation_id}`).

use std::sync::Arc;

use anyhow::{bail, Result};

use crate::env::session_env::{user_env, user_host_view_env_for, EnvUse};
use crate::env::Environment;
use crate::user_storage::session_user_id_for_conversation;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaScope {
    User {
        session_user_id: String,
        conversation_id: String,
    },
    Anonymous {
        conversation_id: String,
    },
}

impl MediaScope {
    /// Resolve the scope for a conversation via `conversations.session_user_id`.
    pub fn for_conversation(conversation_id: &str) -> Result<Self> {
        let conv = conversation_id.trim();
        if conv.is_empty() {
            bail!("attachments require a conversation id");
        }
        let uid = session_user_id_for_conversation(conv)?;
        Self::for_owner(&uid, conv)
    }

    /// Build a scope from a known owner. Empty `session_user_id` means
    /// anonymous, which requires a conversation id.
    pub fn for_owner(session_user_id: &str, conversation_id: &str) -> Result<Self> {
        let uid = session_user_id.trim();
        let conv = conversation_id.trim();
        if uid.is_empty() {
            if conv.is_empty() {
                bail!("anonymous attachments require a conversation id");
            }
            return Ok(Self::Anonymous {
                conversation_id: conv.to_string(),
            });
        }
        Ok(Self::User {
            session_user_id: uid.to_string(),
            conversation_id: conv.to_string(),
        })
    }

    pub fn owner_user_id(&self) -> &str {
        match self {
            Self::User { session_user_id, .. } => session_user_id,
            Self::Anonymous { .. } => "",
        }
    }

    pub fn owner_conversation_id(&self) -> &str {
        match self {
            Self::User { conversation_id, .. } | Self::Anonymous { conversation_id } => {
                conversation_id
            }
        }
    }

    /// Host-view env for the owner's two trees (`home_root` / `data_root` are
    /// host paths). Used to read / resolve / delete attachment files.
    pub fn host_env(&self) -> Result<Arc<dyn Environment>> {
        let uid = self.owner_user_id();
        let conv = self.owner_conversation_id();
        if uid.is_empty() && conv.is_empty() {
            bail!("媒体路径缺少当前用户");
        }
        // 与 `media::store::user_volume_env` 相同：tier-aware 的宿主两棵树，
        // local 档位是宿主那一套，其余档位是 `users/<uid>/{home,data}`。
        let home = crate::user_data_paths::user_home_host_root(uid, conv)?;
        let data = crate::user_data_paths::user_data_host_root(uid, conv)?;
        let workspace = data.join("workspaces");
        Ok(Arc::new(crate::env::LocalEnv::for_user(
            home, data, workspace,
        )))
    }

    /// Write env used by the legacy `save_attachment_*` wrappers: the session's
    /// volume view for a user, or the anonymous conversation host view.
    pub fn write_env(&self) -> Result<Arc<dyn Environment>> {
        match self {
            Self::User {
                session_user_id, ..
            } => user_env(session_user_id, EnvUse::Volume),
            Self::Anonymous { conversation_id } => user_host_view_env_for("", conversation_id),
        }
    }
}

/// Owner user id of an attachment id (from the global `attachments` table).
pub fn attachment_owner_user_id(id: &str) -> Result<String> {
    let record = crate::media::manager::load_attachment_record(id)?
        .ok_or_else(|| anyhow::anyhow!("attachment {id} not found"))?;
    Ok(record.owner_user_id)
}

/// Owner identity segment (`user_storage_segment`) for a bucketed attachment id.
pub fn owner_segment_for_attachment_id(id: &str) -> Result<String> {
    Ok(crate::user_storage::user_storage_segment(
        &attachment_owner_user_id(id)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_resolves_owner_from_arguments() {
        let anon = MediaScope::for_owner("", "conv-a").unwrap();
        assert_eq!(anon.owner_user_id(), "");
        assert_eq!(anon.owner_conversation_id(), "conv-a");

        let user = MediaScope::for_owner("portal:u1", "conv-a").unwrap();
        assert_eq!(user.owner_user_id(), "portal:u1");
        assert_eq!(user.owner_conversation_id(), "conv-a");

        assert!(MediaScope::for_owner("", "").is_err());
        assert!(MediaScope::for_conversation("   ").is_err());
    }
}
