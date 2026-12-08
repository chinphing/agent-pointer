//! Shared workspace browse / validate / select service for Client and Web.
//!
//! Entry points (HTTP / Tauri) only authenticate; all policy and path decisions
//! live here so both runtimes stay aligned.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::env::provider::{ProviderConfig, Tier};
use crate::env::Environment;
#[cfg(test)]
use crate::env::LocalEnv;
use crate::user_key::user_key;
use crate::workspace_resolve::{
    ensure_descendant_path, looks_like_host_absolute_path, normalize_sandbox_workspace_path,
    reject_sandbox_host_path,
    sandbox_workspace_policy, ResolvedWorkspace, WorkspacePolicy, WorkspaceSelection,
    SANDBOX_DATA_ROOT,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListResult {
    pub parent: String,
    pub entries: Vec<WorkspaceDirEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSelectResult {
    pub path: String,
    pub display_path: String,
}

/// Resolve WorkspacePolicy for the authenticated account.
pub fn policy_for_user(session_user_id: &str) -> Result<WorkspacePolicy> {
    let cfg = ProviderConfig::from_env().context("read environment config")?;
    let uid = session_user_id.trim();
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
    Ok(match resolved.tier {
        Tier::Local => local_workspace_policy(),
        Tier::Headless | Tier::Desktop => sandbox_workspace_policy(),
    })
}

fn local_workspace_policy() -> WorkspacePolicy {
    let mut roots = Vec::new();
    // 可选根必须与 local 档位的 home 根**同源**：`user_data_paths` 的 local 分支给的
    // 就是 [`crate::storage::host_home_dir`]。`dirs::home_dir()` 不认 `POINTER_HOME`
    // 覆盖，会让设置页能选到一棵树、真正落盘却落到另一棵。
    if let Ok(home) = crate::storage::host_home_dir() {
        roots.push(home.display().to_string());
    }
    WorkspacePolicy {
        selectable_roots: roots,
        can_create_directories: true,
        reserved_names: Vec::new(),
    }
}

/// List selectable directories under `parent` according to the account policy.
pub fn list_directories(
    session_user_id: &str,
    parent: Option<&str>,
    env: Option<Arc<dyn Environment>>,
) -> Result<WorkspaceListResult> {
    let policy = policy_for_user(session_user_id)?;
    let parent_path = resolve_list_parent(&policy, parent)?;
    ensure_allowed_selection(session_user_id, &policy, &parent_path)?;

    let entries = match env {
        Some(env) if env.kind() != crate::env::EnvKind::Local => {
            list_via_env(env.as_ref(), &parent_path)?
        }
        Some(_) | None
            if parent_path.starts_with('/')
                && (parent_path.starts_with("/home/pointer")
                    || parent_path.starts_with("/skills")) =>
        {
            // 沙箱 guest 路径却没有会话环境：拒绝回落宿主，避免列错盘。
            log::warn!(
                "workspace_service: refuse host list for guest path without sandbox env parent={parent_path}"
            );
            bail!("沙箱工作区列表需要会话执行环境");
        }
        _ => list_via_host(&parent_path)?,
    };
    Ok(WorkspaceListResult {
        parent: parent_path,
        entries,
    })
}

/// Create a directory under an allowed selectable root.
pub fn create_directory(
    session_user_id: &str,
    parent: &str,
    name: &str,
    env: Option<Arc<dyn Environment>>,
) -> Result<WorkspaceDirEntry> {
    let policy = policy_for_user(session_user_id)?;
    if !policy.can_create_directories {
        bail!("当前账号不允许创建目录");
    }
    let name = name.trim();
    validate_new_dir_name(name, &policy)?;
    let parent_path = parent.trim().to_string();
    ensure_allowed_selection(session_user_id, &policy, &parent_path)?;
    let child = join_display_path(&parent_path, name);

    match env {
        Some(env) if env.kind() != crate::env::EnvKind::Local => {
            env.create_dir_all(Path::new(&child))
                .with_context(|| format!("create sandbox dir {child}"))?;
        }
        _ => {
            std::fs::create_dir_all(&child).with_context(|| format!("create host dir {child}"))?;
        }
    }
    log::info!(
        "workspace_service: created directory user_key={} path={child}",
        user_key(session_user_id)
    );
    Ok(WorkspaceDirEntry {
        name: name.to_string(),
        path: child,
        is_dir: true,
    })
}

/// Validate and accept a workspace selection.
pub fn select_workspace(
    session_user_id: &str,
    selection: &WorkspaceSelection,
    env: Option<Arc<dyn Environment>>,
) -> Result<WorkspaceSelectResult> {
    let policy = policy_for_user(session_user_id)?;
    let path = normalize_incoming_workspace_path(session_user_id, selection.path.trim())?;
    ensure_allowed_selection(session_user_id, &policy, &path)?;

    // Sandbox: catalog root is browsable but not a project cwd.
    // Local: selection range stays unrestricted (including catalog root).
    if crate::workspace_resolve::is_sandbox_workspaces_catalog(&path) {
        let cfg = ProviderConfig::from_env()?;
        let uid = session_user_id.trim();
        let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
        if matches!(resolved.tier, Tier::Headless | Tier::Desktop) {
            bail!("请选择或新建 ~/.pointer/workspaces 下的项目目录，不能使用总根");
        }
    }

    match env {
        Some(env) if env.kind() != crate::env::EnvKind::Local => {
            if !env.exists(Path::new(&path)) {
                bail!("目录不存在: {path}");
            }
            let meta = env.metadata(Path::new(&path))?;
            if !meta.is_dir {
                bail!("工作区必须是目录: {path}");
            }
        }
        _ => {
            let p = PathBuf::from(&path);
            if !p.is_dir() {
                bail!("工作区必须是已存在的目录: {path}");
            }
        }
    }

    log::info!(
        "workspace_service: selected workspace user_key={} path={path}",
        user_key(session_user_id)
    );
    Ok(WorkspaceSelectResult {
        path: path.clone(),
        display_path: path,
    })
}

/// Resolve the workspace path for "create project by name".
///
/// - Empty / sandbox catalog request → `{data_root}/workspaces/{slug}` (created).
/// - Local with an explicit absolute path → keep it (selection range unrestricted).
/// - Sandbox with an explicit child path → keep it (must already be under catalog).
pub fn resolve_create_project_workspace(
    session_user_id: &str,
    name: &str,
    requested: &str,
    env: Option<Arc<dyn Environment>>,
) -> Result<String> {
    let slug = crate::workspace_resolve::project_slug_from_name(name)?;
    let requested = normalize_incoming_workspace_path(session_user_id, requested.trim())?;
    let cfg = ProviderConfig::from_env().context("read environment config")?;
    let uid = session_user_id.trim();
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;

    let use_catalog_child = match resolved.tier {
        Tier::Local => requested.is_empty(),
        Tier::Headless | Tier::Desktop => {
            requested.is_empty()
                || crate::workspace_resolve::is_sandbox_workspaces_catalog(&requested)
        }
    };

    if !use_catalog_child {
        return Ok(requested);
    }

    let path = match resolved.tier {
        Tier::Local => {
            // Local 档位：桶是软链（沙箱档位的分支不会走到这里）。
            let layout = crate::user_data_paths::ensure_user_layout(
                uid,
                "settings",
                crate::env::SkillBucketMode::Symlink,
            )?;
            layout
                .data
                .join("workspaces")
                .join(&slug)
                .display()
                .to_string()
        }
        Tier::Headless | Tier::Desktop => {
            format!(
                "{}/{slug}",
                crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT
            )
        }
    };

    match env {
        Some(env) if env.kind() != crate::env::EnvKind::Local => {
            env.create_dir_all(Path::new(&path))
                .with_context(|| format!("create sandbox project dir {path}"))?;
        }
        _ => {
            std::fs::create_dir_all(&path)
                .with_context(|| format!("create project dir {path}"))?;
        }
    }
    log::info!(
        "workspace_service: ensured project dir user_key={} path={path}",
        user_key(session_user_id)
    );
    Ok(path)
}

/// Build a ResolvedWorkspace for a conversation/project path.
pub fn resolve_workspace(
    session_user_id: &str,
    workspace_path: &str,
    env: Option<Arc<dyn Environment>>,
) -> Result<ResolvedWorkspace> {
    let policy = policy_for_user(session_user_id)?;
    let path = workspace_path.trim().to_string();
    ensure_allowed_selection(session_user_id, &policy, &path)?;
    let data_root = match env.as_ref().map(|e| e.kind()) {
        Some(crate::env::EnvKind::Local) | None => None,
        Some(_) => Some(PathBuf::from(SANDBOX_DATA_ROOT)),
    };
    Ok(ResolvedWorkspace {
        owner_user_key: user_key(session_user_id),
        data_root,
        workspace_root: PathBuf::from(&path),
        active_cwd: PathBuf::from(&path),
    })
}

/// Acquire the Environment used for sandbox directory browsing when needed.
pub fn browse_env_for_user(
    conversation_id: &str,
    session_user_id: &str,
) -> Result<Option<Arc<dyn Environment>>> {
    let cfg = ProviderConfig::from_env()?;
    let uid = session_user_id.trim();
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
    if resolved.tier == Tier::Local {
        return Ok(None);
    }
    crate::env::session_env::resolve_session_env(&cfg, conversation_id, session_user_id, None)
}

fn resolve_list_parent(policy: &WorkspacePolicy, parent: Option<&str>) -> Result<String> {
    let raw = parent.map(str::trim).filter(|s| !s.is_empty());
    match raw {
        Some(path) => Ok(path.to_string()),
        None => policy
            .selectable_roots
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("当前账号没有可选工作区根")),
    }
}


fn normalize_incoming_workspace_path(session_user_id: &str, path: &str) -> Result<String> {
    let cfg = ProviderConfig::from_env().context("read environment config")?;
    let uid = session_user_id.trim();
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
    normalize_incoming_workspace_path_for_tier(resolved.tier, uid, path)
}

/// 档位相关的归一化：沙箱档位把默认项目的宿主路径映射成 guest
/// `/home/pointer/.pointer/workspaces/default`。
///
/// 默认项目判定失败（app data / 身份不可解析）时返回 `Err`：把「判断不出来」
/// 当成「不是默认项目」会让宿主路径在沙箱档位被原样下发。
fn normalize_incoming_workspace_path_for_tier(
    tier: Tier,
    uid: &str,
    path: &str,
) -> Result<String> {
    Ok(match tier {
        Tier::Local => path.to_string(),
        Tier::Headless | Tier::Desktop => {
            // The default project stores the host form of `data/workspaces/default`.
            // Inside a sandbox that is the mounted home (`/home/pointer/.pointer`).
            if crate::user_data_paths::is_default_workspace_path(uid, "", Path::new(path))? {
                crate::env::mounts::GUEST_DEFAULT_WORKSPACE.to_string()
            } else {
                normalize_sandbox_workspace_path(uid, path)
            }
        }
    })
}

/// 会话行上保存的「默认项目」工作区写法。
///
/// 与界面选择工作区写回的口径一致：本地档位是宿主路径，沙箱档位是 guest
/// `/home/pointer/.pointer/workspaces/default`。空工作区回填（启动 reconcile / 会话创建）必须走
/// 这里，不要自己拼第三种写法，否则同一用户的会话会出现两种路径形态。
pub(crate) fn default_project_workspace_display(session_user_id: &str) -> Result<String> {
    let uid = session_user_id.trim();
    let host = crate::user_data_paths::default_workspace_host_path(uid, "")?
        .to_string_lossy()
        .into_owned();
    let cfg = ProviderConfig::from_env().context("read environment config")?;
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
    normalize_incoming_workspace_path_for_tier(resolved.tier, uid, &host)
}

fn ensure_allowed_selection(
    session_user_id: &str,
    policy: &WorkspacePolicy,
    path: &str,
) -> Result<()> {
    let cfg = ProviderConfig::from_env()?;
    let uid = session_user_id.trim();
    let resolved = cfg.resolve(if uid.is_empty() { None } else { Some(uid) })?;
    match resolved.tier {
        Tier::Local => {
            // local：`~` 按**宿主**家目录展开，再走可选根 / 已存在目录判定。
            // 家目录根与 `local_workspace_policy` 同源（`host_home_dir`），不用
            // `dirs::home_dir()`——它不认 `POINTER_HOME` 覆盖。
            let expanded = match crate::storage::host_home_dir() {
                Ok(home) => crate::user_data_paths::validate_workspace_for_tier(
                    resolved.tier,
                    path,
                    &home,
                )?,
                Err(_) => PathBuf::from(path.trim()),
            };
            ensure_local_selection(policy, &expanded.to_string_lossy())
        }
        Tier::Headless | Tier::Desktop => {
            // 容器：家目录相对写法（`~/.pointer/workspaces/x`）和宿主绝对路径都走
            // 档位校验——超范围要给出带路径的明确报错，而不是一句笼统提示。
            // `~` 展开成容器家目录（挂载表固定 `/home/pointer`），与宿主同一个字符串。
            let trimmed = path.trim();
            if crate::workspace_resolve::is_sandbox_user_skill_workspace(trimmed) {
                return Ok(());
            }
            if uses_home_relative_contract(trimmed) {
                if looks_like_host_absolute_path(trimmed) {
                    log::warn!(
                        "workspace_service: rejected host path for sandbox user_key={}",
                        user_key(session_user_id)
                    );
                }
                let guest_home = Path::new(crate::env::mounts::GUEST_HOME);
                crate::user_data_paths::validate_workspace_for_tier(
                    resolved.tier,
                    trimmed,
                    guest_home,
                )?;
                return Ok(());
            }
            // 其余 guest 形态（`/home/pointer/.pointer/workspaces/**`、相对名）按
            // 挂载点判定。
            reject_sandbox_host_path(trimmed)
        }
    }
}

/// 容器档位：这条路径是否属于「家目录相对」契约（要按档位范围校验）。
///
/// `~...` 是新写法；宿主绝对路径必须给出带路径的拒绝文案。其余 guest 形态
/// （`/home/pointer/.pointer/workspaces/**`、相对名）仍由 [`reject_sandbox_host_path`] 判定。
fn uses_home_relative_contract(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.starts_with('~') || looks_like_host_absolute_path(trimmed)
}

fn ensure_local_selection(policy: &WorkspacePolicy, path: &str) -> Result<()> {
    let candidate = Path::new(path.trim());
    if !candidate.is_absolute() {
        bail!("本地工作区必须是绝对路径");
    }
    for root in &policy.selectable_roots {
        if ensure_descendant_path(Path::new(root), candidate).is_ok() {
            return Ok(());
        }
    }
    // Local Client may authorize an arbitrary picked directory; require it exists.
    if candidate.is_dir() {
        return Ok(());
    }
    bail!("路径不在可选择范围内: {path}");
}

fn validate_new_dir_name(name: &str, policy: &WorkspacePolicy) -> Result<()> {
    if name.is_empty() {
        bail!("目录名不能为空");
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        bail!("目录名非法");
    }
    if policy.reserved_names.iter().any(|n| n == name) {
        bail!("目录名属于保留名: {name}");
    }
    Ok(())
}

fn join_display_path(parent: &str, name: &str) -> String {
    let parent = parent.trim_end_matches('/');
    if parent.is_empty() {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

fn list_via_host(parent: &str) -> Result<Vec<WorkspaceDirEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(parent).with_context(|| format!("list {parent}"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let is_dir = entry.file_type()?.is_dir();
        if !is_dir {
            continue;
        }
        entries.push(WorkspaceDirEntry {
            path: join_display_path(parent, &name),
            name,
            is_dir,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

fn list_via_env(env: &dyn Environment, parent: &str) -> Result<Vec<WorkspaceDirEntry>> {
    let mut entries = Vec::new();
    for entry in env.list_dir(Path::new(parent))? {
        if entry.name.starts_with('.') || !entry.is_dir {
            continue;
        }
        entries.push(WorkspaceDirEntry {
            path: join_display_path(parent, &entry.name),
            name: entry.name,
            is_dir: true,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Host-only helper used by local tests without a full Environment.
#[cfg(test)]
pub fn local_env_for_tests(root: &Path) -> Arc<dyn Environment> {
    Arc::new(LocalEnv::new(root)) as Arc<dyn Environment>
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_policy_roots_are_data_workspaces() {
        let policy = sandbox_workspace_policy();
        assert_eq!(
            policy.selectable_roots,
            vec![crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT]
        );
        assert!(policy.reserved_names.contains(&"attachments".into()));
    }

    /// 守卫：local 档位的可选根必须与 `storage::host_home_dir()` **同源**。
    ///
    /// `dirs::home_dir()` 不认 `POINTER_HOME` 覆盖：设置页能选到一棵树，真正落盘的
    /// 却是另一棵（local 档位的 home 根由 `host_home_dir()` 给）。
    #[test]
    fn local_policy_root_is_the_host_home() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
        let host_home = tmp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(host_home.join(".pointer"));

        let policy = local_workspace_policy();
        assert_eq!(
            policy.selectable_roots,
            vec![host_home.display().to_string()],
            "local 可选根必须跟着 POINTER_HOME 走（与 host_home_dir 同源）"
        );
        assert_eq!(
            policy.selectable_roots,
            vec![crate::storage::host_home_dir()
                .unwrap()
                .display()
                .to_string()]
        );
        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn join_paths_keep_posix_style() {        assert_eq!(
            join_display_path("/home/pointer/.pointer/workspaces", "demo"),
            "/home/pointer/.pointer/workspaces/demo"
        );
    }

    #[test]
    fn reserved_names_blocked() {
        let policy = sandbox_workspace_policy();
        assert!(validate_new_dir_name("attachments", &policy).is_err());
        assert!(validate_new_dir_name("demo", &policy).is_ok());
    }

    #[test]
    fn resolve_create_project_uses_slug_under_catalog_when_empty() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
        // Force local tier so we don't need a sandbox env.
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "local");
        let path = resolve_create_project_workspace("u-create", "Demo App", "", None).unwrap();
        assert!(
            path.replace('\\', "/").ends_with("workspaces/Demo-App"),
            "got {path}"
        );
        assert!(std::path::Path::new(&path).is_dir());
        std::env::remove_var("POINTER_SERVER_ENVIRONMENT_PROVIDER");
        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn sandbox_selection_maps_default_project_to_guest() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
        let host_default = crate::user_data_paths::default_workspace_host_path("portal:fanwei1", "")
            .unwrap()
            .display()
            .to_string();
        assert_eq!(
            normalize_incoming_workspace_path_for_tier(Tier::Headless, "portal:fanwei1", &host_default)
                .unwrap(),
            crate::env::mounts::GUEST_DEFAULT_WORKSPACE,
            "the default project's host path must map to the guest default project"
        );
        assert_eq!(
            normalize_incoming_workspace_path_for_tier(Tier::Local, "portal:fanwei1", &host_default)
                .unwrap(),
            host_default,
            "local tier keeps the host path"
        );
        crate::storage::clear_test_app_data_dir();
    }

    /// 容器档位：`~` 写法与宿主绝对路径走「家目录相对 + 档位校验」；
    /// 其余 guest 形态（`/home/pointer/.pointer/workspaces/**`、相对名）仍走挂载点判定。
    #[test]
    fn container_contract_covers_home_relative_and_host_paths() {
        assert!(uses_home_relative_contract("~/.pointer/workspaces/demo"));
        assert!(uses_home_relative_contract("  ~/proj  "));
        assert!(uses_home_relative_contract("/Users/x/proj"));
        // guest 坐标（容器里的 `~/.pointer/...`）不走「家目录相对」契约，
        // 交给 `reject_sandbox_host_path` 按挂载点判定。
        assert!(!uses_home_relative_contract(
            "/home/pointer/.pointer/workspaces/demo"
        ));
        assert!(!uses_home_relative_contract("demo"));
        assert!(!uses_home_relative_contract(""));
    }
}
