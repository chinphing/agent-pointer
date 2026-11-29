//! Legacy session sandbox directories under `{app_data}/session-sandboxes/`.
//!
//! **Not a workspace source any more.** The default workspace (when the user did
//! not pick a project folder) is the identity's `data/workspaces/default` — see
//! [`crate::user_data_paths::default_session_workspace`]. This module is kept so
//! historical paths can still be recognised:
//!
//! - `{session-sandboxes}/{session_user_id}/` when `session_user_id` is non-empty
//! - `{session-sandboxes}/_anonymous/{conversation_id}/` when it is empty
//!
//! A conversation or sub-agent setting that still points here falls back to the
//! default workspace instead of recreating the old tree. Legacy
//! `{session-sandboxes}/{conversation_id}/` paths are removed on conversation
//! delete only.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const SANDBOXES_DIR: &str = "session-sandboxes";
pub const ANONYMOUS_SEGMENT: &str = "_anonymous";

pub struct SessionSandbox;

impl SessionSandbox {
    pub(crate) fn sandboxes_base() -> Result<PathBuf> {
        Ok(crate::storage::app_data_dir()?.join(SANDBOXES_DIR))
    }

    /// Legacy per-conversation path — cleanup only; do not use for new runs.
    pub fn legacy_conversation_path(conversation_id: &str) -> Result<PathBuf> {
        let base = Self::sandboxes_base()?;
        let cid = crate::storage::sanitize_storage_dir_segment(conversation_id);
        Ok(base.join(cid))
    }

    /// Legacy per-user sandbox path for a run (may not exist yet).
    ///
    /// Kept for recognising historical conversation / delegation workspaces;
    /// new default workspaces come from
    /// [`crate::user_data_paths::default_session_workspace`].
    pub fn default_path(conversation_id: &str, session_user_id: &str) -> Result<PathBuf> {
        let base = Self::sandboxes_base()?;
        let uid = session_user_id.trim();
        if uid.is_empty() {
            let cid = crate::storage::sanitize_storage_dir_segment(conversation_id);
            Ok(base.join(ANONYMOUS_SEGMENT).join(cid))
        } else {
            Ok(base.join(crate::storage::sanitize_storage_dir_segment(uid)))
        }
    }

    /// Create the legacy sandbox directory when needed (legacy callers only).
    pub fn ensure_default(conversation_id: &str, session_user_id: &str) -> Result<PathBuf> {
        let path = Self::default_path(conversation_id, session_user_id)?;
        if !path.exists() {
            std::fs::create_dir_all(&path)
                .with_context(|| format!("Failed to create session sandbox: {}", path.display()))?;
        }
        Ok(path)
    }

    /// Whether `path` is the default sandbox for this conversation / user (may not exist).
    pub fn is_default_sandbox_path(
        conversation_id: &str,
        session_user_id: &str,
        path: &Path,
    ) -> Result<bool> {
        let expected = Self::default_path(conversation_id, session_user_id)?;
        let legacy = Self::legacy_conversation_path(conversation_id)?;
        Ok(path == expected || path == legacy)
    }

    /// Whether `path` is under `{app_data}/session-sandboxes/`.
    ///
    /// Directories need not exist yet — used before first sandbox creation on a new install.
    pub fn is_sandbox(path: &Path) -> Result<bool> {
        let base = Self::sandboxes_base()?;
        if !path.is_absolute() {
            return Ok(false);
        }
        if path.starts_with(&base) {
            return Ok(true);
        }
        match (base.canonicalize(), path.canonicalize()) {
            (Ok(base_c), Ok(path_c)) => Ok(path_c.starts_with(&base_c)),
            _ => Ok(false),
        }
    }

    /// Remove per-conversation dirs on delete. Does **not** remove a shared user sandbox.
    pub fn cleanup_for_conversation(conversation_id: &str) -> Result<()> {
        for path in [
            Self::legacy_conversation_path(conversation_id)?,
            Self::default_path(conversation_id, "")?,
        ] {
            if path.exists() {
                std::fs::remove_dir_all(&path).with_context(|| {
                    format!("Failed to remove session sandbox: {}", path.display())
                })?;
            }
        }
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_uses_session_user_id() {
        let path = SessionSandbox::default_path("conv_a", "user-42").unwrap();
        let s = path.display().to_string();
        assert!(s.contains("session-sandboxes"));
        assert!(s.contains("user-42"));
        assert!(!s.contains("conv_a"));
    }

    #[test]
    fn default_path_anonymous_uses_conversation_id() {
        let path = SessionSandbox::default_path("conv_a", "").unwrap();
        let s = path.display().to_string();
        assert!(s.contains("_anonymous"));
        assert!(s.contains("conv_a"));
    }

    #[test]
    fn sanitize_im_session_user_id_is_flat() {
        let id = "wecom:group:chat1";
        let safe = crate::storage::sanitize_storage_dir_segment(id);
        assert!(!safe.contains(':'));
        let path = SessionSandbox::default_path("conv_x", id).unwrap();
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some(safe.as_str())
        );
    }

    #[test]
    fn is_sandbox_true_for_nonexistent_default_path() {
        let user_id = format!("test-user-{}", uuid::Uuid::new_v4());
        let path = SessionSandbox::default_path("conv_new", &user_id).unwrap();
        assert!(!path.exists());
        assert!(SessionSandbox::is_sandbox(&path).unwrap());
    }

    #[test]
    fn is_sandbox_returns_false_for_random_path() {
        let path = Path::new("/tmp");
        let result = SessionSandbox::is_sandbox(path).unwrap_or(false);
        assert!(!result);
    }
}
