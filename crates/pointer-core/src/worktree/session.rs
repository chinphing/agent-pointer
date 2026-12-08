//! Session-level wiring for managed worktrees.
//!
//! The manager stays generic; this module owns the app policy:
//! - one worktree per conversation, bound to that conversation id;
//! - created from the conversation's current workspace (the source repository);
//! - pruned after creation, but never while its conversation still exists.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;

use std::sync::Arc;

use super::git::with_git_env;
use super::{CreateWorktree, ManagedWorktree, WorktreeInfo, WorktreeManager};
use crate::env::host_env;

/// Create a checkout for `conversation_id`.
///
/// Source is resolved from the conversation/project workspace. Clients must not
/// pass a host absolute path for sandbox accounts; an optional hint is only used
/// when the conversation has no persisted workspace yet (local).
///
/// `base` defaults to the source checkout's current `HEAD`.
pub fn create_for_conversation(
    conversation_id: &str,
    source_workspace_hint: Option<&str>,
    base: Option<&str>,
) -> Result<ManagedWorktree> {
    let source = resolve_source_for_conversation(conversation_id, source_workspace_hint)?;
    if crate::workspace_resolve::looks_like_sandbox_guest_path(&source) {
        let env = crate::env::session_env::env_for_conversation(conversation_id).ok_or_else(|| {
            anyhow::anyhow!(
                "沙箱会话还没有执行环境，无法在容器里创建 worktree（conversation={conversation_id}）"
            )
        })?;
        if env.path_map().is_host_passthrough() {
            bail!("沙箱会话的执行环境不可用，无法在容器里创建 worktree");
        }
        log::info!(
            "worktree: git via session environment conversation={conversation_id} source={source}"
        );
        let manager = WorktreeManager::with_root(PathBuf::from("/home/pointer/.pointer/worktrees"));
        let env: Arc<dyn crate::env::Environment> = env;
        return with_git_env(env, || {
            create_with_manager(
                &manager,
                conversation_id,
                &source,
                base,
                conversation_still_exists,
            )
        });
    }
    reject_client_host_source_for_sandbox(conversation_id, &source)?;
    let manager = manager_for_conversation(conversation_id)?;
    // Local tier: git runs on the host, and this entry point says so explicitly
    // (there is no implicit host fallback inside the git helpers).
    with_git_env(host_env(), || {
        create_with_manager(
            &manager,
            conversation_id,
            &source,
            base,
            conversation_still_exists,
        )
    })
}

/// Same as [`create_for_conversation`] with an explicit manager and liveness probe.
///
/// `keep_owner` answers "is this owning conversation still alive?" and decides
/// whether an old checkout survives pruning.
///
/// `source_workspace` is a host path on the local tier, or a guest `~/.pointer/...` path
/// when [`super::git::with_git_env`] has bound the session environment. Callers
/// must run this inside [`super::git::with_git_env`]: git has no implicit
/// environment of its own.
pub fn create_with_manager(
    manager: &WorktreeManager,
    conversation_id: &str,
    source_workspace: &str,
    base: Option<&str>,
    keep_owner: impl FnMut(&str) -> bool,
) -> Result<ManagedWorktree> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        bail!("缺少会话 id，无法绑定 worktree");
    }
    let source = source_workspace.trim();
    if source.is_empty() {
        bail!("请先选择项目目录，再创建 worktree");
    }
    // Local sources are host paths. Guest `~/.pointer/...` sources run only while
    // [`super::git::with_git_env`] has bound the session environment.
    let created = manager.create(&CreateWorktree {
        source_cwd: PathBuf::from(source),
        base: base.map(str::to_owned),
    })?;
    manager.bind_thread(&created.root, conversation_id)?;

    if manager.settings().auto_cleanup_enabled {
        let keep = manager.settings().keep_count;
        if let Err(error) = manager.prune(&created.source_root, keep, keep_owner) {
            // Cleanup is best-effort: a failed prune must never fail the create.
            log::warn!("worktree: prune after create failed: {error:#}");
        }
    }

    Ok(created)
}

/// Resolve the Environment-namespace source path for a conversation.
fn resolve_source_for_conversation(
    conversation_id: &str,
    hint: Option<&str>,
) -> Result<String> {
    if let Ok(store) = crate::conversation_store::global_store() {
        if let Ok(workspace) = store.workspace_root(conversation_id) {
            let trimmed = workspace.trim();
            if !trimmed.is_empty() {
                log::info!(
                    "worktree: source from conversation store conversation={conversation_id} path={trimmed}"
                );
                return Ok(trimmed.to_string());
            }
        }
    }
    if let Some(hint) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        log::info!(
            "worktree: source from client hint conversation={conversation_id} path={hint}"
        );
        return Ok(hint.to_string());
    }
    bail!("请先选择项目目录，再创建 worktree");
}

fn manager_for_conversation(conversation_id: &str) -> Result<WorktreeManager> {
    let uid = crate::conversation_store::global_store()?.session_user_id(conversation_id)?;
    // Sandbox users: keep managed trees under the user data volume so guest
    // path `~/.pointer/worktrees/...` stays consistent. Local keeps app_data/worktrees.
    // 档位解析失败不能退回 local：那会把沙箱会话的托管 checkout 建到宿主目录。
    let cfg = crate::env::provider::ProviderConfig::from_env()?;
    let is_sandbox = cfg
        .resolve(if uid.trim().is_empty() {
            None
        } else {
            Some(uid.as_str())
        })?
        .tier
        != crate::env::provider::Tier::Local;
    if is_sandbox {
        let data = crate::user_data_paths::user_data_host_root(&uid, conversation_id)?;
        let root = data.join("worktrees");
        // 用户数据卷的目录由会话环境建：宿主路径先翻成 guest（`~/.pointer/worktrees`），
        // 再让容器里的环境落盘；宿主路径只留给后面在宿主上跑的 git 用。
        let env = crate::env::session_env::env_for_conversation(conversation_id).ok_or_else(|| {
            anyhow::anyhow!(
                "沙箱会话还没有执行环境，无法准备 worktree 根（conversation={conversation_id}）"
            )
        })?;
        let guest = env.path_map().to_agent(&root).with_context(|| {
            format!("worktree 根不在会话挂载表内: {}", root.display())
        })?;
        env.create_dir_all(&guest)
            .with_context(|| format!("无法在会话环境里创建 worktree 根: {}", guest.display()))?;
        return Ok(WorktreeManager::with_root(root));
    }
    WorktreeManager::for_app()
}

/// Managed checkouts that belong to the repository of `source_workspace`.
pub fn list_for_workspace(source_workspace: &str) -> Result<Vec<ManagedWorktree>> {
    let source = source_workspace.trim();
    if source.is_empty() {
        bail!("缺少项目目录，无法列出 worktree");
    }
    if crate::workspace_resolve::looks_like_sandbox_guest_path(source) {
        bail!("沙箱项目的 worktree 需要在会话环境里列出");
    }
    let manager = WorktreeManager::for_app()?;
    // Local tier: the checkout lives on the host, so bind host git explicitly.
    with_git_env(host_env(), || manager.list(&PathBuf::from(source)))
}

/// Remove one managed checkout; refuses uncommitted or ignored content.
pub fn remove_for_workspace(source_workspace: &str, root: &str) -> Result<()> {
    let source = source_workspace.trim();
    if source.is_empty() || root.trim().is_empty() {
        bail!("缺少项目目录或 worktree 路径");
    }
    if crate::workspace_resolve::looks_like_sandbox_guest_path(source)
        || crate::workspace_resolve::looks_like_sandbox_guest_path(root)
    {
        bail!("沙箱项目的 worktree 需要在会话环境里删除");
    }
    let manager = WorktreeManager::for_app()?;
    // Local tier: the checkout lives on the host, so bind host git explicitly.
    with_git_env(host_env(), || {
        manager.remove(&PathBuf::from(source), &PathBuf::from(root.trim()))
    })
}

/// Describe `workspace_root` when it is a linked worktree.
///
/// Guest `~/.pointer/...` paths run git in the conversation's session environment.
pub fn inspect_workspace(
    workspace_root: &str,
    conversation_id: Option<&str>,
) -> Result<Option<WorktreeInfo>> {
    let path = workspace_root.trim();
    if path.is_empty() {
        return Ok(None);
    }
    let path_buf = PathBuf::from(path);
    if !crate::workspace_resolve::looks_like_sandbox_guest_path(path) {
        // Local tier: the checkout lives on the host, so bind host git explicitly.
        return with_git_env(host_env(), || super::inspect(&path_buf));
    }
    let conversation_id = conversation_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("沙箱工作区需要会话才能检查 worktree"))?;
    let env = crate::env::session_env::env_for_conversation(conversation_id).ok_or_else(|| {
        anyhow::anyhow!("沙箱会话还没有执行环境，无法检查 worktree（conversation={conversation_id}）")
    })?;
    if env.path_map().is_host_passthrough() {
        bail!("沙箱会话的执行环境不可用，无法检查 worktree");
    }
    log::info!(
        "worktree: inspect via session environment conversation={conversation_id} path={path}"
    );
    let env: Arc<dyn crate::env::Environment> = env;
    with_git_env(env, || {
        super::inspect_with_root(&path_buf, Some(std::path::Path::new("/home/pointer/.pointer/worktrees")))
    })
}

/// Remove the managed worktree that belongs to a conversation that is going away.
///
/// Returns the removed root when a tree was actually deleted. Deliberately quiet
/// about non-worktree workspaces (projects, sandboxes, already-deleted trees).
/// A tree owned by a different conversation is never touched; a tree with
/// uncommitted or ignored content is refused by [`WorktreeManager::remove`] and
/// the error is returned so the caller can keep the conversation deletion and log.
pub fn remove_for_conversation(
    conversation_id: &str,
    workspace_root: &str,
) -> Result<Option<PathBuf>> {
    if crate::workspace_resolve::looks_like_sandbox_guest_path(workspace_root) {
        let env = crate::env::session_env::env_for_conversation(conversation_id).ok_or_else(|| {
            anyhow::anyhow!(
                "沙箱会话还没有执行环境，无法删除 worktree（conversation={conversation_id}）"
            )
        })?;
        if env.path_map().is_host_passthrough() {
            bail!("沙箱会话的执行环境不可用，无法删除 worktree");
        }
        log::info!(
            "worktree: remove via session environment conversation={conversation_id} path={workspace_root}"
        );
        let manager = WorktreeManager::with_root(PathBuf::from("/home/pointer/.pointer/worktrees"));
        let env: Arc<dyn crate::env::Environment> = env;
        return with_git_env(env, || {
            remove_for_conversation_with_manager(&manager, conversation_id, workspace_root)
        });
    }
    let manager = WorktreeManager::for_app()?;
    // Local tier: the checkout lives on the host, so bind host git explicitly.
    with_git_env(host_env(), || {
        remove_for_conversation_with_manager(&manager, conversation_id, workspace_root)
    })
}

/// Same as [`remove_for_conversation`] with an explicit manager (tests).
pub fn remove_for_conversation_with_manager(
    manager: &WorktreeManager,
    conversation_id: &str,
    workspace_root: &str,
) -> Result<Option<PathBuf>> {
    let conversation_id = conversation_id.trim();
    let path = workspace_root.trim();
    if conversation_id.is_empty() || path.is_empty() {
        return Ok(None);
    }
    let root = PathBuf::from(path);
    // 缺少绑定环境时向上报错：静默跳过会留下一个删不掉的 checkout。
    if !manager.is_managed_path(&root)? {
        return Ok(None);
    }
    // Never delete a checkout another conversation owns.
    if let Some(owner) = manager.owner(&root)? {
        if owner != conversation_id {
            log::info!(
                "worktree: {} belongs to {owner}, not {conversation_id}; leaving it",
                root.display()
            );
            return Ok(None);
        }
    }
    let Some(info) = super::inspect(&root)? else {
        // The checkout is already gone from disk.
        return Ok(None);
    };
    manager.remove(&info.source_root, &root)?;
    Ok(Some(info.root))
}

/// Fail-safe: an unreadable store keeps the checkout instead of deleting it.

/// Sandbox-tier conversations must not create worktrees from a client-supplied
/// host path. The source must later come from the Environment project path.
///
/// Fail-closed: if the tier cannot be determined (unreadable identity, unreadable
/// or unresolvable environment config) the client path is **rejected** instead of
/// allowed. A normal local deployment resolves to `local` and is unaffected.
fn reject_client_host_source_for_sandbox(conversation_id: &str, source: &str) -> Result<()> {
    let session_user_id =
        crate::conversation_store::global_store()?.session_user_id(conversation_id)?;
    let tier = source_guard_tier(
        crate::env::provider::ProviderConfig::from_env(),
        &session_user_id,
    )
    .with_context(|| format!("校验 worktree 来源 conversation={conversation_id}"))?;
    if tier == crate::env::provider::Tier::Local {
        return Ok(());
    }
    log::warn!(
        "worktree: rejected host source for sandbox conversation conversation_id={conversation_id} tier={} source={source}",
        tier.as_str()
    );
    bail!("沙箱会话不能使用宿主路径创建 worktree，请选择沙箱内的项目目录");
}

/// 守卫用档位。配置读不出 / 解析不出 → `Err`，由调用方拒绝（fail-closed），
/// 不再当成 `local` 放行。
fn source_guard_tier(
    cfg: anyhow::Result<crate::env::provider::ProviderConfig>,
    session_user_id: &str,
) -> Result<crate::env::provider::Tier> {
    let cfg = cfg.context("读取执行环境配置")?;
    let uid = session_user_id.trim();
    Ok(cfg
        .resolve(if uid.is_empty() { None } else { Some(uid) })
        .context("解析执行档位")?
        .tier)
}

fn conversation_still_exists(conversation_id: &str) -> bool {
    crate::conversation_store::global_store()
        .ok()
        .and_then(|store| store.conversation_exists(conversation_id).ok())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::test_support::{init_repo, with_host_git};
    use crate::worktree::WorktreeSettings;
    use std::time::Duration;

    fn manager_keeping(temp: &tempfile::TempDir, keep: usize) -> WorktreeManager {
        let mut settings = WorktreeSettings::with_root(temp.path().join("managed"));
        settings.keep_count = keep;
        WorktreeManager::new(settings)
    }

    /// 守卫拿不到档位时必须拒绝（fail-closed），不能当成 `local` 放行。
    #[test]
    fn source_guard_reports_unknown_tier_instead_of_allowing() {
        let error = source_guard_tier(
            Err(anyhow::anyhow!("bad environment config")),
            "portal:fanwei1",
        )
        .expect_err("unknown tier must reject the client host path, not allow it");
        assert!(
            format!("{error:#}").contains("bad environment config"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn create_binds_the_conversation_to_the_checkout() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = manager_keeping(&temp, 15);
            let created = create_with_manager(
                &manager,
                "conv-a",
                repo.to_str().unwrap(),
                None,
                |_| false,
            )
            .unwrap();
            assert!(created.cwd.is_dir());
            assert_eq!(manager.owner(&created.root).unwrap().as_deref(), Some("conv-a"));
            assert_eq!(created.base.as_deref(), Some("HEAD"));
        });
    }

    #[test]
    fn create_rejects_blank_ids_and_paths() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = manager_keeping(&temp, 15);
            assert!(create_with_manager(&manager, "  ", repo.to_str().unwrap(), None, |_| false)
                .is_err());
            assert!(create_with_manager(&manager, "conv-a", "  ", None, |_| false).is_err());
        });
    }

    /// A local-tier entry point binds host git; without a binding the helpers
    /// refuse to run instead of silently falling back to the host.
    #[test]
    fn unbound_git_is_an_error() {
        let (temp, repo) = init_repo();
        let manager = manager_keeping(&temp, 15);
        let error = create_with_manager(&manager, "conv-a", repo.to_str().unwrap(), None, |_| false)
            .expect_err("unbound git must fail");
        assert!(
            format!("{error:#}").contains("绑定的执行环境"),
            "{error:#}"
        );
    }

    #[test]
    fn prune_keeps_the_newest_plus_checkouts_with_live_conversations() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            // keep=1 with the same liveness probe on every create: the newest checkout
            // survives by count, the middle one is pruned, and the oldest survives
            // because its conversation is still alive.
            let manager = manager_keeping(&temp, 1);
            let source = repo.to_str().unwrap().to_owned();
            let live = |owner: &str| owner == "conv-a";

            let oldest = create_with_manager(&manager, "conv-a", &source, None, live).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            let middle = create_with_manager(&manager, "conv-b", &source, None, live).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            let newest = create_with_manager(&manager, "conv-c", &source, None, live).unwrap();

            assert!(oldest.root.exists(), "live conversation keeps its checkout");
            assert!(!middle.root.exists(), "unowned old checkout is pruned");
            assert!(newest.root.exists(), "newest checkout is kept by count");
        });
    }

    #[test]
    fn remove_for_conversation_deletes_the_owned_checkout() {
        let _data = crate::test_support::isolate_app_data_dir();
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = manager_keeping(&temp, 15);
            let created =
                create_with_manager(&manager, "conv-a", repo.to_str().unwrap(), None, |_| false)
                    .unwrap();

            let removed = remove_for_conversation_with_manager(
                &manager,
                "conv-a",
                created.cwd.to_str().unwrap(),
            )
            .unwrap();
            assert_eq!(removed.as_deref(), Some(created.root.as_path()));
            assert!(!created.root.exists());
        });
    }

    #[test]
    fn remove_for_conversation_skips_other_owners_and_plain_directories() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = manager_keeping(&temp, 15);
            let created =
                create_with_manager(&manager, "conv-a", repo.to_str().unwrap(), None, |_| false)
                    .unwrap();

            // Another conversation must not be able to delete this checkout.
            assert!(remove_for_conversation_with_manager(
                &manager,
                "conv-b",
                created.cwd.to_str().unwrap()
            )
            .unwrap()
            .is_none());
            assert!(created.root.exists());

            // A plain project directory is never touched.
            assert!(remove_for_conversation_with_manager(
                &manager,
                "conv-a",
                repo.to_str().unwrap()
            )
            .unwrap()
            .is_none());
            assert!(repo.exists());
        });
    }

    #[test]
    fn remove_for_conversation_refuses_uncommitted_changes() {
        let _data = crate::test_support::isolate_app_data_dir();
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = manager_keeping(&temp, 15);
            let created =
                create_with_manager(&manager, "conv-a", repo.to_str().unwrap(), None, |_| false)
                    .unwrap();
            std::fs::write(created.root.join("README.md"), "dirty").unwrap();

            assert!(remove_for_conversation_with_manager(
                &manager,
                "conv-a",
                created.cwd.to_str().unwrap()
            )
            .is_err());
            assert!(created.root.exists(), "dirty checkout must survive");
        });
    }
}
