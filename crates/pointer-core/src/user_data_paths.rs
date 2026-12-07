//! Per-user home and data directories.
//!
//! The system directory stays `{app data}`. Each Pointer account gets
//! `{app data}/users/{user_key}/home` and `.../data`. Anonymous sessions use
//! `{app data}/users/anon/{conversation}`. Feature code joins the relative
//! segment onto `Environment::home_root` / `data_root` after the session
//! environment exists. These helpers only resolve the host backing tree.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::env::mounts::ensure_data_layout;
use crate::user_key::user_key;

/// Which of the two writable roots a stored path belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserRootKind {
    Home,
    Data,
}

/// Root plus a relative segment. This is the shape stored in shared databases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRelPath {
    pub root: UserRootKind,
    pub rel: PathBuf,
}

impl UserRelPath {
    pub fn new(root: UserRootKind, rel: impl AsRef<Path>) -> Result<Self> {
        let rel = normalize_rel(rel.as_ref())?;
        Ok(Self { root, rel })
    }

    pub fn join_host(&self, home: &Path, data: &Path) -> PathBuf {
        match self.root {
            UserRootKind::Home => home.join(&self.rel),
            UserRootKind::Data => data.join(&self.rel),
        }
    }

    /// Stored form: `home:relative/path` or `data:relative/path`.
    pub fn encode(&self) -> String {
        let kind = match self.root {
            UserRootKind::Home => "home",
            UserRootKind::Data => "data",
        };
        format!("{kind}:{}", self.rel.to_string_lossy().replace('\\', "/"))
    }

    /// Parse a stored root + relative segment. Host absolute paths fail.
    pub fn decode(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if is_host_absolute(raw) {
            bail!("宿主绝对路径不能作为用户路径");
        }
        let (kind, rel) = raw
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("用户路径缺少根类型"))?;
        let root = match kind {
            "home" => UserRootKind::Home,
            "data" => UserRootKind::Data,
            _ => bail!("未知的用户路径根: {kind}"),
        };
        Self::new(root, rel)
    }
}

/// A host absolute path. These must not be opened from a stored user path.
pub fn is_host_absolute(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && Path::new(trimmed).is_absolute()
}

/// `{app data}/users`, or `{volume}/users` when a deployment overrides the volume root.
pub fn users_root() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?.join("users"))
}

pub fn users_root_under(base: &Path) -> PathBuf {
    base.join("users")
}

/// 已知用户：`{app_data}/users/*` 下的目录名（`user_key` 形态）。
///
/// 后台循环（MCP watchdog 的插件段 / 技能库 curator）没有会话上下文，但需要按用户
/// 遍历，所以只能从磁盘上看「有哪些用户树」。目录名就是 [`crate::user_key::user_key`]
/// 的结果，而它对 key 形态的输入幂等，因此把它当会话用户 id 交给
/// [`crate::user_ctx::get_or_create`] 会解析回同一棵树（同 home / data / scope）。
///
/// 只读：不建目录、不写任何登记表。`anon` 是匿名会话的共享桶（其下还有会话层），
/// 不属于任何登录用户，跳过。
///
/// local 档位不建 per-user 树，磁盘上不会有这些账号：所以除了扫盘，还要把
/// 「会解析成 local 的账号」并进来（[`local_tier_operators`]），否则后台循环会
/// 静默遍历到 0 个用户。
pub fn known_users() -> Result<Vec<String>> {
    let root = users_root()?;
    let mut users = Vec::new();
    if root.is_dir() {
        for entry in std::fs::read_dir(&root).with_context(|| format!("read {}", root.display()))? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name == crate::user_key::ANON_USER_KEY || name.starts_with('.') {
                continue;
            }
            users.push(name.to_string());
        }
    }
    users.sort();
    users.dedup();
    // local 档位不建 per-user 树（共用宿主目录），磁盘上看不到这些账号；后台循环
    // （MCP watchdog / 技能 curator）却要按用户遍历。档位判据在
    // [`crate::env::tier_for_user`]，这里只把「会解析成 local 的账号」补进来：
    // standalone 的本地操作者 + `[environment.accounts]` 里写死 local 的账号 +
    // admin 名单（`admin_tier = "local"` 时）。
    for uid in local_tier_operators() {
        let key = user_key(&uid);
        if key.is_empty() || key == crate::user_key::ANON_USER_KEY {
            continue;
        }
        if !users.iter().any(|known| known == &key) {
            users.push(key);
        }
    }
    users.sort();
    users.dedup();
    Ok(users)
}

/// 会解析成 local 档位、因而**没有** per-user 树的账号 id。
///
/// 只回答「谁是 local 档位的操作者」，不建目录、不读会话库：配置来源与
/// [`crate::env::tier_for_user`] 同源（`ProviderConfig`）。
fn local_tier_operators() -> Vec<String> {
    let Ok(cfg) = crate::env::provider::ProviderConfig::from_env() else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    if crate::deployment_mode::is_standalone() {
        ids.push(crate::platform_auth::LOCAL_USER_ID.to_string());
    }
    for (uid, tier) in &cfg.accounts {
        if *tier == crate::env::provider::Tier::Local {
            ids.push(uid.clone());
        }
    }
    if cfg.admin_tier == crate::env::provider::AdminTier::Local {
        ids.extend(cfg.admins.iter().cloned());
    }
    ids.retain(|uid| !uid.trim().is_empty());
    ids
}

/// Host directory for one identity: `{users}/{user_key}` or `{users}/anon/{conversation}`.
pub fn user_tree_dir(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
) -> Result<PathBuf> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
        if conv.is_empty() {
            bail!("匿名会话缺少会话 id，不能共用用户目录");
        }
        return Ok(users_root.join("anon").join(conv));
    }
    Ok(users_root.join(user_key(uid)))
}

pub fn user_home_host(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
) -> Result<PathBuf> {
    Ok(user_tree_dir(users_root, session_user_id, conversation_id)?.join("home"))
}

pub fn user_data_host(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
) -> Result<PathBuf> {
    Ok(user_tree_dir(users_root, session_user_id, conversation_id)?.join("data"))
}

/// Logged-in users ignore `conversation_id`. Anonymous sessions require it.
pub fn user_home_host_root(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    Ok(user_roots(session_user_id, conversation_id)?.0)
}

pub fn user_data_host_root(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    let root = user_roots(session_user_id, conversation_id)?.1;
    ensure_data_layout(&root)?;
    Ok(root)
}

/// 该用户的宿主两棵树 `(home, data)`。
///
/// - **有身份 + local 档位**：宿主那一套——真实家目录 + 宿主 `{app_data}`，
///   不建 `users/<uid>`。local 按**单机单用户**处理，多个账号共用同一套目录，
///   所以「登录前后」看到的是同一份技能 / 记忆 / 附件。
/// - **其余档位**（headless / desktop 容器）：`users/<user_key>/{home,data}`，
///   容器挂载的就是这两棵宿主目录。
/// - **匿名会话**（空用户 id）：`users/anon/{conversation}`。没有身份就没有
///   「单用户」可言，任何档位都不与登录用户共用一棵树，仍按会话隔离。
///
/// 这是 per-user 路径**唯一**的档位判据：容器挂载计划（`user_home_host` /
/// `ensure_user_layout_at` 这类显式传 `users_root` 的入口）不走这里。
fn user_roots(session_user_id: &str, conversation_id: &str) -> Result<(PathBuf, PathBuf)> {
    let uid = session_user_id.trim();
    if !uid.is_empty() && crate::env::user_tier_is_local(uid) {
        return Ok((
            crate::storage::host_home_dir()?,
            crate::storage::app_data_dir()?,
        ));
    }
    let root = users_root()?;
    Ok((
        user_home_host(&root, uid, conversation_id)?,
        user_data_host(&root, uid, conversation_id)?,
    ))
}

/// Host path of the identity's default project workspace.
///
/// `{app_data}/users/{user_key}/data/workspaces/default` for a signed-in user,
/// `{app_data}/users/anon/{conversation}/data/workspaces/default` when the user
/// id is empty. Pure path math — the directory is **not** created.
///
/// This is the single source of "no project selected" workspace: default
/// project rows, chat-run fallback and sub-agent delegation all derive from it.
/// The guest counterpart inside a container is
/// [`crate::env::mounts::GUEST_DEFAULT_WORKSPACE`].
pub fn default_workspace_host_path(
    session_user_id: &str,
    conversation_id: &str,
) -> Result<PathBuf> {
    let data = user_roots(session_user_id, conversation_id)?.1;
    Ok(crate::workspace_resolve::default_workspace_under_data(&data))
}

/// Same as [`default_workspace_host_path`], creating the directory when missing.
pub fn default_session_workspace(
    session_user_id: &str,
    conversation_id: &str,
) -> Result<PathBuf> {
    let dir = default_workspace_host_path(session_user_id, conversation_id)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建默认工作区 {} 失败", dir.display()))?;
    Ok(dir)
}

/// Logged-in convenience wrapper: the user's default project workspace.
///
/// Anonymous sessions have no user tree — pass the conversation id to
/// [`default_session_workspace`] instead.
pub fn default_user_workspace(session_user_id: &str) -> Result<PathBuf> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        bail!("默认工作区需要会话用户 id");
    }
    default_session_workspace(uid, "")
}

/// Whether `path` is this identity's default project workspace.
///
/// Accepts the host form and the guest form (`/data/workspaces/default`) so the
/// same conversation resolves identically in local and container tiers.
///
/// `Err` when the identity's default workspace cannot be resolved at all
/// (app data unavailable / anonymous conversation without an id): an
/// unresolvable expectation is **not** the same answer as "not the default
/// workspace", and callers must not treat it as one.
pub fn is_default_workspace_path(
    session_user_id: &str,
    conversation_id: &str,
    path: &Path,
) -> Result<bool> {
    let text = path.to_string_lossy();
    let text = text.trim().trim_end_matches(['/', '\\']);
    if text == crate::env::mounts::GUEST_DEFAULT_WORKSPACE {
        return Ok(true);
    }
    let expected = default_workspace_host_path(session_user_id, conversation_id)?;
    if path == expected.as_path() {
        return Ok(true);
    }
    Ok(match (path.canonicalize(), expected.canonicalize()) {
        (Ok(actual), Ok(expected)) => actual == expected,
        _ => false,
    })
}

/// Layout-shape check for a default project workspace under any user tree
/// (`…/users/{user_key}/data/workspaces/default`).
///
/// Used where only the path is available (IM outbound routing).
pub fn looks_like_default_workspace_path(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect();
    if let Some(tail) = parts.len().checked_sub(3).map(|start| &parts[start..]) {
        // 容器 / per-user 形态：`.../users/<key>/data/workspaces/default`
        if tail == ["data", "workspaces", "default"] && parts.contains(&"users") {
            return true;
        }
    }
    // local 档位：默认工作区就是宿主 app data 下那一份（没有 per-user 段），
    // 形状和 `/tmp/workspaces/default` 无法区分，只能和真实路径比。
    let Ok(app_data) = crate::storage::app_data_dir() else {
        return false;
    };
    let expected = crate::workspace_resolve::default_workspace_under_data(&app_data);
    if path == expected {
        return true;
    }
    matches!(
        (path.canonicalize(), expected.canonicalize()),
        (Ok(actual), Ok(expected)) if actual == expected
    )
}

pub fn attachments_host_dir(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    let root = user_data_host_root(session_user_id, conversation_id)?;
    let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
    if conv.is_empty() {
        bail!("attachments require a conversation id");
    }
    let dir = root.join("attachments").join(conv);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create attachments dir {}", dir.display()))?;
    Ok(dir)
}

pub fn media_chat_host_dir(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    conversation_data_dir(session_user_id, conversation_id, &["media", "chat"])
}

pub fn media_generated_host_dir(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    conversation_data_dir(session_user_id, conversation_id, &["media", "generated"])
}

pub fn captures_host_dir(
    session_user_id: &str,
    conversation_id: &str,
    date: &str,
) -> Result<PathBuf> {
    let root = user_data_host_root(session_user_id, conversation_id)?;
    let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
    let day = crate::storage::sanitize_storage_dir_segment(date.trim());
    if conv.is_empty() || day.is_empty() {
        bail!("captures require a conversation id and date");
    }
    let dir = root.join("captures").join(day).join(conv);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create captures dir {}", dir.display()))?;
    Ok(dir)
}

pub fn plugin_data_host_dir(session_user_id: &str, plugin_id: &str) -> Result<PathBuf> {
    let home = user_home_host_root(session_user_id, "")?;
    let id = crate::storage::sanitize_storage_dir_segment(plugin_id.trim());
    if id.is_empty() {
        bail!("plugin id is required");
    }
    let dir = home.join(".pointer").join("plugin-data").join(id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create plugin-data dir {}", dir.display()))?;
    Ok(dir)
}

pub fn memories_host_dir(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    let root = user_data_host_root(session_user_id, conversation_id)?;
    let dir = root.join("memories");
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create memories dir {}", dir.display()))?;
    Ok(dir)
}

pub fn workspace_rel(project_name: &str) -> String {
    let name = crate::storage::sanitize_storage_dir_segment(project_name.trim());
    format!("workspaces/{name}")
}

pub fn worktree_rel(conversation_id: &str) -> String {
    let key = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
    format!("worktrees/{key}")
}

pub fn is_under_user_data_host(host: &Path, session_user_id: &str, conversation_id: &str) -> bool {
    match user_data_host_root(session_user_id, conversation_id) {
        Ok(root) => host.starts_with(&root),
        Err(error) => {
            log::warn!(
                "user data root unavailable user={} conversation={conversation_id}: {error:#}",
                session_user_id.trim()
            );
            false
        }
    }
}

/// Result of creating a user tree and copying install-tree packages once.
#[derive(Debug, Clone)]
pub struct UserLayout {
    pub home: PathBuf,
    pub data: PathBuf,
    pub created_home: bool,
    pub skills_copied: usize,
    pub plugins_copied: usize,
    pub agents_copied: usize,
}

/// 共享技能桶（`skills/system`、`skills/org`）在这棵用户树里的形态。
///
/// 由**调用方**决定，布局函数自己不读全局配置：同一个用户树在 Local 档位是软链，
/// 在沙箱档位是容器挂载点。判据在环境构造层（[`crate::env::skill_bucket_mode_for_user`]），
/// 一处判断，这里只执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillBucketMode {
    /// Local 档位：软链到 `{app_data}` 共享树，字节共享。
    Symlink,
    /// 沙箱档位：真实目录当容器挂载点（内容不在宿主侧这棵树里）。
    MountPoint,
}

impl SkillBucketMode {
    /// 本形态下共享桶是不是挂载点（宿主侧看不见桶里的内容）。
    pub fn is_mount_point(self) -> bool {
        matches!(self, Self::MountPoint)
    }
}

/// Create `home/` and `data/` for this identity and copy install-tree packages
/// into `home/.pointer/.../system` when those names are not already present.
///
/// local 档位（**有身份**）不建 `users/<uid>`，直接返回宿主布局（[`host_layout`]）：
/// 设置页、会话绑定、工作区解析都走这个入口，档位只在这里判一次。
pub fn ensure_user_layout(
    session_user_id: &str,
    conversation_id: &str,
    buckets: SkillBucketMode,
) -> Result<UserLayout> {
    let uid = session_user_id.trim();
    if !uid.is_empty() && crate::env::user_tier_is_local(uid) {
        return host_layout(uid);
    }
    ensure_user_layout_at(&users_root()?, uid, conversation_id, buckets)
}

/// local 档位（单机单用户）的宿主布局：`home` 就是**真实家目录**，`data` 就是宿主
/// `{app_data}`——**不建 `users/<uid>`**。
///
/// local 档位不做多账号隔离：同一台机器上的多个账号共用 `~/.pointer`。桌面壳启动时
/// 在真实家目录建好的三桶（`~/.pointer/skills/{user,system,org}`）就是这套布局的技能
/// 根，所以登录前后看到的是同一套目录，也不再需要第二次建链接。
///
/// 旧数据：已经存在的 `users/<uid>` **不删、不迁移**，只在这里打一条 INFO 说明已被
/// 忽略（`log_once` 去重，不会按请求刷屏）。
pub fn host_layout(session_user_id: &str) -> Result<UserLayout> {
    let uid = session_user_id.trim();
    if !uid.is_empty() {
        if let Ok(legacy) = users_root().map(|root| root.join(user_key(uid))) {
            if legacy.is_dir() {
                crate::log_once::log_when_changed(
                    CHANNEL_LOCAL_LAYOUT,
                    format!(
                        "user layout: local 档位使用真实家目录，忽略旧的 per-user 树 {}（不删、不迁移）",
                        legacy.display()
                    ),
                );
            }
        }
    }
    ensure_layout_at_roots(
        crate::storage::host_home_dir()?,
        crate::storage::app_data_dir()?,
        SkillBucketMode::Symlink,
        // 真实家目录的三桶归**桌面壳启动**（`ensure_host_skill_buckets`）管：
        // 已存在就原样用，绝不重指。否则一个临时 app data（单测 / 集成测试）
        // 会把开发机真实的 `~/.pointer/skills/{system,org}` 指到临时目录。
        true,
    )
}

/// local 档位「旧 per-user 树被忽略」日志通道。
const CHANNEL_LOCAL_LAYOUT: &str = "local host layout";

pub fn ensure_user_layout_at(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
    buckets: SkillBucketMode,
) -> Result<UserLayout> {
    ensure_layout_at_roots(
        user_home_host(users_root, session_user_id, conversation_id)?,
        user_data_host(users_root, session_user_id, conversation_id)?,
        buckets,
        false,
    )
}

/// [`ensure_user_layout_at`] 的本体：只认 `home` / `data` 两个根，不再关心它们
/// 是不是 `users/<uid>` 形态。
///
/// 拆开是为了让 local 档位的**宿主布局**（[`host_layout`]）复用同一套目录骨架、
/// 软链与安装源复制逻辑——两条路径建出来的树形态必须一致，只是根不同。
fn ensure_layout_at_roots(
    home: PathBuf,
    data: PathBuf,
    buckets: SkillBucketMode,
    keep_existing_buckets: bool,
) -> Result<UserLayout> {
    let created_home = !home.exists();
    std::fs::create_dir_all(home.join(".pointer").join("skills").join("user"))
        .with_context(|| format!("create {}", home.display()))?;
    for name in ["system", "org", "user"] {
        std::fs::create_dir_all(home.join(".pointer").join("plugins").join(name))?;
    }
    std::fs::create_dir_all(home.join(".pointer").join("agents").join("system"))?;
    std::fs::create_dir_all(home.join(".pointer").join("plugin-data"))?;
    ensure_data_layout(&data)?;

    // system / org: shared trees.
    // - Local / host: symlink to `{app_data}/skills` and `org-skills`.
    // - Docker / remote: keep real directories as overlay mount points. A symlink
    //   inside the mounted home resolves to a host absolute path in the guest
    //   and breaks `skill_read` (SKILL.md not found). Sandbox bind-mounts +
    //   LocalEnv PathMap overlay supply the shared content instead.
    let skills_system = home.join(".pointer").join("skills").join("system");
    let skills_org = home.join(".pointer").join("skills").join("org");
    let skills_copied = if buckets.is_mount_point() {
        ensure_real_skill_mount_point(&skills_system)?;
        ensure_real_skill_mount_point(&skills_org)?;
        0
    } else if keep_existing_buckets {
        // 宿主布局（真实家目录）：三桶归**桌面壳启动**建与修，这里只复用，绝不重指。
        // 判据用 `symlink_metadata`（断链也算「已存在」）：一个临时 app data
        // （单测 / 集成测试）若重指了真实家目录的桶，开发机的技能库就被指走了。
        // 只有**完全缺失**的桶才补建——新机器上还没跑过桌面启动时不至于没有技能根。
        for (bucket, is_system) in [(&skills_system, true), (&skills_org, false)] {
            if std::fs::symlink_metadata(bucket).is_ok() {
                continue;
            }
            let linked = if is_system {
                link_system_skills_bucket(bucket)
            } else {
                link_org_skills_bucket(bucket)
            };
            if let Err(err) = linked {
                log::warn!(
                    "user layout: shared skills bucket link failed ({err:#}); PathMap overlay will serve shared tree"
                );
                let _ = std::fs::create_dir_all(bucket);
            }
        }
        0
    } else {
        match link_system_skills_bucket(&skills_system) {
            Ok(created) => {
                if let Err(err) = link_org_skills_bucket(&skills_org) {
                    log::warn!(
                        "user layout: org skills link failed ({err:#}); PathMap overlay will serve shared tree"
                    );
                    let _ = std::fs::create_dir_all(&skills_org);
                }
                usize::from(created)
            }
            Err(err) => {
                log::warn!(
                    "user layout: system skills link failed ({err:#}); falling back to copy when possible"
                );
                let _ = std::fs::create_dir_all(&skills_system);
                if let Err(org_err) = link_org_skills_bucket(&skills_org) {
                    log::warn!(
                        "user layout: org skills link failed ({org_err:#}); PathMap overlay will serve shared tree"
                    );
                    let _ = std::fs::create_dir_all(&skills_org);
                }
                if skills_system.is_dir()
                    && !crate::skills::shared_link::is_symlink_to(
                        &skills_system,
                        &crate::skills::external::system_skills_dir()?,
                    )
                {
                    copy_missing_children(
                        &install_sources(
                            &["POINTER_SERVER_SKILLS_DIR"],
                            "skills",
                            "/usr/share/pointer-server/skills",
                        ),
                        &skills_system,
                    )
                    .unwrap_or(0)
                } else {
                    0
                }
            }
        }
    };
    let plugins_copied = copy_missing_children(
        &install_sources(
            &["POINTER_SERVER_PLUGINS_DIR"],
            "plugins",
            "/usr/share/pointer-server/plugins",
        ),
        &home.join(".pointer").join("plugins").join("system"),
    )?;
    let agents_copied = copy_missing_children(
        &install_sources(
            &["POINTER_SERVER_AGENTS_DIR"],
            "agents",
            "/usr/share/pointer-server/agents",
        ),
        &home.join(".pointer").join("agents").join("system"),
    )?;

    log::info!(
        "user layout: created_home={created_home} skills_copied={skills_copied} plugins_copied={plugins_copied} agents_copied={agents_copied} home={} data={}",
        home.display(),
        data.display()
    );
    Ok(UserLayout {
        home,
        data,
        created_home,
        skills_copied,
        plugins_copied,
        agents_copied,
    })
}

fn conversation_data_dir(
    session_user_id: &str,
    conversation_id: &str,
    parts: &[&str],
) -> Result<PathBuf> {
    let root = user_data_host_root(session_user_id, conversation_id)?;
    let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
    if conv.is_empty() {
        bail!("conversation id is required");
    }
    let mut dir = root;
    for part in parts {
        dir = dir.join(part);
    }
    dir = dir.join(conv);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

fn normalize_rel(rel: &Path) -> Result<PathBuf> {
    if rel.is_absolute() {
        bail!("user relative path must not be absolute: {}", rel.display());
    }
    let mut out = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("user relative path escapes its root: {}", rel.display());
            }
        }
    }
    if out.as_os_str().is_empty() {
        bail!("user relative path is empty");
    }
    Ok(out)
}

fn link_system_skills_bucket(bucket: &Path) -> Result<bool> {
    let shared = crate::skills::external::system_skills_dir()?;
    crate::skills::shared_link::ensure_shared_bucket_link(bucket, &shared)
}

fn link_org_skills_bucket(bucket: &Path) -> Result<bool> {
    let shared = crate::skills::external::org_skills_cache_dir()?;
    crate::skills::shared_link::ensure_shared_bucket_link(bucket, &shared)
}

/// Ensure `bucket` is a real directory suitable as a Docker overlay mount point.
/// Replaces a leftover host→app_data link (symlink / Windows junction) from Local-style layout.
fn ensure_real_skill_mount_point(bucket: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(bucket) {
        // junction 在 `symlink_metadata` 下也算链接，但摘法不同（Windows 只能
        // `remove_dir`，`remove_file` 对目录 reparse point 直接失败）——统一交给
        // `remove_bucket_link`，别在这里自己判断。
        if crate::skills::shared_link::is_bucket_link(bucket) {
            log::info!(
                "user layout: replace skills link {} with real dir (docker mount point)",
                bucket.display()
            );
            crate::skills::shared_link::remove_bucket_link(bucket)
                .with_context(|| format!("remove skills link {}", bucket.display()))?;
        } else if meta.is_dir() {
            return Ok(());
        } else {
            anyhow::bail!(
                "skills mount point exists and is not a directory/link: {}",
                bucket.display()
            );
        }
    }
    std::fs::create_dir_all(bucket)
        .with_context(|| format!("create skills mount point {}", bucket.display()))?;
    Ok(())
}

fn install_sources(env_keys: &[&str], sibling_name: &str, deb_path: &str) -> Vec<PathBuf> {
    let mut sources = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |path: PathBuf| {
        if !path.is_dir() {
            return;
        }
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            sources.push(path);
        }
    };
    for key in env_keys {
        if let Ok(raw) = std::env::var(key) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            if !path.is_dir() {
                // 显式配了却指不到目录 —— 这才是配错，只有这一种情况该 WARN。
                log::warn!("user layout: {key} 指向的目录不存在：{}", path.display());
                continue;
            }
            push(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push(parent.join(sibling_name));
            push(parent.join("../../").join(sibling_name));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.join(sibling_name));
    }
    push(PathBuf::from(deb_path));
    if sources.is_empty() {
        // 一个安装源都没有是**正常**状态（standalone 部署就没有这些目录），不是配错：
        // 按状态打一条 INFO，别让 `ensure_user_layout` 每次请求都 WARN 一行。
        // 通道按 sibling 分开：plugins / agents 交替调用不能顶掉对方的指纹。
        crate::log_once::log_when_changed(
            &no_install_source_channel(sibling_name),
            format!("user layout: no install source for {sibling_name}（跳过系统目录拷贝）"),
        );
    }
    sources
}

/// 「没有安装源」这条日志的通道：按 sibling 名分开。
fn no_install_source_channel(sibling_name: &str) -> String {
    format!(
        "{} {sibling_name}",
        crate::log_once::CHANNEL_INSTALL_SOURCES
    )
}

/// Copy each child directory that is not already present. Existing names are left untouched.
fn copy_missing_children(sources: &[PathBuf], dest_root: &Path) -> Result<usize> {
    std::fs::create_dir_all(dest_root)
        .with_context(|| format!("create {}", dest_root.display()))?;
    let dest_canon = dest_root
        .canonicalize()
        .unwrap_or_else(|_| dest_root.to_path_buf());
    let mut copied = 0usize;
    let mut seen = std::collections::HashSet::new();
    for source_root in sources {
        let source_canon = source_root
            .canonicalize()
            .unwrap_or_else(|_| source_root.to_path_buf());
        let entries = std::fs::read_dir(source_root)
            .with_context(|| format!("read install source {}", source_root.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                log::warn!(
                    "user layout: skip non-utf8 name under {}",
                    source_root.display()
                );
                continue;
            };
            if name_str.starts_with('.') || !seen.insert(name_str.to_string()) {
                continue;
            }
            let target = dest_root.join(&name);
            if target.exists() {
                continue;
            }
            copy_tree_no_escape(&entry.path(), &target, &source_canon, &dest_canon)?;
            copied += 1;
        }
    }
    Ok(copied)
}

fn copy_tree_no_escape(src: &Path, dst: &Path, source_root: &Path, dest_root: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(src).with_context(|| format!("stat {}", src.display()))?;
    if meta.file_type().is_symlink() {
        let target =
            std::fs::read_link(src).with_context(|| format!("read link {}", src.display()))?;
        let resolved = if target.is_absolute() {
            target
        } else {
            src.parent().unwrap_or(src).join(target)
        };
        let canon = resolved.canonicalize().unwrap_or(resolved);
        if !canon.starts_with(source_root) {
            log::warn!(
                "user layout: skip symlink escaping install tree {} -> {}",
                src.display(),
                canon.display()
            );
            return Ok(());
        }
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
        if !dst
            .canonicalize()
            .unwrap_or_else(|_| dst.to_path_buf())
            .starts_with(dest_root)
        {
            bail!("copy target escaped user home: {}", dst.display());
        }
        for entry in std::fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
            let entry = entry?;
            copy_tree_no_escape(
                &entry.path(),
                &dst.join(entry.file_name()),
                source_root,
                dest_root,
            )?;
        }
        return Ok(());
    }
    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
            if !parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf())
                .starts_with(dest_root)
            {
                bail!("copy target escaped user home: {}", dst.display());
            }
        }
        std::fs::copy(src, dst)
            .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_rel_sanitizes() {
        assert_eq!(workspace_rel("Demo App"), "workspaces/Demo_App");
        assert!(!worktree_rel("a:b").contains(':'));
    }

    /// 安装源：显式配的目录用上；配了但不存在只 WARN（不算源）；
    /// 一个都没有是正常状态，走 log_once 不刷屏。
    #[test]
    fn install_sources_uses_only_existing_configured_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let plugins = temp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        // 用例独占的变量名，避免和别的用例抢进程环境。
        std::env::set_var("POINTER_TEST_INSTALL_SRC_OK", &plugins);
        std::env::set_var(
            "POINTER_TEST_INSTALL_SRC_MISSING",
            temp.path().join("nope"),
        );

        let sources = install_sources(
            &[
                "POINTER_TEST_INSTALL_SRC_OK",
                "POINTER_TEST_INSTALL_SRC_MISSING",
            ],
            "pointer-test-sibling-xyz",
            "/nonexistent/deb/path",
        );

        std::env::remove_var("POINTER_TEST_INSTALL_SRC_OK");
        std::env::remove_var("POINTER_TEST_INSTALL_SRC_MISSING");

        assert_eq!(sources.len(), 1, "{sources:?}");
        assert_eq!(
            sources[0].canonicalize().unwrap(),
            plugins.canonicalize().unwrap()
        );
    }

    /// 「没有安装源」的日志按 sibling 分通道：plugins / agents 交替调用不会
    /// 互相顶掉指纹（否则等于每轮都重打，还是刷屏）。
    #[test]
    fn no_install_source_channel_is_per_sibling() {
        assert_ne!(
            no_install_source_channel("plugins"),
            no_install_source_channel("agents")
        );
        assert!(no_install_source_channel("plugins").starts_with("install sources"));
    }

    #[test]
    fn relative_path_rejects_parent() {
        assert!(UserRelPath::new(UserRootKind::Data, "../x").is_err());
        assert!(UserRelPath::new(UserRootKind::Data, "/data/memories").is_err());
        let rel = UserRelPath::new(UserRootKind::Data, "memories/a.md").unwrap();
        assert_eq!(
            rel.join_host(Path::new("/home"), Path::new("/data")),
            PathBuf::from("/data/memories/a.md")
        );
        assert_eq!(rel.encode(), "data:memories/a.md");
        assert_eq!(UserRelPath::decode("data:memories/a.md").unwrap(), rel);
        assert!(UserRelPath::decode("/Users/someone/secret.pdf").is_err());
        assert!(is_host_absolute("/etc/passwd"));
    }

    #[test]
    fn anonymous_trees_are_per_conversation() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let a = user_home_host_root("", "conv-a").unwrap();
        let b = user_home_host_root("", "conv-b").unwrap();
        assert_ne!(a, b);
        assert!(a.to_string_lossy().contains("anon"));
        assert!(user_home_host_root("", "").is_err());
    }

    /// local 档位（单机单用户）：默认工作区落在**宿主 data** 下，不建 `users/<uid>`；
    /// 多个账号共用同一套目录（不做多账号隔离）。
    #[test]
    fn default_user_workspace_lives_in_host_data_tree_in_local_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let dir = default_user_workspace("portal:fanwei1").unwrap();
        let rel = dir
            .strip_prefix(temp.path())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(rel, "workspaces/default", "local 档位不建 users/<uid>");
        assert!(dir.is_dir(), "default workspace must be created");
        assert_eq!(
            default_user_workspace("portal:other").unwrap(),
            dir,
            "local 档位多个账号共用同一套宿主目录"
        );
        assert!(!temp.path().join("users").exists(), "local 档位不建 users/");

        assert!(default_user_workspace("").is_err());
        assert!(default_session_workspace("", "").is_err());
    }

    /// 容器档位：默认工作区仍是 `users/<user_key>/data/workspaces/default`，按用户隔离。
    #[test]
    fn default_user_workspace_lives_in_user_data_tree_in_container_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let dir = default_user_workspace("portal:fanwei1").unwrap();
        let rel = dir
            .strip_prefix(temp.path())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(rel, "users/portal-fanwei1/data/workspaces/default");
        assert!(dir.is_dir(), "default workspace must be created");
        assert_ne!(
            default_user_workspace("portal:other").unwrap(),
            dir,
            "容器档位按用户隔离"
        );

        assert!(default_user_workspace("").is_err());
        assert!(default_session_workspace("", "").is_err());
    }

    #[test]
    fn default_workspace_matches_host_and_guest_forms() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let dir = default_session_workspace("portal:fanwei1", "conv-1").unwrap();
        assert!(is_default_workspace_path("portal:fanwei1", "conv-1", &dir).unwrap());
        // Logged-in identities ignore the conversation id.
        assert!(is_default_workspace_path("portal:fanwei1", "conv-2", &dir).unwrap());
        // Guest form inside a container.
        assert!(is_default_workspace_path(
            "portal:fanwei1",
            "conv-1",
            Path::new("/data/workspaces/default")
        )
        .unwrap());
        assert!(!is_default_workspace_path(
            "portal:fanwei1",
            "conv-1",
            Path::new("/tmp/other")
        )
        .unwrap());
        // local 档位：别的账号看到的是**同一个**默认工作区（共用宿主目录）。
        assert!(is_default_workspace_path("portal:other", "conv-1", &dir).unwrap());

        assert!(looks_like_default_workspace_path(&dir));
        assert!(!looks_like_default_workspace_path(Path::new(
            "/tmp/workspaces/default"
        )));
        assert!(!looks_like_default_workspace_path(Path::new(
            "/tmp/users/a/data/workspaces/demo"
        )));
    }

    /// 容器档位：默认工作区按用户隔离，别的账号不认这个路径。
    #[test]
    fn default_workspace_is_per_user_in_container_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let dir = default_session_workspace("portal:fanwei1", "conv-1").unwrap();
        assert!(is_default_workspace_path("portal:fanwei1", "conv-1", &dir).unwrap());
        assert!(
            !is_default_workspace_path("portal:other", "conv-1", &dir).unwrap(),
            "容器档位别的账号不能共用默认工作区"
        );
    }

    /// app data 不可用时，「是不是默认工作区」无从判断——不能当成 false。
    #[test]
    fn default_workspace_lookup_reports_unavailable_app_data_instead_of_false() {
        let _unavailable = crate::storage::TestAppDataUnavailable::set();
        let error = is_default_workspace_path("portal:fanwei1", "conv-1", Path::new("/tmp/x"))
            .expect_err("unavailable app data must be an error, not `false`");
        assert!(
            format!("{error:#}").contains("无法获取数据目录"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn ensure_layout_is_idempotent() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let users = temp.path().join("users");
        let first =
            ensure_user_layout_at(&users, "alice", "c-1", SkillBucketMode::Symlink).unwrap();
        let system = first.home.join(".pointer").join("skills").join("system");
        let org = first.home.join(".pointer").join("skills").join("org");
        let shared_system = crate::skills::external::system_skills_dir().unwrap();
        let shared_org = crate::skills::external::org_skills_cache_dir().unwrap();
        assert!(crate::skills::shared_link::is_symlink_to(&system, &shared_system));
        assert!(crate::skills::shared_link::is_symlink_to(&org, &shared_org));
        let marker = system.join("custom");
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join("keep.txt"), "edited").unwrap();
        let second =
            ensure_user_layout_at(&users, "alice", "c-1", SkillBucketMode::Symlink).unwrap();
        assert_eq!(first.home, second.home);
        assert!(crate::skills::shared_link::is_symlink_to(&system, &shared_system));
        assert_eq!(
            std::fs::read_to_string(marker.join("keep.txt")).unwrap(),
            "edited"
        );
        assert!(first.data.join("memories").is_dir() || second.data.join("workspaces").is_dir());
    }

    /// 沙箱档位：`system` / `org` 必须是真实目录（容器挂载点），不能是软链。
    ///
    /// 软链写的是宿主绝对路径，进了容器是断链，`skill_read` 直接看不到 SKILL.md。
    #[test]
    fn mount_point_mode_creates_real_dirs_and_replaces_symlink() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let users = temp.path().join("users");

        // 先用 Local 档位建出软链，再切沙箱档位：软链必须被换成真实目录。
        let local = ensure_user_layout_at(&users, "bob", "c-1", SkillBucketMode::Symlink).unwrap();
        let system = local.home.join(".pointer").join("skills").join("system");
        let org = local.home.join(".pointer").join("skills").join("org");
        let shared_org = crate::skills::external::org_skills_cache_dir().unwrap();
        assert!(crate::skills::shared_link::is_symlink_to(&org, &shared_org));

        let sandbox =
            ensure_user_layout_at(&users, "bob", "c-1", SkillBucketMode::MountPoint).unwrap();
        for bucket in [&system, &org] {
            let meta = std::fs::symlink_metadata(bucket).unwrap();
            assert!(
                meta.is_dir() && !meta.file_type().is_symlink(),
                "{} 必须是真实目录（挂载点）",
                bucket.display()
            );
            assert_eq!(
                std::fs::read_dir(bucket).unwrap().count(),
                0,
                "{} 是挂载点，宿主侧应该是空目录",
                bucket.display()
            );
        }
        assert_eq!(sandbox.home, local.home);

        // 再建一次不改变形态（幂等）。
        ensure_user_layout_at(&users, "bob", "c-1", SkillBucketMode::MountPoint).unwrap();
        assert!(!std::fs::symlink_metadata(&org).unwrap().file_type().is_symlink());
    }

    /// `ensure_real_skill_mount_point` 单点行为：目录软链换成实体目录，软链目标不动。
    ///
    /// 删软链的 API 有平台差异（Windows 目录软链只能 `remove_dir`，unix 只能
    /// `remove_file`），这条用例在 unix 上锁住「换得掉」。
    #[cfg(unix)]
    #[test]
    fn real_mount_point_replaces_a_directory_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("shared");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("SKILL.md"), "shared").unwrap();
        let bucket = tmp.path().join("bucket");
        std::os::unix::fs::symlink(&target, &bucket).unwrap();

        ensure_real_skill_mount_point(&bucket).unwrap();

        let meta = std::fs::symlink_metadata(&bucket).unwrap();
        assert!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "软链必须被换成实体目录"
        );
        assert_eq!(std::fs::read_dir(&bucket).unwrap().count(), 0);
        assert!(
            target.join("SKILL.md").is_file(),
            "软链目标不能被连带删掉"
        );
    }

    /// local 档位：媒体目录落在宿主 `{app_data}` 下（共用），不建 `users/<uid>`。
    #[test]
    fn media_dirs_are_created_under_host_data_in_local_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));
        let dir = media_chat_host_dir("alice", "conv-1").unwrap();
        assert!(dir.is_dir());
        assert!(dir.starts_with(temp.path()), "{}", dir.display());
        assert!(!dir.to_string_lossy().contains("users"), "{}", dir.display());
        assert!(dir.to_string_lossy().contains("media"));
        // 两个账号共用同一套媒体目录（local 不做多账号隔离）。
        assert_eq!(media_chat_host_dir("bob", "conv-1").unwrap(), dir);
    }

    /// 容器档位：媒体目录仍在该用户的 `users/<uid>/data` 下，按用户隔离。
    #[test]
    fn media_dirs_are_created_under_user_data_in_container_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));
        let dir = media_chat_host_dir("alice", "conv-1").unwrap();
        assert!(dir.is_dir());
        assert!(dir.to_string_lossy().contains("users"));
        assert!(dir.to_string_lossy().contains("media"));
        assert_ne!(media_chat_host_dir("bob", "conv-1").unwrap(), dir);
    }

    /// local 档位「多账号共用同一套宿主目录」的正向断言：home / data 都指向宿主那一套，
    /// 且不建 `users/<uid>`；匿名会话仍按会话隔离。
    #[test]
    fn local_tier_shares_one_host_home_across_accounts() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let host_home = crate::storage::host_home_dir()
            .expect("host home")
            .canonicalize()
            .expect("host home exists");
        let app_data = temp.path().canonicalize().expect("app data");

        for uid in ["alice", "portal:bob"] {
            assert_eq!(
                user_home_host_root(uid, "").unwrap(),
                crate::storage::host_home_dir().unwrap(),
                "{uid} 的 home 必须是宿主家目录"
            );
            assert_eq!(
                user_data_host_root(uid, "").unwrap(),
                crate::storage::app_data_dir().unwrap(),
                "{uid} 的 data 必须是宿主 app data"
            );
            assert!(
                !users_root().unwrap().join(user_key(uid)).exists(),
                "{uid} 不该有 per-user 树"
            );
        }
        let alice = ensure_user_layout("alice", "", SkillBucketMode::Symlink).unwrap();
        let bob = ensure_user_layout("portal:bob", "", SkillBucketMode::Symlink).unwrap();
        assert_eq!(alice.home, bob.home, "local 档位共用同一个 home");
        assert_eq!(alice.data, bob.data, "local 档位共用同一个 data");
        assert_eq!(alice.home.canonicalize().unwrap(), host_home);
        assert_eq!(alice.data.canonicalize().unwrap(), app_data);

        // 匿名会话没有身份，仍按会话隔离（不与登录用户共用）。
        let anon_a = user_home_host_root("", "conv-a").unwrap();
        let anon_b = user_home_host_root("", "conv-b").unwrap();
        assert_ne!(anon_a, anon_b, "匿名会话仍按会话隔离");
        assert!(anon_a.to_string_lossy().contains("users"));
    }

    /// 容器档位：同一个用户固定一棵树，不同用户互不共用。
    #[test]
    fn container_tier_keeps_per_user_trees() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        let alice = ensure_user_layout("alice", "", SkillBucketMode::MountPoint).unwrap();
        let bob = ensure_user_layout("bob", "", SkillBucketMode::MountPoint).unwrap();
        assert_ne!(alice.home, bob.home);
        assert!(alice.home.ends_with("home"));
        assert!(alice.home.starts_with(temp.path()));
    }

    /// local 档位不建 per-user 树，但后台循环要能列出操作者（否则 MCP watchdog /
    /// 技能 curator 会静默遍历到 0 个用户）。
    #[test]
    fn known_users_includes_local_operators_without_user_trees() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(home.join(".pointer"));

        assert!(!users_root().unwrap().exists(), "local 档位没有 users/ 目录");
        let users = known_users().unwrap();
        assert!(
            users.iter().any(|uid| uid == crate::platform_auth::LOCAL_USER_ID),
            "standalone 的本地操作者必须出现在已知用户里: {users:?}"
        );
    }

    /// 守卫（local 档位）：**所有**对外路径入口都落在宿主 home 或 `{app_data}` 下，
    /// 且不建 `users/`；同一台机器上的多个账号看到同一套目录。
    #[test]
    fn local_tier_path_entries_never_leave_the_host_roots() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let _home = crate::storage::TestPointerHome::set(
            temp.path().join("host-home").join(".pointer"),
        );
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);

        let app_data = crate::storage::app_data_dir().unwrap();
        let host_home = crate::storage::host_home_dir().unwrap();
        let users = app_data.join("users");

        let uid = "portal:fanwei1";
        let other = "portal:fanwei2";
        let layout = ensure_user_layout(uid, "conv-1", SkillBucketMode::Symlink).unwrap();
        let entries: Vec<(&str, PathBuf)> = vec![
            ("user_home_host_root", user_home_host_root(uid, "conv-1").unwrap()),
            ("user_data_host_root", user_data_host_root(uid, "conv-1").unwrap()),
            (
                "default_workspace_host_path",
                default_workspace_host_path(uid, "conv-1").unwrap(),
            ),
            ("memories_host_dir", memories_host_dir(uid, "conv-1").unwrap()),
            ("ensure_user_layout.home", layout.home.clone()),
            ("ensure_user_layout.data", layout.data.clone()),
            (
                "skills/user",
                layout.home.join(".pointer").join("skills").join("user"),
            ),
            ("host::user_home", crate::host::user_home(uid).unwrap()),
            ("media/chat", media_chat_host_dir(uid, "conv-1").unwrap()),
        ];
        for (name, path) in &entries {
            assert!(
                path.starts_with(&host_home) || path.starts_with(&app_data),
                "{name} 落在宿主 home / app_data 之外: {}",
                path.display()
            );
            assert!(
                !path.starts_with(&users),
                "{name} 不该落在 users/ 下: {}",
                path.display()
            );
        }
        assert!(!users.exists(), "local 档位不建 users/");
        assert_eq!(
            default_workspace_host_path(uid, "conv-1").unwrap(),
            app_data.join("workspaces").join("default"),
            "默认项目就是宿主 data 下的 workspaces/default"
        );

        // 第二个账号看到的是同一套目录（local 档位不做多账号隔离）。
        for (name, path) in [
            (
                "user_home_host_root",
                user_home_host_root(other, "conv-9").unwrap(),
            ),
            (
                "user_data_host_root",
                user_data_host_root(other, "conv-9").unwrap(),
            ),
            (
                "default_workspace_host_path",
                default_workspace_host_path(other, "conv-9").unwrap(),
            ),
        ] {
            let first = entries
                .iter()
                .find(|(entry, _)| *entry == name)
                .unwrap_or_else(|| panic!("{name} 不在入口清单里"));
            assert_eq!(&path, &first.1, "{name} 必须多账号共用: {}", path.display());
        }
        assert!(!users.exists(), "local 档位不建 users/");
    }

    /// 守卫（local 档位）：匿名会话没有身份，仍按会话隔离，不与登录用户共用。
    #[test]
    fn anonymous_sessions_stay_isolated_in_local_tier() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let _home = crate::storage::TestPointerHome::set(
            temp.path().join("host-home").join(".pointer"),
        );
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);

        let users = crate::storage::app_data_dir().unwrap().join("users");
        for (name, a, b) in [
            (
                "user_home_host_root",
                user_home_host_root("", "conv-a").unwrap(),
                user_home_host_root("", "conv-b").unwrap(),
            ),
            (
                "default_workspace_host_path",
                default_workspace_host_path("", "conv-a").unwrap(),
                default_workspace_host_path("", "conv-b").unwrap(),
            ),
            (
                "memories_host_dir",
                memories_host_dir("", "conv-a").unwrap(),
                memories_host_dir("", "conv-b").unwrap(),
            ),
        ] {
            assert_ne!(
                a,
                b,
                "{name}: 匿名会话仍按会话隔离 ({} vs {})",
                a.display(),
                b.display()
            );
            assert!(
                a.starts_with(&users) && b.starts_with(&users),
                "{name} 必须留在 users/anon 下: {} / {}",
                a.display(),
                b.display()
            );
        }
        assert_ne!(
            user_home_host_root("", "conv-a").unwrap(),
            crate::storage::host_home_dir().unwrap(),
            "匿名会话不与登录用户共用宿主 home"
        );
    }

    /// 守卫（容器档位）：同一批入口仍落在 `users/<user_key>/...`，按用户隔离。
    #[test]
    fn container_tier_path_entries_stay_per_user() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let _home = crate::storage::TestPointerHome::set(
            temp.path().join("host-home").join(".pointer"),
        );
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);

        let app_data = crate::storage::app_data_dir().unwrap();
        let uid = "portal:fanwei1";
        let other = "portal:fanwei2";
        let layout = ensure_user_layout(uid, "conv-1", SkillBucketMode::MountPoint).unwrap();
        let tree = app_data.join("users").join(user_key(uid));
        let entries: Vec<(&str, PathBuf)> = vec![
            ("user_home_host_root", user_home_host_root(uid, "conv-1").unwrap()),
            ("user_data_host_root", user_data_host_root(uid, "conv-1").unwrap()),
            (
                "default_workspace_host_path",
                default_workspace_host_path(uid, "conv-1").unwrap(),
            ),
            ("memories_host_dir", memories_host_dir(uid, "conv-1").unwrap()),
            ("ensure_user_layout.home", layout.home.clone()),
            ("ensure_user_layout.data", layout.data.clone()),
            (
                "skills/user",
                layout.home.join(".pointer").join("skills").join("user"),
            ),
            ("host::user_home", crate::host::user_home(uid).unwrap()),
            ("media/chat", media_chat_host_dir(uid, "conv-1").unwrap()),
        ];
        for (name, path) in &entries {
            assert!(
                path.starts_with(&tree),
                "{name} 必须落在 users/<user_key> 下: {}",
                path.display()
            );
        }
        assert_ne!(
            user_home_host_root(other, "conv-1").unwrap(),
            entries[0].1,
            "容器档位按用户隔离"
        );
        assert_ne!(
            default_workspace_host_path(other, "conv-1").unwrap(),
            entries[2].1,
            "容器档位按用户隔离"
        );
    }
}
