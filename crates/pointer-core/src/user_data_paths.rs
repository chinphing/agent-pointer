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
pub fn known_users() -> Result<Vec<String>> {
    let root = users_root()?;
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut users = Vec::new();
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
    users.sort();
    users.dedup();
    Ok(users)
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
    user_home_host(&users_root()?, session_user_id, conversation_id)
}

pub fn user_data_host_root(session_user_id: &str, conversation_id: &str) -> Result<PathBuf> {
    let root = user_data_host(&users_root()?, session_user_id, conversation_id)?;
    ensure_data_layout(&root)?;
    Ok(root)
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
    let data = user_data_host(&users_root()?, session_user_id, conversation_id)?;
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
    let Some(tail) = parts.len().checked_sub(3).map(|start| &parts[start..]) else {
        return false;
    };
    tail == ["data", "workspaces", "default"] && parts.contains(&"users")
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
pub fn ensure_user_layout(
    session_user_id: &str,
    conversation_id: &str,
    buckets: SkillBucketMode,
) -> Result<UserLayout> {
    ensure_user_layout_at(&users_root()?, session_user_id, conversation_id, buckets)
}

pub fn ensure_user_layout_at(
    users_root: &Path,
    session_user_id: &str,
    conversation_id: &str,
    buckets: SkillBucketMode,
) -> Result<UserLayout> {
    let home = user_home_host(users_root, session_user_id, conversation_id)?;
    let data = user_data_host(users_root, session_user_id, conversation_id)?;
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
    } else {
        match link_system_skills_bucket(&skills_system) {
            Ok(created) => {
                if let Err(err) = link_org_skills_bucket(&skills_org) {
                    log::warn!(
                        "user layout: org skills symlink failed ({err:#}); PathMap overlay will serve shared tree"
                    );
                    let _ = std::fs::create_dir_all(&skills_org);
                }
                usize::from(created)
            }
            Err(err) => {
                log::warn!(
                    "user layout: system skills symlink failed ({err:#}); falling back to copy when possible"
                );
                let _ = std::fs::create_dir_all(&skills_system);
                if let Err(org_err) = link_org_skills_bucket(&skills_org) {
                    log::warn!(
                        "user layout: org skills symlink failed ({org_err:#}); PathMap overlay will serve shared tree"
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
        "user layout: user={} conversation={} created_home={created_home} skills_copied={skills_copied} plugins_copied={plugins_copied} agents_copied={agents_copied} home={}",
        session_user_id.trim(),
        conversation_id.trim(),
        home.display()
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
    crate::skills::shared_link::ensure_shared_bucket_symlink(bucket, &shared)
}

fn link_org_skills_bucket(bucket: &Path) -> Result<bool> {
    let shared = crate::skills::external::org_skills_cache_dir()?;
    crate::skills::shared_link::ensure_shared_bucket_symlink(bucket, &shared)
}

/// Ensure `bucket` is a real directory suitable as a Docker overlay mount point.
/// Replaces a leftover host→app_data symlink from Local-style layout.
fn ensure_real_skill_mount_point(bucket: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(bucket) {
        if meta.file_type().is_symlink() {
            log::info!(
                "user layout: replace skills symlink {} with real dir (docker mount point)",
                bucket.display()
            );
            // Windows 上目录软链是「目录型重解析点」，`remove_file` 会失败，必须用
            // `remove_dir`；unix 上目录软链只有 `remove_file` 能删。
            remove_dir_symlink(bucket)
                .with_context(|| format!("remove skills symlink {}", bucket.display()))?;
        } else if meta.is_dir() {
            return Ok(());
        } else {
            anyhow::bail!(
                "skills mount point exists and is not a directory/symlink: {}",
                bucket.display()
            );
        }
    }
    std::fs::create_dir_all(bucket)
        .with_context(|| format!("create skills mount point {}", bucket.display()))?;
    Ok(())
}

/// 删除一个**目录软链**（不跟随目标）。
fn remove_dir_symlink(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::fs::remove_dir(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(path)
    }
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

    #[test]
    fn default_user_workspace_lives_in_user_data_tree() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let dir = default_user_workspace("portal:fanwei1").unwrap();
        let rel = dir
            .strip_prefix(temp.path())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(rel, "users/portal-fanwei1/data/workspaces/default");
        assert!(dir.is_dir(), "default workspace must be created");

        assert!(default_user_workspace("").is_err());
        assert!(default_session_workspace("", "").is_err());
    }

    #[test]
    fn default_workspace_matches_host_and_guest_forms() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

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
        assert!(!is_default_workspace_path(
            "portal:other",
            "conv-1",
            &dir
        )
        .unwrap());

        assert!(looks_like_default_workspace_path(&dir));
        assert!(!looks_like_default_workspace_path(Path::new(
            "/tmp/workspaces/default"
        )));
        assert!(!looks_like_default_workspace_path(Path::new(
            "/tmp/users/a/data/workspaces/demo"
        )));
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

    #[test]
    fn media_dirs_are_created_under_user_data() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let dir = media_chat_host_dir("alice", "conv-1").unwrap();
        assert!(dir.is_dir());
        assert!(dir.to_string_lossy().contains("users"));
        assert!(dir.to_string_lossy().contains("media"));
    }
}
