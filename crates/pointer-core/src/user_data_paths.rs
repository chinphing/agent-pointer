//! Per-user home directory and its data root.
//!
//! The system directory stays `{app data}`. Each Pointer account gets one writable
//! root: `{app data}/users/{user_key}/home` for container tiers (anonymous
//! sessions use `{app data}/users/anon/{conversation}`). The **data root** is
//! always `{home}/.pointer` — workspaces, attachments, media, captures, memories
//! and turn baselines all live there, on the host and inside the container
//! (`/home/pointer/.pointer`) alike. Feature code joins the relative segment onto
//! `Environment::home_root` / `data_root` after the session environment exists.
//! These helpers only resolve the host backing tree.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::env::mounts::ensure_data_layout;
use crate::env::provider::Tier;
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

// ---------------------------------------------------------------------------
// 工作区路径的家目录相对形态
//
// 宿主与容器共用**同一个字符串**表示工作区，靠 `~` 展开区分：宿主展开成真实家目录，
// 容器展开成 `/home/pointer`。存储层因此只认 [`contract_home`] 的产物，不要再拼
// 宿主绝对路径。
// ---------------------------------------------------------------------------

/// 家目录下的路径收缩成 `~/...`，其余原样返回绝对路径字符串。
///
/// 纯字符串运算：不碰文件系统，`path` 不必存在，也不解析软链。按组件比较前缀，
/// 所以 `/home/pointer2` 不会被误当成 `/home/pointer` 的子目录。
pub fn contract_home(path: &Path, home: &Path) -> String {
    if home.as_os_str().is_empty() {
        return path.display().to_string();
    }
    let Ok(rest) = path.strip_prefix(home) else {
        return path.display().to_string();
    };
    let rel = rest.to_string_lossy().replace('\\', "/");
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return "~".to_string();
    }
    format!("~/{rel}")
}

/// [`contract_home`] 的逆运算：`~/...` 按给定 `home` 展开，绝对路径原样返回。
///
/// `home` 必须是**当前环境**的家目录根（`Environment::home_root()` 或
/// `storage::host_home_dir()`）：容器里真实家目录不是宿主家目录，用
/// `dirs::home_dir()` 展开会指到宿主的那棵树。
pub fn expand_home(raw: &str, home: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    let slashed = trimmed.replace('\\', "/");
    if slashed == "~" {
        return home.to_path_buf();
    }
    match slashed.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(trimmed),
    }
}

/// 当前档位的家目录根：local 是宿主家目录，容器是挂载表的 guest home。
///
/// 存储 / UI 契约（`~/...`）的收缩与展开都以它为准。调用点不要用
/// `dirs::home_dir()`——容器里那是宿主家目录，展开出来的是宿主那棵树。
pub fn home_root_for_tier(tier: Tier) -> Result<PathBuf> {
    match tier {
        Tier::Local => crate::storage::host_home_dir(),
        Tier::Headless | Tier::Desktop => Ok(PathBuf::from(crate::env::mounts::GUEST_HOME)),
    }
}

/// 存储 / UI 的契约形态：家目录内收缩成 `~/...`，家目录外保持绝对路径。
///
/// 家目录解析不出来时退回绝对路径：多一种写法可以事后归一，收缩成半截
/// 字符串则会把路径写坏。
pub fn contract_workspace_for_tier(tier: Tier, path: &Path) -> String {
    match home_root_for_tier(tier) {
        Ok(home) => contract_home(path, &home),
        Err(_) => path.display().to_string(),
    }
}

/// [`contract_workspace_for_tier`] 的逆运算：契约形态展开成当前档位的真实路径。
pub fn expand_workspace_for_tier(tier: Tier, raw: &str) -> Result<PathBuf> {
    Ok(expand_home(raw, &home_root_for_tier(tier)?))
}

/// 工作区目录的唯一允许范围：`{home}/.pointer/workspaces`（按传入的 home 展开）。
pub fn workspaces_root_under_home(home: &Path) -> PathBuf {
    home.join(".pointer").join("workspaces")
}

/// 「没选工作区」时的默认项目目录：`{home}/.pointer/workspaces/default`。
fn default_workspace_under_home(home: &Path) -> PathBuf {
    workspaces_root_under_home(home).join(crate::workspace_resolve::DEFAULT_WORKSPACE_SLUG)
}

/// 按档位校验工作区，返回展开后的真实路径。
///
/// - 空值 → `{home_root}/.pointer/workspaces/default`。
/// - 先 [`expand_home`]，再尽量 `canonicalize`；路径还不存在（新建项目、或在宿主侧
///   校验容器的 guest 路径）时退回「父目录真实路径 + 名字」，父目录也不存在时退回
///   词法规整。
/// - **local**：不设范围限制——是否存在由调用方的可选根 / 目录判定负责。
/// - **容器**（headless / desktop）：canonicalize 之后必须落在
///   `{home_root}/.pointer/workspaces` 之下，否则拒绝。`..` 逃逸与指向范围外的软链
///   都靠 canonicalize 后的**前缀**判定拦下，不做字符串比较。
pub fn validate_workspace_for_tier(
    tier: Tier,
    raw: &str,
    home_root: &Path,
) -> Result<PathBuf> {
    let trimmed = raw.trim();
    let candidate = if trimmed.is_empty() {
        default_workspace_under_home(home_root)
    } else {
        expand_home(trimmed, home_root)
    };
    let resolved = resolve_real_or_lexical(&candidate);
    if tier == Tier::Local {
        return Ok(resolved);
    }
    let workspaces = resolve_real_or_lexical(&workspaces_root_under_home(home_root));
    if resolved == workspaces || resolved.starts_with(&workspaces) {
        return Ok(resolved);
    }
    let shown = candidate.display();
    // 落在 `~/.pointer` 里但不在 workspaces 下（skills / plugin-data …）：系统目录，
    // 不是「用户选错了盘」，文案要能区分。
    let pointer_dir = resolve_real_or_lexical(&home_root.join(".pointer"));
    if resolved == pointer_dir || resolved.starts_with(&pointer_dir) {
        bail!("{shown} 是系统目录，不能作为工作区");
    }
    bail!("该目录在沙箱内不可用：{shown}。请选择 ~/.pointer/workspaces 下的目录")
}

/// 真实路径优先；解析不了（路径还不存在）就退回词法规整。
///
/// 只对绝对路径尝试文件系统解析：相对路径的 `canonicalize` 会按**进程** cwd 解析，
/// 那是调用方的相对基准，不是这里的语义。
fn resolve_real_or_lexical(path: &Path) -> PathBuf {
    if path.is_absolute() {
        if let Ok(real) = path.canonicalize() {
            return real;
        }
        // 目标还没建：父目录的真实路径 + 名字（中间的软链段照样被解析）。
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if parent.is_absolute() {
                if let Ok(real_parent) = parent.canonicalize() {
                    return real_parent.join(name);
                }
            }
        }
    }
    normalize_lexical_path(path)
}

/// 词法规整：消掉 `.` / `..`，但不碰文件系统。根目录的 `..` 停在根上。
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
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
    Ok(user_home_host(users_root, session_user_id, conversation_id)?
        .join(crate::env::mounts::POINTER_DIR))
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
/// **data 恒等于 `{home}/.pointer`**：容器只挂 home 一个卷，数据根就在里面。
///
/// - **有身份 + local 档位**：宿主那一套——真实家目录 + 其下的 `~/.pointer`，
///   不建 `users/<uid>`。local 按**单机单用户**处理，多个账号共用同一套目录，
///   所以「登录前后」看到的是同一份技能 / 记忆 / 附件。
/// - **其余档位**（headless / desktop 容器）：`users/<user_key>/home` 与
///   `users/<user_key>/home/.pointer`，容器挂载的就是这棵 home。
/// - **匿名会话**（空用户 id）：`users/anon/{conversation}`。没有身份就没有
///   「单用户」可言，任何档位都不与登录用户共用一棵树，仍按会话隔离。
///
/// 这是 per-user 路径**唯一**的档位判据：容器挂载计划（`user_home_host` /
/// `ensure_user_layout_at` 这类显式传 `users_root` 的入口）不走这里。
fn user_roots(session_user_id: &str, conversation_id: &str) -> Result<(PathBuf, PathBuf)> {
    let uid = session_user_id.trim();
    if !uid.is_empty() && crate::env::user_tier_is_local(uid) {
        let home = crate::storage::host_home_dir()?;
        let data = home.join(crate::env::mounts::POINTER_DIR);
        return Ok((home, data));
    }
    let root = users_root()?;
    Ok((
        user_home_host(&root, uid, conversation_id)?,
        user_data_host(&root, uid, conversation_id)?,
    ))
}

/// Host path of the identity's default project workspace.
///
/// `{home}/.pointer/workspaces/default` for a signed-in user — with the local
/// tier's `home` being the real user home, and the container tiers' `home` being
/// `{app_data}/users/{user_key}/home`. Anonymous sessions resolve under
/// `users/anon/{conversation}`. Pure path math — the directory is **not** created
/// here; [`ensure_layout_at_roots`] creates it.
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
/// Accepts the host form and the guest form
/// (`/home/pointer/.pointer/workspaces/default`) so the same conversation resolves
/// identically in local and container tiers.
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
    // 存储 / UI 契约形态：宿主与容器共用 `~/.pointer/workspaces/default`。
    if text.replace('\\', "/") == "~/.pointer/workspaces/default" {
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

/// Layout-shape check for a default project workspace under any user home
/// (`{home}/.pointer/workspaces/default`).
///
/// Used where only the path is available (IM outbound routing).
pub fn looks_like_default_workspace_path(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect();
    // 容器 / per-user 形态：`.../{home}/.pointer/workspaces/default`
    if parts.len() >= 3 && parts[parts.len() - 3..] == [".pointer", "workspaces", "default"] {
        return true;
    }
    // local 档位：默认工作区就是真实家目录下那一份（没有 per-user 段），
    // 形状和 `/tmp/.pointer/workspaces/default` 无法区分，只能和真实路径比。
    let Ok(home) = crate::storage::host_home_dir() else {
        return false;
    };
    let expected = crate::workspace_resolve::default_workspace_under_data(
        &home.join(crate::env::mounts::POINTER_DIR),
    );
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

/// local 档位（单机单用户）的宿主布局：`home` 就是**真实家目录**，`data` 就是
/// 家目录下的 `~/.pointer`——**不建 `users/<uid>`**。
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
    let home = crate::storage::host_home_dir()?;
    let data = home.join(crate::env::mounts::POINTER_DIR);
    ensure_layout_at_roots(
        home,
        data,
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
/// 是不是 `users/<uid>` 形态。`data` 恒等于 `{home}/.pointer`。
///
/// 拆开是为了让 local 档位的**宿主布局**（[`host_layout`]）复用同一套目录骨架、
/// 软链与安装源复制逻辑——两条路径建出来的树形态必须一致，只是根不同。
///
/// **必须建出 `workspaces/default`**：它是「没选工作区」时的唯一答案
/// （[`default_workspace_host_path`] 只做路径推导、不建目录）。少了它，登录后第一次
/// 开终端 / 跑回合会直接报「工作区目录不存在」。
fn create_dir_all_tracked(path: &Path) -> Result<bool> {
    let existed = std::fs::symlink_metadata(path).is_ok();
    std::fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    Ok(!existed)
}

fn ensure_layout_at_roots(
    home: PathBuf,
    data: PathBuf,
    buckets: SkillBucketMode,
    keep_existing_buckets: bool,
) -> Result<UserLayout> {
    let created_home = !home.exists();
    let mut created_layout = false;
    created_layout |= create_dir_all_tracked(
        &home.join(".pointer").join("skills").join("user"),
    )?;
    for name in ["system", "org", "user"] {
        created_layout |= create_dir_all_tracked(
            &home.join(".pointer").join("plugins").join(name),
        )?;
    }
    created_layout |= create_dir_all_tracked(
        &home.join(".pointer").join("agents").join("system"),
    )?;
    created_layout |= create_dir_all_tracked(&home.join(".pointer").join("plugin-data"))?;
    created_layout |= crate::env::mounts::DATA_LAYOUT_DIRS
        .iter()
        .any(|rel| !data.join(rel).exists());
    ensure_data_layout(&data)?;
    let default_workspace =
        crate::workspace_resolve::default_workspace_under_data(&data);
    created_layout |= create_dir_all_tracked(&default_workspace)?;

    // system / org: shared trees.
    // - Local / host: symlink to `{app_data}/skills` and `org-skills`.
    // - Docker / remote: keep real directories as overlay mount points. A symlink
    //   inside the mounted home resolves to a host absolute path in the guest
    //   and breaks `skill_read` (SKILL.md not found). Sandbox bind-mounts +
    //   LocalEnv PathMap overlay supply the shared content instead.
    let skills_system = home.join(".pointer").join("skills").join("system");
    let skills_org = home.join(".pointer").join("skills").join("org");
    let mut layout_changed = created_layout;
    let skills_copied = if buckets.is_mount_point() {
        layout_changed |= ensure_real_skill_mount_point(&skills_system)?;
        layout_changed |= ensure_real_skill_mount_point(&skills_org)?;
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
            match linked {
                Ok(created) => layout_changed |= created,
                Err(err) => {
                    log::warn!(
                        "user layout: shared skills bucket link failed ({err:#}); PathMap overlay will serve shared tree"
                    );
                    let _ = std::fs::create_dir_all(bucket);
                }
            }
        }
        0
    } else {
        match link_system_skills_bucket(&skills_system) {
            Ok(created) => {
                layout_changed |= created;
                match link_org_skills_bucket(&skills_org) {
                    Ok(org_created) => layout_changed |= org_created,
                    Err(err) => {
                        log::warn!(
                            "user layout: org skills link failed ({err:#}); PathMap overlay will serve shared tree"
                        );
                        let _ = std::fs::create_dir_all(&skills_org);
                    }
                }
                usize::from(created)
            }
            Err(err) => {
                log::warn!(
                    "user layout: system skills link failed ({err:#}); falling back to copy when possible"
                );
                let _ = std::fs::create_dir_all(&skills_system);
                match link_org_skills_bucket(&skills_org) {
                    Ok(org_created) => layout_changed |= org_created,
                    Err(org_err) => {
                        log::warn!(
                            "user layout: org skills link failed ({org_err:#}); PathMap overlay will serve shared tree"
                        );
                        let _ = std::fs::create_dir_all(&skills_org);
                    }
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
    // Connectors dual buckets: `connectors/user` real dir; `connectors/org` shared link
    // (or real mount point in container tier), same rules as skills buckets above.
    match crate::connectors::registry::ensure_connector_buckets(
        &home,
        buckets.is_mount_point(),
        keep_existing_buckets,
    ) {
        Ok(changed) => layout_changed |= changed,
        Err(err) => log::warn!("user layout: connector buckets failed ({err:#})"),
    }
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

    let changed = created_home
        || layout_changed
        || skills_copied > 0
        || plugins_copied > 0
        || agents_copied > 0;
    if changed {
        log::info!(
            "user layout: created_home={created_home} skills_copied={skills_copied} plugins_copied={plugins_copied} agents_copied={agents_copied} home={} data={}",
            home.display(),
            data.display()
        );
    } else {
        log::debug!(
            "user layout: unchanged home={} data={}",
            home.display(),
            data.display()
        );
    }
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
fn ensure_real_skill_mount_point(bucket: &Path) -> Result<bool> {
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
            return Ok(false);
        } else {
            anyhow::bail!(
                "skills mount point exists and is not a directory/link: {}",
                bucket.display()
            );
        }
    }
    std::fs::create_dir_all(bucket)
        .with_context(|| format!("create skills mount point {}", bucket.display()))?;
    Ok(true)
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
        assert!(UserRelPath::new(UserRootKind::Data, "/home/pointer/.pointer/memories").is_err());
        let rel = UserRelPath::new(UserRootKind::Data, "memories/a.md").unwrap();
        assert_eq!(
            rel.join_host(Path::new("/home"), Path::new("/home/pointer/.pointer")),
            PathBuf::from("/home/pointer/.pointer/memories/a.md")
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

    /// local 档位（单机单用户）：默认工作区落在**家目录下的 `~/.pointer`** 里，不建 `users/<uid>`；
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
            .strip_prefix(&home)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(
            rel,
            ".pointer/workspaces/default",
            "local 档位：默认工作区在 ~/.pointer 下，不建 users/<uid>"
        );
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

    /// 容器档位：默认工作区是 `users/<user_key>/home/.pointer/workspaces/default`，按用户隔离。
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
        assert_eq!(
            rel,
            "users/portal-fanwei1/home/.pointer/workspaces/default"
        );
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
            Path::new("/home/pointer/.pointer/workspaces/default")
        )
        .unwrap());
        // 存储 / UI 契约形态：宿主与容器共用的同一个字符串。
        assert!(is_default_workspace_path(
            "portal:fanwei1",
            "conv-1",
            Path::new("~/.pointer/workspaces/default")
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
        // 「app data 不可用」是进程级开关：local 档位的数据根现在从 home 推，
        // 若并行用例正持有 `TestPointerHome` 覆盖，这里就不再是「解析不出来」。
        let _guard = crate::storage::test_app_data_dir_lock();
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

    /// 系统连接器桶：local 档位软链到 `{app_data}/system-connectors`，沙箱档位为真实挂载点。
    #[test]
    fn ensure_layout_links_system_connector_bucket() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let users = temp.path().join("users");
        let layout =
            ensure_user_layout_at(&users, "carol", "c-1", SkillBucketMode::Symlink).unwrap();
        let system = layout.home.join(".pointer").join("connectors").join("system");
        let shared = crate::connectors::registry::shared_system_connectors_dir().unwrap();
        assert!(crate::skills::shared_link::is_symlink_to(&system, &shared));

        let sandbox =
            ensure_user_layout_at(&users, "carol", "c-1", SkillBucketMode::MountPoint).unwrap();
        assert_eq!(sandbox.home, layout.home);
        let meta = std::fs::symlink_metadata(&system).unwrap();
        assert!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "沙箱档位 system 连接器桶必须是真实目录（挂载点）"
        );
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

    /// 容器档位：媒体目录仍在该用户的 `users/<uid>/home/.pointer` 下，按用户隔离。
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

        for uid in ["alice", "portal:bob"] {
            assert_eq!(
                user_home_host_root(uid, "").unwrap(),
                crate::storage::host_home_dir().unwrap(),
                "{uid} 的 home 必须是宿主家目录"
            );
            assert_eq!(
                user_data_host_root(uid, "").unwrap(),
                crate::storage::host_home_dir().unwrap().join(".pointer"),
                "{uid} 的 data 必须是家目录下的 ~/.pointer"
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
        assert_eq!(
            alice.data.canonicalize().unwrap(),
            host_home.join(".pointer").canonicalize().unwrap(),
            "data 恒等于 home 下的 .pointer"
        );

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
            host_home
                .join(".pointer")
                .join("workspaces")
                .join("default"),
            "默认项目就是 ~/.pointer/workspaces/default"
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

    // ---- 工作区路径的家目录相对形态 + 按档位校验 -------------------------------

    use crate::env::provider::Tier;

    #[cfg(unix)]
    fn symlink_dir(src: &Path, dst: &Path) {
        std::os::unix::fs::symlink(src, dst).unwrap();
    }

    #[cfg(windows)]
    fn symlink_dir(src: &Path, dst: &Path) {
        std::os::windows::fs::symlink_dir(src, dst).unwrap();
    }

    /// 1) `~/.pointer/workspaces/x`：local 展开到传入 home，容器展开到 `/home/pointer`。
    #[test]
    fn home_relative_workspace_expands_per_tier() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let project = home.join(".pointer/workspaces/demo");
        std::fs::create_dir_all(&project).unwrap();
        let real = project.canonicalize().unwrap();

        assert_eq!(
            validate_workspace_for_tier(Tier::Local, "~/.pointer/workspaces/demo", &home).unwrap(),
            real
        );
        // 容器里 `~` 必须展开成 guest home（同一份宿主目录树用同一个字符串）。
        assert_eq!(
            validate_workspace_for_tier(
                Tier::Headless,
                "~/.pointer/workspaces/demo",
                Path::new(crate::env::mounts::GUEST_HOME)
            )
            .unwrap(),
            PathBuf::from("/home/pointer/.pointer/workspaces/demo")
        );
        // 容器档位 + 宿主 home 树：canonicalize 后仍落在 workspaces 前缀内 → 通过。
        assert_eq!(
            validate_workspace_for_tier(Tier::Desktop, "~/.pointer/workspaces/demo", &home).unwrap(),
            real
        );
    }

    /// 2) 容器档位传宿主绝对路径 → 拒绝，且文案带原始路径。
    #[test]
    fn container_rejects_host_absolute_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let host_project = temp.path().join("proj");
        std::fs::create_dir_all(&host_project).unwrap();
        let raw = host_project.display().to_string();

        let error = validate_workspace_for_tier(
            Tier::Desktop,
            &raw,
            Path::new(crate::env::mounts::GUEST_HOME),
        )
        .expect_err("宿主绝对路径在容器里必须拒绝");
        let message = format!("{error:#}");
        assert!(message.contains(&raw), "报错必须带原始路径: {message}");
        assert!(message.contains("沙箱内不可用"), "{message}");
    }

    /// 3) 容器档位传 `~/.pointer/skills` → 拒绝，且是「系统目录」不是「找不到」。
    #[test]
    fn container_rejects_system_dir_under_pointer() {
        let error = validate_workspace_for_tier(
            Tier::Headless,
            "~/.pointer/skills",
            Path::new(crate::env::mounts::GUEST_HOME),
        )
        .expect_err("~/.pointer 下的系统目录不能当工作区");
        let message = format!("{error:#}");
        assert!(message.contains("系统目录"), "{message}");
        assert!(message.contains(".pointer/skills"), "{message}");
    }

    /// 4) local 档位：家目录外的已存在目录照常通过，收缩后仍是绝对路径。
    #[test]
    fn local_accepts_outside_home_and_stays_absolute() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let outside = temp.path().join("外置盘/proj");
        std::fs::create_dir_all(&outside).unwrap();

        let resolved =
            validate_workspace_for_tier(Tier::Local, &outside.display().to_string(), &home).unwrap();
        assert_eq!(resolved, outside.canonicalize().unwrap());
        let contracted = contract_home(&resolved, &home);
        assert_eq!(
            contracted,
            resolved.display().to_string(),
            "家目录外必须保持绝对路径"
        );
        assert!(Path::new(&contracted).is_absolute(), "{contracted}");
    }

    /// 5) `~/../../etc` 这类 `..` 逃逸 → 拒绝（不是字符串比较，是规整后判前缀）。
    #[test]
    fn parent_escape_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".pointer/workspaces")).unwrap();

        let error = validate_workspace_for_tier(Tier::Headless, "~/../../etc", &home)
            .expect_err(".. 逃逸必须拒绝");
        assert!(format!("{error:#}").contains("沙箱内不可用"));
    }

    /// 6) 软链指到 `~/.pointer/workspaces` 之外 → 拒绝（靠 canonicalize 后的前缀）。
    #[test]
    fn symlink_escape_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let workspaces = home.join(".pointer/workspaces");
        std::fs::create_dir_all(&workspaces).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink_dir(&outside, &workspaces.join("escape"));

        let error =
            validate_workspace_for_tier(Tier::Headless, "~/.pointer/workspaces/escape", &home)
                .expect_err("软链指到范围外必须拒绝");
        assert!(format!("{error:#}").contains("沙箱内不可用"));
    }

    /// 7) 空值 → 默认工作区路径（两个档位同一份，宿主与容器同一个字符串）。
    #[test]
    fn empty_selection_falls_back_to_default_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let expected = home.join(".pointer/workspaces/default");

        assert_eq!(
            validate_workspace_for_tier(Tier::Local, "   ", &home).unwrap(),
            expected
        );
        assert_eq!(
            validate_workspace_for_tier(Tier::Headless, "", &home).unwrap(),
            expected
        );
    }

    /// 8) `contract_home` / `expand_home` 往返一致（家目录内、家目录外）。
    #[test]
    fn contract_and_expand_round_trip() {
        let home = Path::new("/home/pointer");
        let inside = home.join(".pointer/workspaces/demo");
        assert_eq!(contract_home(&inside, home), "~/.pointer/workspaces/demo");
        assert_eq!(expand_home("~/.pointer/workspaces/demo", home), inside);
        assert_eq!(contract_home(home, home), "~");
        assert_eq!(expand_home("~", home), home.to_path_buf());
        assert_eq!(expand_home("", home), PathBuf::new());

        let outside = Path::new("/Volumes/外置盘/proj");
        assert_eq!(contract_home(outside, home), "/Volumes/外置盘/proj");
        assert_eq!(expand_home("/Volumes/外置盘/proj", home), outside);

        // 宿主 / 容器两套 home 展开同一份字符串。
        assert_eq!(
            expand_home("~/.pointer/workspaces/demo", Path::new("/Users/x")),
            PathBuf::from("/Users/x/.pointer/workspaces/demo")
        );
        // 前缀相近但不是子目录 → 不收缩（按组件比较）。
        assert_eq!(
            contract_home(Path::new("/home/pointer2/x"), home),
            "/home/pointer2/x"
        );
    }
}
