//! Where a tool runs: one classification + one fallback chain.
//!
//! Before this module, three call sites repeated the same "settings → persisted
//! conversation workspace → session sandbox" chain (`registry`, `dispatch::terminal`,
//! `workspace_delegation`). Adding a new workspace flavour (a managed git worktree)
//! meant editing all of them and hoping they stayed aligned. The chain now lives here.
//!
//! `classify_workspace` is the read-only label used by the UI and the API; it never
//! changes behaviour and is not on the tool hot path. It returns an error when no
//! execution environment is bound, because "managed worktree or not" cannot be
//! answered without one.


use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Absolute workspace path inside the current Environment namespace.
///
/// This is intentionally not a persisted kind. Local paths look like
/// `/Users/a/project`; sandbox project paths look like
/// `/home/pointer/.pointer/workspaces/a`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSelection {
    pub path: String,
}

/// What the current account may browse / create / select as a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePolicy {
    /// Absolute roots that may appear in the directory chooser.
    pub selectable_roots: Vec<String>,
    pub can_create_directories: bool,
    /// Reserved relative names under a selectable root that must not be chosen.
    pub reserved_names: Vec<String>,
}

/// Resolved roots for one Project/Conversation execution context.
///
/// This is conversation-scoped state, not a mutable field on Environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorkspace {
    pub owner_user_key: String,
    /// Persistent user data root (`~/.pointer` in sandbox, unused/empty for pure local).
    pub data_root: Option<PathBuf>,
    /// Active project or worktree root in the Environment namespace.
    pub workspace_root: PathBuf,
    /// Default cwd for exec/spawn/PTY.
    pub active_cwd: PathBuf,
}

impl ResolvedWorkspace {
    pub fn active_root(&self) -> &Path {
        &self.active_cwd
    }
}

/// Guest path of the persistent user data root in sandbox Environments.
///
/// 容器只挂用户的 home（宿主 `{users}/{user_key}/home` → guest `/home/pointer`），
/// 数据根就是 home 下的 `.pointer`：宿主与容器是同一份目录，不再单独挂第二个卷。
pub const SANDBOX_DATA_ROOT: &str = "/home/pointer/.pointer";
/// Guest path of the selectable projects tree in sandbox Environments.
pub const SANDBOX_WORKSPACES_ROOT: &str = "/home/pointer/.pointer/workspaces";
/// Default project under the catalog (guest). Catalog root itself is not a project cwd.
pub const SANDBOX_DEFAULT_WORKSPACE: &str = "/home/pointer/.pointer/workspaces/default";
pub const DEFAULT_WORKSPACE_SLUG: &str = "default";
/// Guest root for editable user skills (container home).
pub const SANDBOX_USER_SKILLS_ROOT: &str = "/home/pointer/.pointer/skills/user";

/// True when `path` is the sandbox workspaces catalog (not a project subdir).
/// 路径形状是否就是「某个用户的默认工作区」：`.../.pointer/workspaces/default`。
///
/// 去哈希之前写过带 `u<hash>` 用户目录的宿主默认工作区，换档位后这些行
/// 的路径已经对不上当前用户 key，但形状没变——按形状归到默认工作区，
/// 比按用户 key 反推更稳，也不会把用户自己选的项目目录误判进来。
pub fn is_default_workspace_path(path: &str) -> bool {
    let trimmed = path
        .trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/");
    trimmed.ends_with("/.pointer/workspaces/default")
}

/// 是否是沙箱内的具体工作区路径（`~/.pointer/workspaces/<项目>`）。
///
/// 这类路径在宿主上不存在，`Path::is_dir()` 永远 false。判断「工作区是否可用」
/// 时不能拿宿主文件系统去验它——存在性由容器里的 bind 阶段校验。
pub fn is_guest_workspace_path(path: &str) -> bool {
    let trimmed = path
        .trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/");
    trimmed.starts_with(SANDBOX_WORKSPACES_ROOT) && trimmed != SANDBOX_WORKSPACES_ROOT
}

pub fn is_sandbox_workspaces_catalog(path: &str) -> bool {
    let trimmed = path
        .trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/");
    trimmed == SANDBOX_WORKSPACES_ROOT
}


/// True when `path` is a concrete user-skill directory under the sandbox home
/// (`/home/pointer/.pointer/skills/user/<id>`). The `user` catalog itself is not
/// a project cwd.
pub fn is_sandbox_user_skill_workspace(path: &str) -> bool {
    let trimmed = path
        .trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/");
    let prefix = format!("{SANDBOX_USER_SKILLS_ROOT}/");
    if !trimmed.starts_with(&prefix) {
        return false;
    }
    let rest = &trimmed[prefix.len()..];
    !rest.is_empty()
        && !rest.contains("..")
        && !rest.split('/').any(|s| s.is_empty())
}

/// Map a host path under `{user_home}/.pointer/skills/...` to the guest path
/// `/home/pointer/.pointer/skills/...`. Returns `None` when the path is not
/// under that user's skills tree.
pub fn map_host_skill_path_to_guest(session_user_id: &str, path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Already a guest skills path — keep it.
    let norm = trimmed.replace('\\', "/");
    if norm == "/home/pointer/.pointer/skills"
        || norm.starts_with("/home/pointer/.pointer/skills/")
    {
        return Some(norm.trim_end_matches('/').to_string());
    }
    let host = Path::new(trimmed);
    // 这里处理的是**宿主路径 → guest 路径**的映射，realpath 必须在宿主视图上做：
    // 会话环境看见的是 `/home/pointer/...`，问它要不到宿主技能目录的真实路径。
    let host_env = crate::env::host_env();
    let host = host_env
        .canonicalize(host)
        .unwrap_or_else(|_| host.to_path_buf());

    // Shared org cache (`{app_data}/org-skills`) mounts to guest `skills/org`.
    // Settings LocalEnv may list skills from this host path under Docker.
    if let Ok(org_cache) = crate::skills::external::org_skills_cache_dir() {
        let org_root = host_env
            .canonicalize(&org_cache)
            .unwrap_or_else(|_| org_cache.clone());
        if host.starts_with(&org_root) {
            let rel = host.strip_prefix(&org_root).ok()?;
            let guest = Path::new("/home/pointer/.pointer/skills/org").join(rel);
            return Some(
                guest
                    .to_string_lossy()
                    .replace('\\', "/")
                    .trim_end_matches('/')
                    .to_string(),
            );
        }
    }

    let layout = crate::user_data_paths::ensure_user_layout(
        session_user_id,
        "skills-path-map",
        crate::env::skill_bucket_mode_for_user(session_user_id),
    )
    .ok()?;
    let skills_home = layout.home.join(".pointer").join("skills");
    let root = host_env
        .canonicalize(&skills_home)
        .unwrap_or_else(|_| skills_home.clone());
    if !host.starts_with(&root) {
        return None;
    }
    let rel = host.strip_prefix(&root).ok()?;
    let guest = Path::new("/home/pointer/.pointer/skills").join(rel);
    Some(
        guest
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string(),
    )
}

/// Host or guest path of the default project under a data root.
pub fn default_workspace_under_data(data_root: &Path) -> PathBuf {
    data_root
        .join("workspaces")
        .join(DEFAULT_WORKSPACE_SLUG)
}

/// Sanitize a project display name into a single path segment under `workspaces/`.
pub fn project_slug_from_name(name: &str) -> anyhow::Result<String> {
    let raw = name.trim();
    if raw.is_empty() {
        anyhow::bail!("项目名称不能为空");
    }
    let mut slug = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            slug.push(c);
        } else if c.is_whitespace() || c == '.' || c == '/' || c == '\\' {
            if !slug.ends_with('-') {
                slug.push('-');
            }
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        anyhow::bail!("项目名称无法生成目录名");
    }
    if slug == "attachments"
        || slug == "media"
        || slug == "captures"
        || slug == "worktrees"
    {
        anyhow::bail!("项目名称属于保留名: {slug}");
    }
    Ok(slug)
}

/// True when `path` is an absolute Unix guest path under the sandbox data root
/// (`/home/pointer/.pointer`).
pub fn looks_like_sandbox_guest_path(path: &str) -> bool {
    let trimmed = path.trim().replace('\\', "/");
    trimmed == SANDBOX_DATA_ROOT || trimmed.starts_with(&format!("{SANDBOX_DATA_ROOT}/"))
}

/// True when `path` looks like an absolute host path that must not enter sandbox APIs.
pub fn looks_like_host_absolute_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    if looks_like_sandbox_guest_path(trimmed) {
        return false;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return true;
    }
    // Windows drive / UNC written with forward or back slashes.
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 3
        && chars[0].is_ascii_alphabetic()
        && chars[1] == ':'
        && (chars[2] == '/' || chars[2] == '\\')
    {
        return true;
    }
    trimmed.starts_with("\\\\") || trimmed.starts_with("//")
}

/// Validate that `candidate` stays under `root` without `..` escape.
///
/// This is a pure lexical check used before Environment-aware realpath. Existing
/// files still need Environment-side canonicalization in later phases.
pub fn ensure_descendant_path(root: &Path, candidate: &Path) -> Result<PathBuf> {
    if root.as_os_str().is_empty() {
        bail!("工作区可选根不能为空");
    }
    if candidate.as_os_str().is_empty() {
        bail!("路径不能为空");
    }
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("路径不能包含 ..");
    }
    let root_norm = normalize_lexical(root);
    let cand_norm = if candidate.is_absolute() {
        normalize_lexical(candidate)
    } else {
        let mut joined = root_norm.clone();
        joined.push(candidate);
        normalize_lexical(&joined)
    };
    if !path_starts_with(&cand_norm, &root_norm) {
        bail!("路径越出可选根");
    }
    Ok(cand_norm)
}

/// Sandbox chooser policy: only `~/.pointer/workspaces` and its descendants.
pub fn sandbox_workspace_policy() -> WorkspacePolicy {
    WorkspacePolicy {
        selectable_roots: vec![SANDBOX_WORKSPACES_ROOT.to_string()],
        can_create_directories: true,
        reserved_names: vec![
            "attachments".into(),
            "media".into(),
            "captures".into(),
            "worktrees".into(),
        ],
    }
}

/// Reject sandbox selection payloads that are neither workspaces nor editable
/// user-skill directories (guest paths).
pub fn reject_sandbox_host_path(path: &str) -> Result<()> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        bail!("工作区路径不能为空");
    }
    if is_sandbox_user_skill_workspace(trimmed) {
        return Ok(());
    }
    if looks_like_host_absolute_path(trimmed) {
        log::warn!("workspace: rejected host absolute path in sandbox selection");
        bail!("沙箱工作区只能选择 ~/.pointer/workspaces 或用户技能目录");
    }
    if trimmed == SANDBOX_WORKSPACES_ROOT
        || trimmed.starts_with(&format!("{SANDBOX_WORKSPACES_ROOT}/"))
    {
        return Ok(());
    }
    // Relative names are resolved under the selectable root.
    ensure_descendant_path(Path::new(SANDBOX_WORKSPACES_ROOT), Path::new(trimmed))
        .with_context(|| format!("非法沙箱工作区路径: {trimmed}"))?;
    Ok(())
}

/// Normalize a sandbox workspace path: host skill dirs → guest skill dirs.
///
/// Only rewrites paths that land under the editable user-skill tree. Other
/// host paths are left unchanged so [`reject_sandbox_host_path`] can refuse them.
pub fn normalize_sandbox_workspace_path(session_user_id: &str, path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_sandbox_user_skill_workspace(trimmed) {
        return trimmed.replace('\\', "/");
    }
    match map_host_skill_path_to_guest(session_user_id, trimmed) {
        Some(guest) if is_sandbox_user_skill_workspace(&guest) => {
            log::info!(
                "workspace: mapped host skill path to guest user_key={} guest={guest}",
                crate::user_key::user_key(session_user_id)
            );
            guest
        }
        _ => trimmed.to_string(),
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_starts_with(path: &Path, root: &Path) -> bool {
    let path_comps: Vec<_> = path.components().collect();
    let root_comps: Vec<_> = root.components().collect();
    path_comps.starts_with(&root_comps)
}


/// What kind of directory a conversation's workspace is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceKind {
    /// A user-picked project folder (may be any directory).
    Project,
    /// The per-user / per-conversation scratch sandbox under app data.
    Sandbox,
    /// A managed git worktree created by this app.
    Worktree,
}

impl WorkspaceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Sandbox => "sandbox",
            Self::Worktree => "worktree",
        }
    }

    /// Sandboxes are disposable scratch space; projects and worktrees are not.
    pub fn is_ephemeral(self) -> bool {
        matches!(self, Self::Sandbox)
    }
}

/// Label a workspace path.
///
/// Sandbox detection needs no execution environment, but it does need the app
/// data root: when that cannot be resolved the answer is `Err` instead of a
/// silent [`WorkspaceKind::Project`]. Every other answer depends on whether the
/// path is a managed worktree, which needs an environment: an unbound caller
/// gets `Err` instead of a silently wrong [`WorkspaceKind::Project`]. Missing
/// paths under a bound environment are `Ok(WorkspaceKind::Project)`.
pub fn classify_workspace(path: &Path) -> Result<WorkspaceKind> {
    if crate::session_sandbox::SessionSandbox::is_sandbox(path)? {
        return Ok(WorkspaceKind::Sandbox);
    }
    let manager = crate::worktree::WorktreeManager::for_app()?;
    if manager.is_managed_path(path)? {
        return Ok(WorkspaceKind::Worktree);
    }
    Ok(WorkspaceKind::Project)
}


/// 存储契约形态（`~/...`）展开成当前环境的真实路径；绝对路径原样返回。
///
/// 基准取当前会话环境的家目录（容器里是 `/home/pointer`），没有会话环境时退回
/// 宿主家目录。展开不出来就原样返回——工具层宁可报「目录不存在」，也不要凭空
/// 猜一个别的盘。
fn expand_contract_home(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('~') {
        return trimmed.to_string();
    }
    let home = crate::env::current_session()
        .map(|session| session.home_root().to_path_buf())
        .or_else(|| crate::storage::host_home_dir().ok());
    match home {
        Some(home) => crate::user_data_paths::expand_home(trimmed, &home)
            .to_string_lossy()
            .into_owned(),
        None => trimmed.to_string(),
    }
}

fn first_sandbox_guest_candidate(conversation_id: &str, from_settings: &str) -> Option<String> {
    fn is_project_path(text: &str) -> bool {
        let worktrees = format!("{}/worktrees/", SANDBOX_DATA_ROOT);
        text == SANDBOX_WORKSPACES_ROOT
            || text.starts_with(&format!("{SANDBOX_WORKSPACES_ROOT}/"))
            || text.starts_with(&worktrees)
    }
    let trimmed = from_settings.trim();
    if looks_like_sandbox_guest_path(trimmed) && is_project_path(trimmed) {
        return Some(trimmed.to_string());
    }
    if let Ok(store) = crate::conversation_store::global_store() {
        if let Ok(workspace) = store.workspace_root(conversation_id) {
            let w = workspace.trim();
            if looks_like_sandbox_guest_path(w) && is_project_path(w) {
                return Some(w.to_string());
            }
        }
    }
    None
}

/// Resolve the directory a file/terminal tool must use.
///
/// Order (identical for every tool):
/// 1. non-empty `from_settings` (already resolved at run start);
/// 2. the conversation's persisted workspace;
/// 3. the identity default workspace, created on demand.
///
/// `source` is only a log prefix (`registry`, `terminal`, …).
pub fn resolve_tool_workspace(
    conversation_id: &str,
    session_user_id: Option<&str>,
    from_settings: &str,
    source: &str,
) -> String {
    // 存进来的工作区可能是契约形态（`~/...`）：工具 cwd 必须是真实路径。
    let from_settings = expand_contract_home(from_settings);
    let from_settings = from_settings.as_str();
    // Prefer the conversation execution context when a turn already resolved it.
    if let Some(ctx) = crate::conversation_execution::get(conversation_id) {
        let path = ctx.active_cwd().display().to_string();
        if !path.trim().is_empty() {
            return path;
        }
    }

    // 已绑定远程环境时，工作区是**沙箱路径**（`~/.pointer/workspaces/...`）：settings / 会话存储
    // 里可能仍是宿主路径，在沙箱里根本不存在。优先使用 guest 绝对路径。
    //
    // 环境只从**显式归属**的地方取（工具上下文 → 回合快照 → 线程紧作用域），并且
    // 必须与该会话的用户对得上；不能看 `effective_env()`——后者在未绑定时会按
    // **部署默认档位**返回 DeniedEnv，把 local 账号也当成远程。也不能无条件信任
    // 线程局部：并发回合复用 worker 线程时那里可能残留别的用户的环境。
    let bound_session = crate::tools::context::current_tool_context()
        .map(|ctx| ctx.session())
        .or_else(crate::env::current_session)
        .filter(|session| match session_user_id {
            Some(uid) => crate::env::session_env::session_env_matches_user(session, uid),
            None => false,
        });
    if let Some(session) = bound_session {
        if session.kind() != crate::env::EnvKind::Local {
            let candidate = first_sandbox_guest_candidate(conversation_id, from_settings);
            if let Some(path) = candidate {
                return path;
            }
            return session.workspace_root().display().to_string();
        }
    }
    let trimmed = from_settings.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Ok(store) = crate::conversation_store::global_store() {
        if let Ok(workspace) = store.workspace_root(conversation_id) {
            if !workspace.trim().is_empty() {
                log::info!(
                    "{source}: workspace from conversation store conversation_id={conversation_id}: {workspace}"
                );
                return workspace.trim().to_string();
            }
        }
    }
    let owned_user_id;
    let user_id = match session_user_id {
        Some(id) => id,
        None => {
            owned_user_id = crate::conversation_store::global_store()
                .ok()
                .and_then(|store| store.session_user_id(conversation_id).ok())
                .unwrap_or_default();
            owned_user_id.as_str()
        }
    };
    match crate::user_data_paths::default_session_workspace(user_id, conversation_id) {
        Ok(path) => {
            let workspace = path.display().to_string();
            log::info!(
                "{source}: workspace from default workspace conversation_id={conversation_id}: {workspace}"
            );
            workspace
        }
        Err(error) => {
            log::warn!(
                "{source}: failed to resolve default workspace conversation_id={conversation_id}: {error:#}"
            );
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    /// 沙箱工作区路径：目录本身（catalog）不算，具体项目才算。
    #[test]
    fn guest_workspace_path_recognizes_projects_not_the_catalog() {
        assert!(super::is_guest_workspace_path(
            "/home/pointer/.pointer/workspaces/projx"
        ));
        assert!(super::is_guest_workspace_path(
            "/home/pointer/.pointer/workspaces/default/"
        ));
        assert!(!super::is_guest_workspace_path(
            "/home/pointer/.pointer/workspaces"
        ));
        assert!(!super::is_guest_workspace_path(
            "/Users/x/.pointer/workspaces/projx"
        ));
        assert!(!super::is_guest_workspace_path(""));
    }
    use super::*;
    use std::path::PathBuf;

    /// 回归：部署默认档位是 desktop、但本线程没有绑定环境（local 账号）时，
    /// 工作区必须用宿主路径，不能因为 `effective_env()` 返回 DeniedEnv 而变成 guest cwd。
    #[test]
    fn unbound_thread_keeps_host_workspace_even_when_deployment_is_remote() {
        // 把部署默认设成 desktop；若实现里还读 `effective_env()`，这里就会返回
        // guest cwd（如 `/home/pointer/.pointer/workspaces`），测试失败。
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "desktop");
        let host = std::env::temp_dir().join("pointer-ws-regression");
        let got = resolve_tool_workspace("conv-x", Some("user-x"), &host.display().to_string(), "test");
        assert_eq!(
            got,
            host.display().to_string(),
            "未绑定环境时必须用宿主工作区"
        );
        assert_ne!(got, "/home/pointer/.pointer/workspaces");
        std::env::remove_var("POINTER_SERVER_ENVIRONMENT_PROVIDER");
    }

    #[test]
    fn kinds_render_stable_labels() {
        assert_eq!(WorkspaceKind::Project.as_str(), "project");
        assert_eq!(WorkspaceKind::Sandbox.as_str(), "sandbox");
        assert_eq!(WorkspaceKind::Worktree.as_str(), "worktree");
        assert!(WorkspaceKind::Sandbox.is_ephemeral());
        assert!(!WorkspaceKind::Worktree.is_ephemeral());
        assert!(!WorkspaceKind::Project.is_ephemeral());
    }

    #[test]
    fn sandbox_paths_classify_as_sandbox() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let sandbox = temp.path().join("session-sandboxes").join("user-1");
        std::fs::create_dir_all(&sandbox).unwrap();
        assert_eq!(
            classify_workspace(&sandbox).unwrap(),
            WorkspaceKind::Sandbox
        );
        // 非沙箱路径要看是不是托管 checkout，没有绑定环境时只能报错。
        assert!(classify_workspace(Path::new("/tmp/not-a-sandbox")).is_err());
    }

    /// app data 不可用时，「是不是沙箱」无从判断——不能当成 Project。
    #[test]
    fn classify_workspace_reports_unavailable_app_data_instead_of_project() {
        let _unavailable = crate::storage::TestAppDataUnavailable::set();
        let error = classify_workspace(Path::new("/tmp/not-a-sandbox"))
            .expect_err("unavailable app data must be an error, not Project");
        assert!(
            format!("{error:#}").contains("无法获取数据目录"),
            "unexpected error: {error:#}"
        );
    }

    /// 托管判定需要执行环境：无绑定报错，绑定了才给出 Project / Worktree。
    #[test]
    fn classify_workspace_needs_an_environment_and_labels_managed_checkouts() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let plain = temp.path().join("plain-project");
        std::fs::create_dir_all(&plain).unwrap();

        let error =
            classify_workspace(&plain).expect_err("unbound environment must be an error");
        assert!(
            format!("{error}").contains("缺少绑定的执行环境"),
            "unexpected error: {error:#}"
        );

        crate::worktree::test_support::with_host_git(|| {
            let (_repo_temp, repo) = crate::worktree::test_support::init_repo();
            let manager = crate::worktree::WorktreeManager::for_app().unwrap();
            let created = manager
                .create(&crate::worktree::CreateWorktree {
                    source_cwd: repo.clone(),
                    base: None,
                })
                .unwrap();
            assert_eq!(
                classify_workspace(&created.root).unwrap(),
                WorkspaceKind::Worktree
            );
            assert_eq!(classify_workspace(&repo).unwrap(), WorkspaceKind::Project);
            assert_eq!(classify_workspace(&plain).unwrap(), WorkspaceKind::Project);
        });
    }

    #[test]
    fn empty_settings_fall_back_to_the_default_workspace() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let resolved = resolve_tool_workspace("conv-test", Some("user-1"), "  ", "test");
        assert!(!resolved.is_empty());
        assert!(PathBuf::from(&resolved).is_dir());
        assert!(
            resolved.replace('\\', "/").ends_with("users/user-1/home/.pointer/workspaces/default"),
            "expected the identity default workspace; got {resolved}"
        );
    }

    #[test]
    fn sandbox_policy_rejects_host_paths() {
        assert!(reject_sandbox_host_path("/Users/alice/project").is_err());
        assert!(reject_sandbox_host_path("C:/Users/alice/project").is_err());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/../etc/passwd").is_err());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/workspaces/demo").is_ok());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/workspaces").is_ok());
        assert!(reject_sandbox_host_path("demo").is_ok());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/skills/user/demo").is_ok());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/skills/user").is_err());
        assert!(reject_sandbox_host_path("/home/pointer/.pointer/skills/system/x").is_err());
        assert!(is_sandbox_user_skill_workspace(
            "/home/pointer/.pointer/skills/user/my-skill"
        ));
        assert!(!is_sandbox_user_skill_workspace(
            "/home/pointer/.pointer/skills/user"
        ));
        assert!(!is_sandbox_user_skill_workspace(
            "/home/pointer/.pointer/skills/user/../system/x"
        ));
    }

    #[test]
    fn normalize_keeps_guest_user_skill_and_leaves_foreign_host() {
        let _data = crate::test_support::isolate_app_data_dir();
        let guest = "/home/pointer/.pointer/skills/user/demo";
        assert_eq!(
            normalize_sandbox_workspace_path("u-skill-map", guest),
            guest
        );
        assert_eq!(
            normalize_sandbox_workspace_path("u-skill-map", "/Users/alice/project"),
            "/Users/alice/project"
        );
    }

    #[test]
    fn map_host_skill_path_to_guest_under_user_layout() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let layout = crate::user_data_paths::ensure_user_layout(
            "u-skill-map",
            "skills-path-map",
            crate::env::SkillBucketMode::Symlink,
        )
        .unwrap();
        let host_skill = layout
            .home
            .join(".pointer")
            .join("skills")
            .join("user")
            .join("demo-skill");
        std::fs::create_dir_all(&host_skill).unwrap();
        let guest = map_host_skill_path_to_guest("u-skill-map", host_skill.to_str().unwrap())
            .expect("host skill maps to guest");
        assert_eq!(guest, "/home/pointer/.pointer/skills/user/demo-skill");
        assert!(is_sandbox_user_skill_workspace(&guest));
        assert_eq!(
            normalize_sandbox_workspace_path("u-skill-map", host_skill.to_str().unwrap()),
            guest
        );
        assert!(map_host_skill_path_to_guest("u-skill-map", "/tmp/not-skills").is_none());
    }

    #[test]
    fn map_host_skill_path_to_guest_from_shared_org_cache() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let org_skill = crate::skills::external::org_skills_cache_dir()
            .unwrap()
            .join("shared-submit");
        std::fs::create_dir_all(&org_skill).unwrap();
        let guest = map_host_skill_path_to_guest("u-org-map", org_skill.to_str().unwrap())
            .expect("org-skills cache maps to guest org");
        assert_eq!(guest, "/home/pointer/.pointer/skills/org/shared-submit");
    }

    #[test]
    fn project_slug_and_default_paths() {
        assert_eq!(project_slug_from_name("My App").unwrap(), "My-App");
        assert!(project_slug_from_name("attachments").is_err());
        assert!(is_sandbox_workspaces_catalog(SANDBOX_WORKSPACES_ROOT));
        assert!(is_sandbox_workspaces_catalog(&format!("{SANDBOX_WORKSPACES_ROOT}/")));
        assert!(!is_sandbox_workspaces_catalog(&format!(
            "{SANDBOX_WORKSPACES_ROOT}/demo"
        )));
        assert_eq!(
            default_workspace_under_data(Path::new("/tmp/data-root")),
            PathBuf::from("/tmp/data-root/workspaces/default")
        );
        assert_eq!(
            default_workspace_under_data(Path::new(SANDBOX_DATA_ROOT)),
            PathBuf::from(SANDBOX_DEFAULT_WORKSPACE)
        );
    }

    /// 三个 guest 常量必须同源：数据根 → 工作区目录 → 默认项目。
    #[test]
    fn sandbox_guest_constants_are_nested() {
        assert!(SANDBOX_DATA_ROOT.ends_with("/.pointer"));
        assert_eq!(
            SANDBOX_WORKSPACES_ROOT,
            format!("{SANDBOX_DATA_ROOT}/workspaces")
        );
        assert_eq!(
            SANDBOX_DEFAULT_WORKSPACE,
            format!("{SANDBOX_WORKSPACES_ROOT}/{DEFAULT_WORKSPACE_SLUG}")
        );
        assert!(is_default_workspace_path(SANDBOX_DEFAULT_WORKSPACE));
        assert!(is_default_workspace_path(
            "/Users/alice/.pointer/workspaces/default"
        ));
    }

    #[test]
    fn descendant_check_blocks_parent_escape() {
        let root = Path::new(SANDBOX_WORKSPACES_ROOT);
        assert!(ensure_descendant_path(root, Path::new("a/b")).is_ok());
        assert!(ensure_descendant_path(root, Path::new("../workspaces-x")).is_err());
        assert!(ensure_descendant_path(root, Path::new("../etc")).is_err());
    }

}
