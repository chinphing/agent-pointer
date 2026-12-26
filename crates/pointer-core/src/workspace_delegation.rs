//! Workspace resolution when a lead agent delegates to a sub-agent (especially **coder**).

use anyhow::{anyhow, Result};
use log::{info, warn};
use std::path::{Path, PathBuf};

use crate::models::ModelSettings;
use crate::session_sandbox::SessionSandbox;

/// Resolve workspace for a **`run_subagent`** call and write it to `settings.workspace_root`.
///
/// Priority: explicit tool arg → existing `settings.workspace_root` → identity
/// default workspace. Returns whether the resolved path is ephemeral scratch
/// space (legacy `session-sandboxes` tree or the default workspace).
pub fn ensure_subagent_workspace(
    conversation_id: &str,
    explicit_from_tool: Option<&str>,
    settings: &mut ModelSettings,
) -> Result<bool> {
    let (root, ephemeral) = resolve_subagent_workspace(
        conversation_id,
        explicit_from_tool,
        settings.workspace_root.as_str(),
    )?;
    settings.workspace_root = root;
    Ok(ephemeral)
}

fn resolve_subagent_workspace(
    conversation_id: &str,
    explicit_from_tool: Option<&str>,
    session_workspace: &str,
) -> Result<(String, bool)> {
    if let Some(raw) = explicit_from_tool.map(str::trim).filter(|s| !s.is_empty()) {
        let path = resolve_explicit_workspace_root(raw)?;
        info!(
            "workspace_delegation: using explicit path for conversation_id={conversation_id}: {path}"
        );
        return Ok((path, false));
    }

    let session_ws = session_workspace.trim();
    let legacy_sandbox =
        !session_ws.is_empty() && SessionSandbox::is_sandbox(Path::new(session_ws))?;
    if !session_ws.is_empty() && !legacy_sandbox {
        let path = resolve_explicit_workspace_root(session_ws)?;
        let ephemeral = is_ephemeral_workspace(conversation_id, &path)?;
        info!(
            "workspace_delegation: using session workspace for conversation_id={conversation_id}: {path} ephemeral={ephemeral}"
        );
        return Ok((path, ephemeral));
    }
    if legacy_sandbox {
        warn!(
            "workspace_delegation: ignoring legacy session sandbox conversation_id={conversation_id}: {session_ws}; using default workspace"
        );
    }

    let uid = crate::user_storage::session_user_id_for_conversation(conversation_id)?;
    let default_workspace =
        crate::user_data_paths::default_session_workspace(uid.as_str(), conversation_id)
            .map(|p| p.display().to_string())?;
    info!(
        "workspace_delegation: default workspace for conversation_id={conversation_id}: {default_workspace}"
    );
    Ok((default_workspace, true))
}

/// Whether `path` is scratch default space for this conversation: the legacy
/// `session-sandboxes` tree or the identity default workspace.
///
/// `Err` when the sandbox tree / identity default workspace cannot be resolved
/// (app data or identity unavailable) — "cannot tell" is not "not ephemeral".
pub fn is_ephemeral_workspace(conversation_id: &str, path: &str) -> Result<bool> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let path = Path::new(trimmed);
    if SessionSandbox::is_sandbox(path)? {
        return Ok(true);
    }
    let uid = crate::user_storage::session_user_id_for_conversation(conversation_id)?;
    crate::user_data_paths::is_default_workspace_path(&uid, conversation_id, path)
}

/// Validate and canonicalize an explicit `workspaceRoot` from a subagent call.
///
/// Registered workers and self forks share this policy: an explicit directory
/// overrides the parent session workspace.
///
/// 容器档位下工作区是 **guest 路径**（`~/.pointer/workspaces/<项目>`）：宿主上没有这个
/// 目录，`Path::exists()` / `is_dir()` 恒 false，`run_subagent` 会一律报
/// 「workspace path does not exist」，computer / explore / self fork 全起不来。
/// 存在性由容器里的 bind 阶段校验，这里不能拿宿主文件系统去验。
pub fn resolve_explicit_workspace_root(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let path = if trimmed.starts_with('~') {
        crate::media::access::expand_root(trimmed)?
    } else {
        PathBuf::from(trimmed)
    };
    if !path.is_absolute() {
        return Err(anyhow!("workspace path must be absolute: {raw}"));
    }
    if crate::workspace_resolve::is_guest_workspace_path(&path.to_string_lossy()) {
        info!(
            "workspace_delegation: guest workspace path accepted without host fs check: {raw}"
        );
        return Ok(normalize_guest_path(&path));
    }
    // 没有会话环境时 `session_io` 直接报「没有会话环境」——不能把原因说成
    // 「路径不存在」，否则容器档位下这条错误会掩盖真正的问题。
    let io = crate::env::session_io(&path, "校验子智能体工作区")?;
    if !io.exists(&path) {
        return Err(anyhow!("workspace path does not exist: {raw}"));
    }
    if !io.is_dir(&path) {
        return Err(anyhow!("workspace path is not a directory: {raw}"));
    }
    Ok(io.canonicalize(&path).display().to_string())
}

/// guest 路径只做字面规范化（去尾部 `/`、统一分隔符），不碰宿主文件系统。
fn normalize_guest_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// These tests create real sandboxes under the process-global app-data dir.
    /// Give each one its own temp dir (and hold the lock) so a concurrent test
    /// cannot move `sandboxes_base()` mid-test, and nothing lands in the real
    /// app data.
    fn sandbox_test_guard() -> crate::test_support::AppDataDirGuard {
        crate::test_support::isolate_app_data_dir()
    }

    fn settings_with_workspace(ws: &str) -> ModelSettings {
        ModelSettings {
            workspace_root: ws.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn explicit_relative_path_rejected() {
        assert!(resolve_explicit_workspace_root("relative/path").is_err());
    }

    #[test]
    fn ensure_prefers_explicit_over_session() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().display().to_string();
        let session = tempfile::tempdir().unwrap();
        let mut settings = settings_with_workspace(session.path().to_str().unwrap());
        let ephemeral =
            ensure_subagent_workspace("conv_explicit", Some(&explicit), &mut settings).unwrap();
        assert_eq!(
            settings.workspace_root,
            dir.path().canonicalize().unwrap().display().to_string()
        );
        assert!(!ephemeral);
    }

    #[test]
    fn ensure_uses_session_workspace_when_set() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().display().to_string();
        let mut settings = settings_with_workspace(&ws);
        let ephemeral = ensure_subagent_workspace("conv_session", None, &mut settings).unwrap();
        assert_eq!(
            settings.workspace_root,
            dir.path().canonicalize().unwrap().display().to_string()
        );
        assert!(!ephemeral);
    }

    #[test]
    fn coder_without_workspace_root_inherits_parent_session_workspace() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = tempfile::tempdir().unwrap();
        let parent_ws = dir.path().display().to_string();
        let parsed = crate::tools::run_subagent::parse_run_subagent_args(&serde_json::json!({
            "agentId": "coder",
            "goal": "What: fix tests\nDone when: tests pass"
        }))
        .unwrap();
        assert_eq!(parsed.agent_id, "coder");
        assert!(parsed.explicit_workspace_root().is_none());
        let mut settings = settings_with_workspace(&parent_ws);
        let ephemeral = ensure_subagent_workspace(
            "conv_coder_inherit",
            parsed.explicit_workspace_root(),
            &mut settings,
        )
        .unwrap();
        assert_eq!(
            settings.workspace_root,
            dir.path().canonicalize().unwrap().display().to_string()
        );
        assert!(!ephemeral);
    }

    #[test]
    fn ensure_falls_back_to_default_workspace() {
        let _guard = sandbox_test_guard();
        let mut settings = settings_with_workspace("");
        let conv_id = format!("conv_fallback_test_{}", uuid::Uuid::new_v4());
        let ephemeral = ensure_subagent_workspace(&conv_id, None, &mut settings).unwrap();
        let normalized = settings.workspace_root.replace('\\', "/");
        assert!(
            normalized.ends_with(".pointer/workspaces/default"),
            "expected the identity default workspace; got {}",
            settings.workspace_root
        );
        assert!(!normalized.contains("session-sandboxes"));
        // Anonymous sessions keep a per-conversation tree under `users/anon`.
        assert!(normalized.contains("/users/anon/"));
        assert!(normalized.contains(&conv_id));
        assert!(Path::new(&settings.workspace_root).is_dir());
        assert!(ephemeral);
    }

    #[test]
    fn legacy_user_sandbox_workspace_falls_back_to_default() {
        let _guard = sandbox_test_guard();
        let user_id = format!("test-user-{}", uuid::Uuid::new_v4());
        let conv_id = format!("conv_new_chat_{}", uuid::Uuid::new_v4());
        let legacy = SessionSandbox::default_path(&conv_id, &user_id)
            .unwrap()
            .display()
            .to_string();
        assert!(!Path::new(&legacy).exists());
        let mut settings = settings_with_workspace(&legacy);
        let ephemeral = ensure_subagent_workspace(&conv_id, None, &mut settings).unwrap();
        assert!(
            !Path::new(&legacy).exists(),
            "legacy sandbox must not be recreated: {legacy}"
        );
        assert!(settings
            .workspace_root
            .replace('\\', "/")
            .ends_with(".pointer/workspaces/default"));
        assert!(Path::new(&settings.workspace_root).is_dir());
        assert!(ephemeral);
    }

    #[test]
    fn legacy_conversation_sandbox_workspace_falls_back_to_default() {
        let _guard = sandbox_test_guard();
        let conv_id = format!("conv_stale_{}", uuid::Uuid::new_v4());
        let legacy = SessionSandbox::legacy_conversation_path(&conv_id)
            .unwrap()
            .display()
            .to_string();
        assert!(!Path::new(&legacy).exists());
        let mut settings = settings_with_workspace(&legacy);
        let ephemeral = ensure_subagent_workspace(&conv_id, None, &mut settings).unwrap();
        assert!(
            !Path::new(&legacy).exists(),
            "legacy sandbox must not be recreated: {legacy}"
        );
        assert!(settings
            .workspace_root
            .replace('\\', "/")
            .ends_with(".pointer/workspaces/default"));
        assert!(Path::new(&settings.workspace_root).is_dir());
        assert!(ephemeral);
    }

    #[test]
    fn default_workspace_session_setting_stays_put() {
        let _guard = sandbox_test_guard();
        let conv_id = format!("conv_default_{}", uuid::Uuid::new_v4());
        let default_ws = crate::user_data_paths::default_session_workspace("", &conv_id)
            .unwrap()
            .display()
            .to_string();
        let mut settings = settings_with_workspace(&default_ws);
        let ephemeral = ensure_subagent_workspace(&conv_id, None, &mut settings).unwrap();
        assert_eq!(
            settings.workspace_root,
            Path::new(&default_ws)
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        );
        assert!(ephemeral, "the default workspace is still scratch space");
    }

    /// app data 不可用时，「是不是临时工作区」无从判断——不能当成 false。
    #[test]
    fn ephemeral_check_reports_unavailable_app_data_instead_of_false() {
        let _unavailable = crate::storage::TestAppDataUnavailable::set();
        let error = is_ephemeral_workspace("conv_ephemeral_unavailable", "/tmp/not-a-sandbox")
            .expect_err("unavailable app data must be an error, not `false`");
        assert!(
            format!("{error:#}").contains("无法获取数据目录"),
            "unexpected error: {error:#}"
        );
    }
}
