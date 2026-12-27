//! 挂载表：宿主目录 → agent 可见路径。
//!
//! headless/desktop 里 agent 只看得见这些位置，其余宿主目录不存在：
//!
//! | 宿主 | guest | 权限 |
//! |---|---|---|
//! | `{base}/{user_key}-home` | `/home/pointer` | rw |
//! | `{app_data}/skills` | `/home/pointer/.pointer/skills/system` | ro（admin 会话 rw） |
//! | `{app_data}/org-skills` | `/home/pointer/.pointer/skills/org` | ro（admin 会话 rw） |
//!
//! 用户数据根就是 home 下的 `.pointer`（`/home/pointer/.pointer`）：宿主 `{…}-home/.pointer`
//! 与容器里的 `/home/pointer/.pointer` 是**同一份目录**，所以只挂 home 一个卷。
//! 容器里的工作区是 `~/.pointer/workspaces` 下用户选中的目录；没有选中目录时是
//! `/home/pointer/.pointer/workspaces/default`。宿主目录不挂进容器。
//! Local 档位不用这份 bind 表（系统/企业技能靠物化）；只在容器内叠只读层。
//! Admin（`is_admin_session`）会话：全部挂载 rw，便于在 org 树内安装 `.venv`。
//! Python 字节码经 `PYTHONPYCACHEPREFIX` 写到 home 下可写缓存，避免只读技能旁建 `__pycache__`。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::pathmap::Mount;
use crate::user_data_paths::user_home_host;

/// Data root directory name under the user home (host and guest).
pub const POINTER_DIR: &str = ".pointer";
pub const GUEST_HOME: &str = "/home/pointer";
pub const GUEST_SKILLS: &str = "/skills";
pub const GUEST_PLUGINS: &str = "/plugins";
/// Default project cwd under the workspaces catalog (not the catalog root itself).
pub const GUEST_DEFAULT_WORKSPACE: &str = crate::workspace_resolve::SANDBOX_DEFAULT_WORKSPACE;
/// Guest overlay for bundled system skills (read-only on top of home).
pub const GUEST_SYSTEM_SKILLS: &str = "/home/pointer/.pointer/skills/system";
/// Guest overlay for enterprise org skills cache (read-only on top of home).
pub const GUEST_ORG_SKILLS: &str = "/home/pointer/.pointer/skills/org";
/// Guest overlay for enterprise org connector packages (read-only on top of home).
pub const GUEST_ORG_CONNECTORS: &str = "/home/pointer/.pointer/connectors/org";
/// Guest overlay for bundled system connectors (always read-only on top of home).
pub const GUEST_SYSTEM_CONNECTORS: &str = "/home/pointer/.pointer/connectors/system";
pub const DEFAULT_WORKSPACE_SLUG: &str = "default";

/// Layout directories created under the host data root (`{home}/.pointer`).
pub const DATA_LAYOUT_DIRS: &[&str] = &[
    "workspaces",
    "workspaces/default",
    "worktrees",
    "attachments",
    "media/chat",
    "media/generated",
    "captures",
    "memories",
    "turn-baselines",
];

/// 一个技能根：`name` 决定它在沙箱里的挂载点 `/skills/<name>`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoot {
    pub name: String,
    pub path: PathBuf,
}

impl SkillRoot {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
        }
    }
}

/// 会话挂载表构建。
pub struct MountPlan;

impl MountPlan {
    /// 容器档位：system / org 覆盖层是否可写（admin 会话 → rw，便于在 org 树内装
    /// `.venv`；其他用户 → ro）。
    ///
    /// 只服务**容器挂载表**：local 档位已去沙箱，不再有「沙箱读写段」需要判。
    /// 判据是 [`crate::platform_auth::is_admin_session`]（会话票 / `[auth] admins` /
    /// standalone 本地运维会话）；web 请求的会话票经
    /// [`crate::web_request_auth::try_scoped_auth`] 取到。
    pub fn overlays_writable_for(session_user_id: &str) -> bool {
        let ticket_admin = crate::web_request_auth::try_scoped_auth()
            .map(|auth| auth.is_platform_admin())
            .unwrap_or(false);
        crate::platform_auth::is_admin_session(
            ticket_admin,
            crate::deployment_mode::is_standalone(),
            Some(session_user_id),
        )
    }

    /// 用户级 home/data；容器内再把 system / org skills 只读盖到 home 下对应桶。
    ///
    /// `users_root` 是 `{系统目录}/users`（或部署指定的用户根）。
    /// `skill_roots` 保留参数以兼容旧调用，不再单独挂 `/skills/<name>`。
    pub fn for_session(
        users_root: &Path,
        session_user_id: &str,
        conversation_id: &str,
        _skill_roots: &[SkillRoot],
    ) -> Result<Vec<Mount>> {
        Self::for_session_with_plugins(
            users_root,
            session_user_id,
            conversation_id,
            &[],
            None,
            None,
        )
    }

    /// Same as [`Self::for_session`]. Plugin roots are not mounted separately;
    /// system and org skills are overlaid under home (`:ro` unless admin).
    ///
    /// `workspace_root` is ignored (legacy client host project path).
    pub fn for_session_with_plugins(
        users_root: &Path,
        session_user_id: &str,
        conversation_id: &str,
        _skill_roots: &[SkillRoot],
        _plugin_root: Option<&Path>,
        workspace_root: Option<&Path>,
    ) -> Result<Vec<Mount>> {
        // 容器档位：admin 会话把 system / org 覆盖层挂成 rw（便于在 org 树内装
        // `.venv`），其他用户只读。这个判定只服务容器挂载表——local 档位已去沙箱，
        // 不再有「沙箱读写段」需要它。
        let overlays_writable = Self::overlays_writable_for(session_user_id);
        Self::for_session_with_options(
            users_root,
            session_user_id,
            conversation_id,
            workspace_root,
            overlays_writable,
        )
    }

    /// Build mounts; when `overlays_writable` every mount is rw (admin skill maintainer).
    pub fn for_session_with_options(
        users_root: &Path,
        session_user_id: &str,
        conversation_id: &str,
        workspace_root: Option<&Path>,
        overlays_writable: bool,
    ) -> Result<Vec<Mount>> {
        if let Some(project) = workspace_root.filter(|dir| dir.is_dir()) {
            log::info!(
                "mounts: ignoring client host project mount source host={} conversation={}",
                project.display(),
                conversation_id
            );
        }

        let home_host = user_home_host(users_root, session_user_id, conversation_id)?;
        // 数据根是 home 下的 `.pointer`：不单独挂卷，容器里就是 `/home/pointer/.pointer`。
        let data_host = home_host.join(POINTER_DIR);
        std::fs::create_dir_all(&home_host)
            .with_context(|| format!("create home {}", home_host.display()))?;
        // Writable Python bytecode cache (skills on ro overlays cannot write __pycache__).
        let pycache = home_host.join(".cache").join("pycache");
        if let Err(err) = std::fs::create_dir_all(&pycache) {
            log::warn!(
                "mounts: ensure PYTHONPYCACHEPREFIX dir {}: {err}",
                pycache.display()
            );
        }
        ensure_data_layout(&data_host)?;

        let overlay_ro = !overlays_writable;
        if overlays_writable {
            log::info!(
                "mounts: admin session — all overlays writable user={}",
                crate::user_key::user_key(session_user_id)
            );
        }

        let mut mounts = vec![Mount::new(home_host.clone(), GUEST_HOME, false)];
        // Container sessions only: overlay shared skill trees on top of home.
        // LocalEnv does not consume this bind table.
        push_skills_overlay(
            &mut mounts,
            &home_host,
            "system",
            GUEST_SYSTEM_SKILLS,
            crate::skills::external::system_skills_dir(),
            overlay_ro,
        );
        push_skills_overlay(
            &mut mounts,
            &home_host,
            "org",
            GUEST_ORG_SKILLS,
            crate::skills::external::org_skills_cache_dir(),
            overlay_ro,
        );
        // 企业共享连接器包：只读 overlay 叠到 `~/.pointer/connectors/org`。
        push_connectors_overlay(
            &mut mounts,
            &home_host,
            crate::connectors::registry::ORG_BUCKET,
            GUEST_ORG_CONNECTORS,
            crate::connectors::registry::shared_org_packages_dir(),
            overlay_ro,
        );
        // 随包系统连接器：始终只读 overlay 叠到 `~/.pointer/connectors/system`。
        push_connectors_overlay(
            &mut mounts,
            &home_host,
            crate::connectors::registry::SYSTEM_BUCKET,
            GUEST_SYSTEM_CONNECTORS,
            crate::connectors::registry::shared_system_connectors_dir(),
            true,
        );
        Ok(mounts)
    }

    /// 只读技能根（`/skills/**`），供凭证检查 / 发布前扫描使用。
    pub fn skill_mounts(mounts: &[Mount]) -> Vec<&Mount> {
        mounts.iter().filter(|m| m.read_only).collect()
    }
}

fn push_connectors_overlay(
    mounts: &mut Vec<Mount>,
    home_host: &Path,
    bucket: &str,
    guest: &str,
    host: Result<PathBuf>,
    read_only: bool,
) {
    match host {
        Ok(host_dir) if host_dir.is_dir() => {
            let overlay_dir = home_host
                .join(POINTER_DIR)
                .join("connectors")
                .join(bucket);
            if let Err(err) = std::fs::create_dir_all(&overlay_dir) {
                log::warn!(
                    "mounts: ensure {bucket} connectors overlay dir {}: {err}",
                    overlay_dir.display()
                );
            }
            let mode = if read_only { "read-only" } else { "read-write" };
            log::info!(
                "mounts: {bucket} connectors {mode} overlay host={} guest={}",
                host_dir.display(),
                guest
            );
            mounts.push(Mount::new(host_dir, guest, read_only));
        }
        Ok(path) => log::warn!(
            "mounts: {bucket} connectors dir missing, skip overlay path={}",
            path.display()
        ),
        Err(err) => log::warn!(
            "mounts: resolve {bucket} connectors dir failed, skip overlay: {err:#}"
        ),
    }
}

fn push_skills_overlay(
    mounts: &mut Vec<Mount>,
    home_host: &Path,
    bucket: &str,
    guest: &str,
    host: Result<PathBuf>,
    read_only: bool,
) {
    match host {
        Ok(host_dir) if host_dir.is_dir() => {
            let overlay_dir = home_host.join(".pointer").join("skills").join(bucket);
            if let Err(err) = std::fs::create_dir_all(&overlay_dir) {
                log::warn!(
                    "mounts: ensure {bucket} skills overlay dir {}: {err}",
                    overlay_dir.display()
                );
            }
            let mode = if read_only { "read-only" } else { "read-write" };
            log::info!(
                "mounts: {bucket} skills {mode} overlay host={} guest={}",
                host_dir.display(),
                guest
            );
            mounts.push(Mount::new(host_dir, guest, read_only));
        }
        Ok(path) => log::warn!(
            "mounts: {bucket} skills dir missing, skip overlay path={}",
            path.display()
        ),
        Err(err) => log::warn!(
            "mounts: resolve {bucket} skills dir failed, skip overlay: {err:#}"
        ),
    }
}

/// Host volume directory names for this identity.
///
/// Authenticated users share one home/data pair. Anonymous sessions stay
/// conversation-scoped so they do not collide on `anon-data`.
pub fn volume_names_for(session_user_id: &str, conversation_id: &str) -> (String, String) {
    if session_user_id.trim().is_empty() {
        let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
        let conv = if conv.is_empty() {
            "session".to_string()
        } else {
            conv
        };
        (format!("anon-{conv}-home"), format!("anon-{conv}-data"))
    } else {
        (
            crate::user_key::home_volume_name(session_user_id),
            crate::user_key::data_volume_name(session_user_id),
        )
    }
}

/// Create the fixed data layout on the host backing directory (`{home}/.pointer`).
pub fn ensure_data_layout(data_host: &Path) -> Result<()> {
    for rel in DATA_LAYOUT_DIRS {
        let path = data_host.join(rel);
        std::fs::create_dir_all(&path)
            .with_context(|| format!("create data layout dir {}", path.display()))?;
    }
    Ok(())
}

/// 挂载表里数据根的**宿主路径**：home 挂载的宿主目录 + `.pointer`。
///
/// 数据根不再是独立挂载点，所以只能从 home 挂载推出来。容器档位下这就是
/// `/home/pointer/.pointer` 的宿主背面。
pub fn data_host_from_mounts(mounts: &[Mount]) -> Result<PathBuf> {
    let home = mounts
        .iter()
        .find(|mount| mount.guest == Path::new(GUEST_HOME))
        .map(|mount| mount.host.clone())
        .ok_or_else(|| anyhow::anyhow!("挂载计划里没有 home 对应的宿主目录"))?;
    Ok(home.join(POINTER_DIR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::pathmap::PathMap;

    fn roots() -> Vec<SkillRoot> {
        vec![
            SkillRoot::new("user", "/home/me/.pointer/skills"),
            SkillRoot::new("bundled", "/app/bundled/skills"),
        ]
    }

    #[test]
    fn session_plan_mounts_only_home_and_optional_skill_overlays() {
        let dir = tempfile::tempdir().unwrap();
        let mounts = MountPlan::for_session(dir.path(), "alice", "c-1", &roots()).unwrap();
        assert_eq!(mounts[0].guest, PathBuf::from(GUEST_HOME));
        assert!(!mounts[0].read_only);
        assert!(mounts[0].host.ends_with("home"));
        // 数据根在 home 里，不再是独立挂载点。
        let data_host = data_host_from_mounts(&mounts).expect("data host");
        assert_eq!(data_host, mounts[0].host.join(POINTER_DIR));
        assert!(data_host.join("workspaces").is_dir());
        assert!(data_host.join("workspaces").join(DEFAULT_WORKSPACE_SLUG).is_dir());
        assert!(data_host.join("memories").is_dir());
        assert!(
            mounts.iter().all(|m| m.guest != Path::new(crate::workspace_resolve::SANDBOX_DATA_ROOT)),
            "数据根不单独挂载"
        );
        let system = mounts.iter().find(|m| m.guest == *GUEST_SYSTEM_SKILLS);
        if let Some(system) = system {
            assert!(system.read_only, "system skills overlay must be read-only");
            assert!(system.host.is_dir());
        }
        let org = mounts.iter().find(|m| m.guest == *GUEST_ORG_SKILLS);
        if let Some(org) = org {
            assert!(org.read_only, "org skills overlay must be read-only");
            assert!(org.host.is_dir());
        }
        assert!(
            mounts.iter().filter(|m| !m.read_only).count() == 1,
            "only home is writable"
        );
    }

    /// 系统连接器覆盖层：即使 admin 会话（其它覆盖层 rw），`connectors/system` 也始终只读。
    #[test]
    fn system_connectors_overlay_is_always_read_only() {
        let _app = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        std::fs::create_dir_all(app.path().join("system-connectors").join("pointer-admin"))
            .unwrap();
        let users = tempfile::tempdir().unwrap();
        for writable in [false, true] {
            let mounts = MountPlan::for_session_with_options(
                users.path(),
                "alice",
                "c-1",
                None,
                writable,
            )
            .unwrap();
            let system = mounts
                .iter()
                .find(|m| m.guest == *GUEST_SYSTEM_CONNECTORS)
                .expect("system connectors overlay");
            assert!(
                system.read_only,
                "系统连接器覆盖层必须只读（overlays_writable={writable}）"
            );
            assert!(system.host.ends_with("system-connectors"));
        }
    }

    #[test]
    fn admin_overlays_are_writable() {
        let _app = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let skills = app.path().join("skills");
        let org = app.path().join("org-skills");
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::create_dir_all(&org).unwrap();

        let users = tempfile::tempdir().unwrap();
        let mounts = MountPlan::for_session_with_options(
            users.path(),
            "alice",
            "c-1",
            None,
            true,
        )
        .unwrap();
        assert!(mounts.iter().all(|m| !m.read_only), "admin: every mount rw");
        let org_m = mounts
            .iter()
            .find(|m| m.guest == *GUEST_ORG_SKILLS)
            .expect("org overlay");
        assert!(!org_m.read_only);
    }

    #[test]
    fn session_plan_overlays_follow_admin_session_rules() {
        // 容器挂载表：standalone 的本地运维会话（admin）→ 覆盖层 rw；普通 SSO 用户 → ro。
        let _app = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        std::fs::create_dir_all(app.path().join("skills")).unwrap();
        std::fs::create_dir_all(app.path().join("org-skills")).unwrap();

        let prev = std::env::var("POINTER_DEPLOYMENT_MODE").ok();
        std::env::set_var("POINTER_DEPLOYMENT_MODE", "standalone");
        crate::deployment_mode::init_from_env();

        let users = tempfile::tempdir().unwrap();
        let admin = MountPlan::for_session_with_plugins(
            users.path(),
            crate::local_auth::local_user_id(),
            "c-1",
            &[],
            None,
            None,
        )
        .unwrap();
        assert!(admin.iter().all(|m| !m.read_only), "admin：覆盖层可写");

        let member = MountPlan::for_session_with_plugins(
            users.path(),
            "dingtalk:member-1",
            "c-2",
            &[],
            None,
            None,
        )
        .unwrap();
        let org = member
            .iter()
            .find(|m| m.guest == *GUEST_ORG_SKILLS)
            .expect("org overlay");
        assert!(org.read_only, "普通用户：org 覆盖层只读");

        match prev {
            Some(v) => std::env::set_var("POINTER_DEPLOYMENT_MODE", v),
            None => std::env::remove_var("POINTER_DEPLOYMENT_MODE"),
        }
        crate::deployment_mode::init_from_env();
    }

    #[test]
    fn authenticated_user_shares_data_across_conversations() {
        let dir = tempfile::tempdir().unwrap();
        let a = MountPlan::for_session(dir.path(), "alice", "c-1", &[]).unwrap();
        let b = MountPlan::for_session(dir.path(), "alice", "c-2", &[]).unwrap();
        assert_eq!(a[0].host, b[0].host, "home 跨会话共享");
        assert_eq!(
            data_host_from_mounts(&a).unwrap(),
            data_host_from_mounts(&b).unwrap(),
            "data 跨会话共享"
        );
    }

    #[test]
    fn anonymous_sessions_get_isolated_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let a = MountPlan::for_session(dir.path(), "", "c-1", &[]).unwrap();
        let b = MountPlan::for_session(dir.path(), "", "c-2", &[]).unwrap();
        assert_ne!(a[0].host, b[0].host);
        assert_ne!(
            data_host_from_mounts(&a).unwrap(),
            data_host_from_mounts(&b).unwrap()
        );
        assert!(a[0].host.to_string_lossy().contains("anon"));
    }

    #[test]
    fn different_users_are_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let a = MountPlan::for_session(dir.path(), "alice", "c-1", &[]).unwrap();
        let b = MountPlan::for_session(dir.path(), "bob", "c-1", &[]).unwrap();
        assert_ne!(a[0].host, b[0].host);
        assert_ne!(
            data_host_from_mounts(&a).unwrap(),
            data_host_from_mounts(&b).unwrap()
        );
    }

    #[test]
    fn path_map_translates_data_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mounts = MountPlan::for_session(dir.path(), "alice", "c-1", &roots()).unwrap();
        let map = PathMap::new(mounts);
        let guest = PathBuf::from(crate::workspace_resolve::SANDBOX_DEFAULT_WORKSPACE);
        let host = map.to_host(&guest).expect("to_host");
        assert!(
            host.ends_with("workspaces/default") || host.ends_with("workspaces\\default")
        );
        assert!(
            host.starts_with(dir.path().canonicalize().unwrap()),
            "{host:?}"
        );
        assert_eq!(map.to_agent(&host).expect("to_agent"), guest);
        assert!(map
            .to_host(Path::new("/root/.local/share/PointerApp/secret"))
            .is_err());
    }

    #[test]
    fn client_host_project_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let mounts = MountPlan::for_session_with_plugins(
            dir.path(),
            "alice",
            "c-1",
            &[],
            None,
            Some(project.path()),
        )
        .unwrap();
        assert!(mounts.iter().any(|m| m.guest == Path::new(GUEST_HOME)));
        assert!(!mounts.iter().any(|m| m.host == project.path()));
    }

    #[test]
    fn plugin_root_is_not_mounted() {
        let dir = tempfile::tempdir().unwrap();
        let plugins = dir.path().join("plugins");
        std::fs::create_dir_all(plugins.join("demo")).unwrap();
        let mounts = MountPlan::for_session_with_plugins(
            dir.path(),
            "alice",
            "c-1",
            &roots(),
            Some(&plugins),
            None,
        )
        .unwrap();
        assert!(mounts
            .iter()
            .all(|m| m.guest != *GUEST_PLUGINS));
        assert_eq!(
            mounts.iter().filter(|m| !m.read_only).count(),
            1,
            "home writable; plugins not mounted"
        );
    }

    #[test]
    fn volume_names_are_envd_safe() {
        let (home, data) = volume_names_for("alice@x.com", "c-1");
        assert!(crate::user_key::is_volume_safe_name(&home));
        assert!(crate::user_key::is_volume_safe_name(&data));
        assert!(!home.contains('@'));
    }
}
