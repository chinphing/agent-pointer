//! 企业技能 / 插件下发。
//!
//! 流程：拉目录 → 与 cache 比对 → 只下载有变化的包 → 解到宿主缓存：
//! - 技能 `library=org`（默认）→ `{app_data}/org-skills/`（用户 home 软链到
//!   此树；容器再 :ro 叠挂 guest `skills/org`）
//! - 技能 `library=user` → `{app_data}/user-skills-dist/` → 物化到
//!   `{home}/.pointer/skills/user/`（可写个人库）
//! - 插件 → `{app_data}/org-plugins/` → 物化到 `plugins/org`
//!
//! 为什么要记两个哈希：
//! - **远端哈希**（zip 的 sha256）决定「要不要重新下载」；
//! - **本地目录哈希**（SKILL.md 的 sha256）决定「员工是不是改过」，改过就不覆盖。
//!
//! 用户树里的 org/user-dist 副本不受 curator 归档；cache 也不进 curator。

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::env::Environment;

use super::{external, provenance};

/// 下发台账：`slug:远端哈希:本地目录哈希`，一行一条。
const ORG_MANIFEST: &str = ".org_manifest";

/// 下发对象类型：技能与插件的落盘位置、目录命名、哈希口径都不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Skill,
    Plugin,
}

impl PackageKind {
    pub fn segment(self) -> &'static str {
        match self {
            Self::Skill => "skills",
            Self::Plugin => "plugins",
        }
    }

    /// Control-plane download cache (shared on the host; not a session root).
    fn cache_root(self) -> Result<PathBuf> {
        match self {
            Self::Skill => external::org_skills_cache_dir(),
            Self::Plugin => org_plugins_cache_dir(),
        }
    }

    fn session_bucket_name(self) -> &'static str {
        match self {
            Self::Skill => "skills",
            Self::Plugin => "plugins",
        }
    }
}

const ORG_PLUGINS_CACHE_DIR: &str = "org-plugins";
const USER_SKILLS_DIST_CACHE_DIR: &str = "user-skills-dist";

/// 共享下发缓存的宿主 IO。
///
/// `{app_data}/org-skills`、`{app_data}/org-plugins`、`{app_data}/user-skills-dist`
/// 是**所有用户共用的缓存**，不在任何用户卷内——系统资源，走宿主视图是对的。
///
/// 用户树（`{home}/.pointer/skills|plugins/...`）**不走这里**：物化链一律用调用方
/// 传进来的 `&dyn Environment`（`user_env(uid, EnvUse::Bootstrap)` /
/// `settings_user_env()` 产出的环境）。全文件只有这一个 `host_env()` 调用点，
/// 由 `env::tests::host_env_call_sites_are_whitelisted` 冻结处数——在别处再直接
/// 要宿主视图，守卫先红。
fn cache_io() -> Arc<dyn Environment> {
    crate::env::host_env()
}

/// Host cache for enterprise plugin zips (`{app_data}/org-plugins/`).
pub fn org_plugins_cache_dir() -> Result<PathBuf> {
    let dir = crate::host::app_data()?.join(ORG_PLUGINS_CACHE_DIR);
    cache_io().create_dir_all(&dir)?;
    Ok(dir)
}

/// Host cache for admin skills marked `library=user` (`{app_data}/user-skills-dist/`).
pub fn user_skills_dist_cache_dir() -> Result<PathBuf> {
    let dir = crate::host::app_data()?.join(USER_SKILLS_DIST_CACHE_DIR);
    cache_io().create_dir_all(&dir)?;
    Ok(dir)
}

/// Backward-compatible name: now the org-plugins **cache**, not process home.
pub fn plugins_root() -> Result<PathBuf> {
    org_plugins_cache_dir()
}

/// 物化链的两侧 IO。
///
/// - `cache`：共享下发缓存（`{app_data}/org-skills`、`org-plugins`、`user-skills-dist`），
///   系统资源，不属于任何用户卷，所以是宿主视图；
/// - `user`：调用方给的这个用户树视图（Bootstrap / 设置页），**用户文件只走它**。
///
/// 两侧分开是这次迁移的要点：缓存与用户树不在同一卷，拿一个环境同时读缓存、写用户树，
/// 只能靠整机直通——那正是要收掉的东西。
#[derive(Clone, Copy)]
struct MaterializeIo<'a> {
    cache: &'a dyn Environment,
    user: &'a dyn Environment,
}

/// 这个用户树里组织包的落地目录（`{home}/.pointer/{skills|plugins}/org`）。
///
/// 路径由调用方给的环境算（`env.home_root()`），不再自己拼宿主路径。调用方传进来的
/// 环境必须已经建过该用户布局（`user_env(.., EnvUse::Bootstrap)` 与
/// `settings_user_env()` 都会建）。
pub fn user_org_bucket(env: &dyn Environment, kind: PackageKind) -> Result<PathBuf> {
    let dir = env
        .home_root()
        .join(".pointer")
        .join(kind.session_bucket_name())
        .join("org");
    if kind != PackageKind::Skill {
        env.create_dir_all(&dir)
            .with_context(|| format!("create user org bucket {}", dir.display()))?;
    } else if let Some(parent) = dir.parent() {
        env.create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }
    Ok(dir)
}

/// 这个用户可写技能库的落地目录（`{home}/.pointer/skills/user`）。
pub fn user_skills_bucket(env: &dyn Environment) -> Result<PathBuf> {
    let dir = env
        .home_root()
        .join(".pointer")
        .join("skills")
        .join("user");
    env.create_dir_all(&dir)
        .with_context(|| format!("create user skills bucket {}", dir.display()))?;
    Ok(dir)
}

fn copy_dir_overwrite(io: MaterializeIo<'_>, src: &Path, dst: &Path) -> Result<()> {
    super::runtime_dirs::with_preserved_skill_runtime_dirs(io.user, dst, || {
        if io.user.exists(dst) {
            io.user
                .remove_dir_all(dst)
                .with_context(|| format!("remove {}", dst.display()))?;
        }
        if let Some(parent) = dst.parent() {
            io.user.create_dir_all(parent)?;
        }
        copy_tree(io, src, dst)
    })
}

/// 递归复制：从缓存读、往用户树写。
///
/// 不用 `copy_file`：它要求源与目标在同一个环境里，而这里源在共享缓存、目标在用户卷。
/// 内容是字节级复制（`read_file` → `write_file`），不保留源文件权限位——组织插件包
/// 由 `import_plugin_zip` 从 zip 解出，本身不带可执行位，两边一致。
fn copy_tree(io: MaterializeIo<'_>, src: &Path, dst: &Path) -> Result<()> {
    io.user.create_dir_all(dst)?;
    for entry in io
        .cache
        .list_dir(src)
        .with_context(|| format!("read {}", src.display()))?
    {
        let name_str = entry.name.as_str();
        // Materialize copies source trees that should not include a portable venv.
        if super::runtime_dirs::is_skill_runtime_dir_name(name_str) {
            continue;
        }
        let to = dst.join(&entry.name);
        if entry.is_dir {
            copy_tree(io, &entry.path, &to)?;
        } else if !entry.is_symlink {
            let bytes = io
                .cache
                .read_file(&entry.path)
                .with_context(|| format!("read {}", entry.path.display()))?;
            io.user.write_file(&to, &bytes).with_context(|| {
                format!("copy {} -> {}", entry.path.display(), to.display())
            })?;
        }
    }
    Ok(())
}

fn copy_meta_file(
    io: MaterializeIo<'_>,
    cache: &Path,
    user_root: &Path,
    name: &str,
) -> Result<()> {
    let src = cache.join(name);
    if !io
        .cache
        .metadata(&src)
        .map(|m| m.is_file)
        .unwrap_or(false)
    {
        return Ok(());
    }
    let dst = user_root.join(name);
    let bytes = io.cache.read_file(&src)?;
    io.user
        .write_file(&dst, &bytes)
        .with_context(|| format!("copy meta {} -> {}", src.display(), dst.display()))?;
    Ok(())
}

/// Copy packages from a host cache into a user-tree bucket.
///
/// Skips a destination that diverges from both the cache and the last
/// materialized hash (employee edited). Overwrites when missing or still
/// matching the previous cache hash.
fn materialize_cache_into(
    io: MaterializeIo<'_>,
    session_user_id: &str,
    kind: PackageKind,
    cache: &Path,
    user_root: &Path,
    label: &str,
) -> Result<usize> {
    let uid = session_user_id.trim();
    let cache_manifest = read_manifest(io.cache, cache);
    let mut user_manifest = read_manifest(io.user, user_root);
    let mut copied = 0usize;
    let mut dirty = false;

    if io
        .cache
        .metadata(cache)
        .map(|m| m.is_dir)
        .unwrap_or(false)
    {
        for entry in io
            .cache
            .list_dir(cache)
            .with_context(|| format!("read {}", cache.display()))?
        {
            if !entry.is_dir {
                continue;
            }
            let path = entry.path;
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let dest = user_root.join(name);
            let cache_hash = match dir_hash(io.cache, kind, &path) {
                Ok(h) => h,
                Err(err) => {
                    log::warn!(
                        "{label} materialize: hash cache package {name} failed: {err:#}"
                    );
                    continue;
                }
            };
            let cache_entry = cache_manifest.get(name).cloned().unwrap_or(ManifestEntry {
                remote_hash: cache_hash.clone(),
                local_hash: cache_hash.clone(),
            });

            if !io
                .user
                .metadata(&dest)
                .map(|m| m.is_dir)
                .unwrap_or(false)
            {
                copy_dir_overwrite(io, &path, &dest)?;
                user_manifest.insert(name.to_string(), cache_entry);
                dirty = true;
                copied += 1;
                continue;
            }

            let user_hash = match dir_hash(io.user, kind, &dest) {
                Ok(h) => h,
                Err(err) => {
                    log::warn!(
                        "{label} materialize: hash user package {name} failed: {err:#}"
                    );
                    continue;
                }
            };
            if user_hash == cache_hash {
                user_manifest.insert(name.to_string(), cache_entry);
                dirty = true;
                continue;
            }
            let still_clean = user_manifest
                .get(name)
                .is_some_and(|e| e.local_hash == user_hash);
            if still_clean {
                copy_dir_overwrite(io, &path, &dest)?;
                user_manifest.insert(name.to_string(), cache_entry);
                dirty = true;
                copied += 1;
                continue;
            }
            log::info!(
                "{label} materialize: keep local edit user={} kind={} package={name}",
                crate::user_key::user_key(uid),
                kind.segment()
            );
        }
    }

    // Drop tracked packages removed from cache when still unmodified.
    // Handmade dirs (no manifest entry) are left alone.
    if io
        .user
        .metadata(user_root)
        .map(|m| m.is_dir)
        .unwrap_or(false)
    {
        let remote_keys: HashSet<String> = cache_manifest.keys().cloned().collect();
        let mut also_present = HashSet::new();
        if io
            .cache
            .metadata(cache)
            .map(|m| m.is_dir)
            .unwrap_or(false)
        {
            for entry in io.cache.list_dir(cache).unwrap_or_default() {
                if entry.is_dir && !entry.name.starts_with('.') {
                    also_present.insert(entry.name);
                }
            }
        }
        let present = if remote_keys.is_empty() {
            also_present
        } else {
            remote_keys.union(&also_present).cloned().collect()
        };
        for entry in io
            .user
            .list_dir(user_root)
            .with_context(|| format!("read {}", user_root.display()))?
        {
            if !entry.is_dir {
                continue;
            }
            let path = entry.path;
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || present.contains(name) {
                continue;
            }
            let unmodified = user_manifest
                .get(name)
                .and_then(|e| dir_hash(io.user, kind, &path).ok().map(|c| c == e.local_hash))
                .unwrap_or(false);
            if unmodified {
                if let Err(err) = io.user.remove_dir_all(&path) {
                    log::warn!(
                        "{label} materialize: remove stale {name} failed: {err}"
                    );
                } else {
                    user_manifest.remove(name);
                    dirty = true;
                    log::info!(
                        "{label} materialize: removed stale package user={} kind={} package={name}",
                        crate::user_key::user_key(uid),
                        kind.segment()
                    );
                }
            }
        }
    }

    // Keep the per-user manifest (tracks local edits); only mirror policy/catalog.
    copy_meta_file(io, cache, user_root, POLICY_FILE)?;
    copy_meta_file(io, cache, user_root, CATALOG_CACHE)?;
    if dirty {
        write_manifest(io.user, user_root, &user_manifest)?;
    }

    log::info!(
        "{label} materialize: user={} kind={} copied={copied} dest={}",
        crate::user_key::user_key(uid),
        kind.segment(),
        user_root.display()
    );
    Ok(copied)
}

/// Materialize org packages into this user's home tree.
///
/// Skills: symlink `{home}/.pointer/skills/org` → `{app_data}/org-skills`
/// (same shared tree Docker overlays into the sandbox). Plugins still copy
/// (no shared mount for plugins).
///
/// `env` 是**这个用户树**的视图（建环境期是 `user_env(uid, EnvUse::Bootstrap)`，
/// 设置页是 `settings_user_env()`）：落地目录由 `env.home_root()` 算，写只走它。
pub fn materialize_org_for_user(
    env: &dyn Environment,
    session_user_id: &str,
    kind: PackageKind,
) -> Result<usize> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        log::info!("org materialize: skip empty user for {}", kind.segment());
        return Ok(0);
    }
    let cache_root = cache_io();
    let io = MaterializeIo {
        cache: cache_root.as_ref(),
        user: env,
    };
    let cache = kind.cache_root()?;
    let user_root = user_org_bucket(env, kind)?;
    if kind == PackageKind::Skill {
        // Docker / remote: guest already bind-mounts `{app_data}/org-skills`.
        // Do not symlink under the mounted home (host abs path breaks skill_read).
        // 判据问**这个视图**（桶是不是容器挂载点），不再自己读档位开关。
        if env.shared_skill_buckets_are_mount_points() {
            log::info!(
                "org materialize: skip skills symlink/copy (docker/remote shared overlay) user={}",
                crate::user_key::user_key(uid)
            );
            return Ok(0);
        }
        // 已有可用链接就保持（local 档位的桶归桌面壳启动管），只有断链 / 缺失才建。
        match crate::skills::shared_link::ensure_shared_bucket_link_keep_valid(&user_root, &cache) {
            Ok(created) => {
                log::info!(
                    "org materialize: skills link user={} created={created} dest={}",
                    crate::user_key::user_key(uid),
                    user_root.display()
                );
                return Ok(usize::from(created));
            }
            Err(err) => {
                log::warn!(
                    "org materialize: skills link failed ({err:#}); falling back to copy user={}",
                    crate::user_key::user_key(uid)
                );
            }
        }
    }
    materialize_cache_into(io, uid, kind, &cache, &user_root, "org")
}

/// Copy admin `library=user` skills into `{home}/.pointer/skills/user`.
pub fn materialize_user_dist_for_user(
    env: &dyn Environment,
    session_user_id: &str,
) -> Result<usize> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        log::info!("user-dist materialize: skip empty user");
        return Ok(0);
    }
    let cache_root = cache_io();
    let io = MaterializeIo {
        cache: cache_root.as_ref(),
        user: env,
    };
    let cache = user_skills_dist_cache_dir()?;
    let user_root = user_skills_bucket(env)?;
    materialize_cache_into(io, uid, PackageKind::Skill, &cache, &user_root, "user-dist")
}

/// Best-effort: org (+ plugins) then user-library skill dist.
///
/// `env` 见 [`materialize_org_for_user`]。
pub fn materialize_all_for_user(env: &dyn Environment, session_user_id: &str) {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return;
    }
    for kind in [PackageKind::Skill, PackageKind::Plugin] {
        if let Err(err) = materialize_org_for_user(env, uid, kind) {
            log::warn!(
                "org materialize kind={} user={}: {err:#}",
                kind.segment(),
                crate::user_key::user_key(uid)
            );
        }
    }
    if let Err(err) = materialize_user_dist_for_user(env, uid) {
        log::warn!(
            "user-dist materialize user={}: {err:#}",
            crate::user_key::user_key(uid)
        );
    }
}

/// 该用户树的视图，给「只有 uid、没有现成环境」的物化 / 反物化调用点用。
///
/// 启用 / 禁用 / 按需安装都发生在设置侧，容器可能还没建：写的又是容器要挂载的那份
/// 宿主用户树，所以取 `EnvUse::Bootstrap`（与 `SessionEnv::open_local` 同一理由）。
/// 这不是回落——拿不到环境就报错，调用方不退回整机宿主视图。
fn user_tree_env(session_user_id: &str) -> Result<Arc<dyn Environment>> {
    crate::env::session_env::user_env(
        session_user_id,
        crate::env::session_env::EnvUse::Bootstrap,
    )
}

/// 插件目录的内容哈希：所有文件的 (相对路径, 内容 sha256) 排序后再哈希。
/// 技能用 `SKILL.md` 单文件哈希就够，插件没有统一入口文件，只能整目录算。
///
/// `io` 按目录归属给：共享缓存里的包用 [`cache_io`]，用户树里的副本用调用方传的
/// 用户环境（读用户文件不能借宿主视图）。
pub fn plugin_dir_hash(io: &dyn Environment, dir: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};

    let opts = crate::env::WalkOptions::new(64)
        .with_hidden(true)
        .with_git_metadata(false);
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in io.walk(dir, opts)? {
        if entry.is_dir || entry.is_symlink {
            continue;
        }
        let rel = entry
            .path
            .strip_prefix(dir)
            .unwrap_or(&entry.path)
            .to_string_lossy()
            .replace('\\', "/");
        let digest = Sha256::digest(io.read_file(&entry.path)?);
        files.push((rel, format!("{digest:x}")));
    }
    files.sort();

    let mut hasher = Sha256::new();
    for (rel, digest) in &files {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 安装目录名：技能用资源 slug，插件用插件自己的 id（`import_plugin_zip` 就是这么建的目录）。
fn install_key(kind: PackageKind, remote: &RemoteSkill) -> Result<String> {
    match kind {
        PackageKind::Skill => Ok(remote.slug.trim().to_string()),
        PackageKind::Plugin => remote
            .plugin_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| anyhow!("插件资源缺少 pluginId，无法确定安装目录")),
    }
}

/// 这个包是否在「已启用集合」里。
///
/// 技能的 install key 是资源 slug（`SkillDef.id` 也是 slug），插件的 install key
/// 是 `plugin_id`：两者都只按 key 判。
fn is_enabled(key: &str, enabled: &HashSet<String>) -> bool {
    enabled.contains(key)
}

/// 目录内容哈希：`io` 必须是这个目录所属的那一侧（缓存 / 用户树）。
fn dir_hash(io: &dyn Environment, kind: PackageKind, dir: &Path) -> Result<String> {
    match kind {
        PackageKind::Skill => provenance::skill_dir_hash(io, dir),
        PackageKind::Plugin => plugin_dir_hash(io, dir),
    }
}

/// 远端清单里的一条技能。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, serde::Serialize)]
pub struct RemoteSkill {
    pub slug: String,
    #[serde(default)]
    pub name: String,
    /// 简介。控制面当前不下发，缺省为空；设置页「可启用」区有值才展示。
    #[serde(default)]
    pub description: String,
    /// 插件自己的 id（`pointer-plugin.toml` 里的 id），仅插件用。
    #[serde(default, rename = "pluginId")]
    pub plugin_id: Option<String>,
    pub version: String,
    /// zip 的 sha256（与 admin 侧 `dir_hash` 同义）。
    pub hash: String,
    #[serde(default, rename = "sizeBytes")]
    pub size_bytes: i64,
    /// `optional`（默认）/ `default_on`：控制面设置的启用策略。
    #[serde(default)]
    pub activation: String,
    /// Skill library target: `org` (shared read-only, default) or `user` (per-user writable).
    #[serde(default = "default_skill_library")]
    pub library: String,
    /// 相对路径（admin 返回 `/auth/partner/skills/...`），客户端自行拼 base。
    pub url: String,
    /// 市场头像地址（`/auth/partner/<segment>/<slug>/<version>/avatar`，也可能是绝对 URL）。
    /// 空串表示没有头像；不进目录哈希，旧缓存缺这个字段也能正常反序列化。
    #[serde(default, rename = "avatarUrl")]
    pub avatar_url: String,
    /// 技能分类（控制面从资源 payload 下发，值保持原文）。
    /// 不进目录哈希，旧缓存缺这个字段也能正常反序列化。
    #[serde(default)]
    pub categories: Vec<String>,
    /// 插件详情预览（控制面发布时解析好随目录下发）；旧缓存/旧控制面缺省为 None。
    /// 不进目录哈希：补预览字段不触发客户端重同步。
    #[serde(default)]
    pub preview: Option<OrgPluginPreview>,
}

fn default_skill_library() -> String {
    "org".to_string()
}

impl RemoteSkill {
    fn is_default_on(&self) -> bool {
        self.activation.trim() == "default_on"
    }

    fn is_user_library(&self) -> bool {
        self.library.trim().eq_ignore_ascii_case("user")
    }
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct Catalog {
    /// 控制面的键随类型变化：技能是 `skills`，插件是 `plugins`。
    /// 少写这个 alias 会把插件目录静默解析成空列表。
    #[serde(default, alias = "plugins")]
    pub skills: Vec<RemoteSkill>,
    #[serde(default, rename = "catalogHash")]
    pub catalog_hash: String,
    /// 管理端配置的推荐位 slug（有序）。未配置 / 老控制面 = 空。
    /// 不进 `catalog_hash`，也不影响包同步。
    #[serde(default)]
    pub recommended: Vec<String>,
}

/// 未下载企业插件详情里的中英标签 / 提示词。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OrgPluginPreviewTag {
    #[serde(default)]
    pub zh: String,
    #[serde(default)]
    pub en: String,
}

/// 未下载企业插件详情里的自带技能摘要。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OrgPluginPreviewSkill {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// 未下载企业插件的详情预览（从 zip 内 manifest / SKILL.md 解析，不落盘安装）。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrgPluginPreview {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<OrgPluginPreviewTag>,
    #[serde(default)]
    pub quick_prompts: Vec<OrgPluginPreviewTag>,
    #[serde(default)]
    pub default_init_prompt: Option<OrgPluginPreviewTag>,
    #[serde(default)]
    pub skills: Vec<OrgPluginPreviewSkill>,
    #[serde(default)]
    pub is_expert: bool,
    /// 插件分类 id（manifest `metadata.categoryId`，值保持原文）；旧缓存缺省为 None。
    #[serde(default)]
    pub category_id: Option<String>,
}

/// 企业目录里的一条插件。`installed=false` 表示只在清单里，还没下载到本地。
///
/// 桌面端 Tauri 命令与 Web server 共用同一份视图，避免两端字段 / 序列化漂移。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrgPluginView {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub plugin_id: Option<String>,
    /// 简介（控制面目录可能不下发，缺省空串）。
    #[serde(default)]
    pub description: String,
    pub version: String,
    pub size_bytes: i64,
    /// `optional` / `default_on`
    pub activation: String,
    pub installed: bool,
    /// 控制面头像地址（`/auth/partner/plugins/<slug>/<version>/avatar`）；没有头像时为空串。
    pub avatar_url: String,
    /// 目录随附的详情预览（标签 / 示例问题 / 自带技能）；旧缓存可能没有。
    #[serde(default)]
    pub preview: Option<OrgPluginPreview>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ManifestEntry {
    remote_hash: String,
    local_hash: String,
}

/// 读下发台账。`io` 必须是 `root` 所属的那一侧：缓存用 [`cache_io`]，用户树用调用方
/// 传进来的用户环境（用户文件不借宿主视图读）。
fn read_manifest(io: &dyn Environment, root: &Path) -> HashMap<String, ManifestEntry> {
    let mut out = HashMap::new();
    let Ok(raw) = io.read_to_string(&root.join(ORG_MANIFEST)) else {
        return out;
    };
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, ':');
        let (Some(slug), Some(remote), Some(local)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        out.insert(
            slug.trim().to_string(),
            ManifestEntry {
                remote_hash: remote.trim().to_string(),
                local_hash: local.trim().to_string(),
            },
        );
    }
    out
}

fn write_manifest(
    io: &dyn Environment,
    root: &Path,
    entries: &HashMap<String, ManifestEntry>,
) -> Result<()> {
    let path = root.join(ORG_MANIFEST);
    let mut slugs: Vec<&String> = entries.keys().collect();
    slugs.sort();
    let mut body = String::from("# slug:remote_hash:local_hash\n");
    for slug in slugs {
        let entry = &entries[slug];
        body.push_str(&format!(
            "{}:{}:{}\n",
            slug, entry.remote_hash, entry.local_hash
        ));
    }
    let tmp = root.join(format!("{ORG_MANIFEST}.part"));
    io.write_file(&tmp, body.as_bytes())?;
    io.rename(&tmp, &path)?;
    Ok(())
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    pub download: Vec<RemoteSkill>,
    pub unchanged: Vec<String>,
    /// 远端有、本地没装、且**不在已启用集合**里：只留元数据，等员工启用后再下载。
    pub deferred: Vec<RemoteSkill>,
    /// (slug, 原因)：本地有改动，保留本地不覆盖。
    pub blocked: Vec<(String, String)>,
    /// 远端已下架、且本地未被改动的目录。
    pub remove: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub installed: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    /// 按需安装、本次没下载的（插件 `optional`）。
    pub deferred: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// 纯计算：对比本地目录与远端清单，决定要下载/删除什么。不碰网络。
///
/// `root` 是共享下发缓存（系统资源），IO 走 [`cache_io`]；用户树不经过这里。
///
/// `enabled` 是「已启用集合」（install key 口径：技能 = 资源 slug，插件 = plugin_id）。
/// 平台包按需下发：只有已启用的包才下载；未启用的只留元数据（`deferred`）。
/// 已经躺在缓存里但未启用的包**不删也不刷新**——历史下载不做迁移清理。
pub fn plan(
    root: &Path,
    kind: PackageKind,
    catalog: &Catalog,
    enabled: &HashSet<String>,
) -> Result<SyncPlan> {
    let mut out = SyncPlan::default();
    let io = cache_io();
    let manifest = read_manifest(io.as_ref(), root);
    let mut remote: HashSet<String> = HashSet::new();

    for skill in &catalog.skills {
        let slug = skill.slug.trim();
        if slug.is_empty() {
            continue;
        }
        let key = match install_key(kind, skill) {
            Ok(key) => key,
            Err(err) => {
                out.blocked.push((slug.to_string(), err.to_string()));
                continue;
            }
        };
        remote.insert(key.clone());

        let dir = root.join(&key);
        let entry = manifest.get(&key);

        if !io.metadata(&dir).map(|m| m.is_dir).unwrap_or(false) {
            // 平台包按需下发：只有已启用的包才下载，其余留元数据等员工启用。
            if !is_enabled(&key, enabled) {
                out.deferred.push(skill.clone());
                continue;
            }
            out.download.push(skill.clone());
            continue;
        }

        if !is_enabled(&key, enabled) {
            // 已下载但未启用：留在缓存里不动（历史包不主动删），也不刷新版本。
            continue;
        }

        let Some(entry) = entry else {
            // 目录在、但没有下发记录：不是我们装的，不碰。
            out.blocked
                .push((key, "目录已存在且无下发记录".to_string()));
            continue;
        };

        let current = dir_hash(io.as_ref(), kind, &dir).ok();
        if current.as_deref() != Some(entry.local_hash.as_str()) {
            out.blocked
                .push((key, "本地已修改，跳过覆盖".to_string()));
            continue;
        }

        if entry.remote_hash == skill.hash {
            out.unchanged.push(key);
        } else {
            out.download.push(skill.clone());
        }
    }

    if io.metadata(root).map(|m| m.is_dir).unwrap_or(false) {
        for entry in io
            .list_dir(root)
            .with_context(|| format!("读取 {}", root.display()))?
        {
            if !entry.is_dir {
                continue;
            }
            let path = entry.path;
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || remote.contains(name) {
                continue;
            }
            let unmodified = manifest
                .get(name)
                .and_then(|e| dir_hash(io.as_ref(), kind, &path).ok().map(|c| c == e.local_hash))
                .unwrap_or(false);
            if unmodified {
                out.remove.push(name.to_string());
            } else {
                out.blocked
                    .push((name.to_string(), "远端已下架但本地有改动".to_string()));
            }
        }
    }

    Ok(out)
}

/// 把计划落到磁盘。`packages` 里是要下载的包的字节（key = 安装目录名）。
///
/// `root` 是共享下发缓存（系统资源），IO 走 [`cache_io`]；用户树不经过这里。
pub fn apply(
    root: &Path,
    kind: PackageKind,
    plan: &SyncPlan,
    packages: &HashMap<String, Vec<u8>>,
) -> Result<SyncReport> {
    let mut report = SyncReport {
        unchanged: plan.unchanged.clone(),
        deferred: plan.deferred.iter().map(|item| item.slug.clone()).collect(),
        ..Default::default()
    };
    report.failed.extend(plan.blocked.iter().cloned());

    let io = cache_io();
    let mut manifest = read_manifest(io.as_ref(), root);
    let mut manifest_dirty = false;

    for skill in &plan.download {
        let key = match install_key(kind, skill) {
            Ok(key) => key,
            Err(err) => {
                report.failed.push((skill.slug.clone(), err.to_string()));
                continue;
            }
        };
        let Some(bytes) = packages.get(&skill.slug) else {
            report
                .failed
                .push((key, "下载失败".to_string()));
            continue;
        };

        let installed: Result<PathBuf> = match kind {
            PackageKind::Skill => {
                let target = root.join(&key);
                // Preserve .venv on the final slug dir across zip replace / rename.
                super::runtime_dirs::with_preserved_skill_runtime_dirs(io.as_ref(), &target, || {
                    external::import_skill_zip_into(root, bytes).and_then(|(dir_name, path)| {
                        if dir_name == key {
                            return Ok(path);
                        }
                        // zip 里的技能名与资源 slug 可能不同（中文名 vs 英文 slug），
                        // 目录统一按 slug 命名，避免两套名字并存。
                        if io.exists(&target) {
                            io.remove_dir_all(&target)?;
                        }
                        io.rename(&path, &target).with_context(|| {
                            format!("重命名 {} -> {}", path.display(), target.display())
                        })?;
                        Ok(target.clone())
                    })
                })
            }
            PackageKind::Plugin => crate::plugins::importer::import_plugin_zip(io.as_ref(), bytes, root)
                .map_err(|e| anyhow!(e.to_string()))
                .and_then(|reports| {
                    if reports.len() != 1 {
                        return Err(anyhow!(
                            "插件包应只含一个插件，实际 {} 个",
                            reports.len()
                        ));
                    }
                    let report = &reports[0];
                    if report.plugin_id != key {
                        return Err(anyhow!(
                            "插件 id 不匹配：包内为 {}，资源声明为 {key}",
                            report.plugin_id
                        ));
                    }
                    Ok(report.target_dir.clone())
                }),
        };

        match installed.and_then(|target| {
            let local_hash = dir_hash(io.as_ref(), kind, &target)?;
            Ok((target, local_hash))
        }) {
            Ok((_target, local_hash)) => {
                manifest.insert(
                    key.clone(),
                    ManifestEntry {
                        remote_hash: skill.hash.clone(),
                        local_hash,
                    },
                );
                manifest_dirty = true;
                report.installed.push(key);
            }
            Err(err) => report.failed.push((key, err.to_string())),
        }
    }

    for key in &plan.remove {
        let dir = root.join(key);
        if let Err(err) = io.remove_dir_all(&dir) {
            report
                .failed
                .push((key.clone(), format!("删除失败：{err}")));
            continue;
        }
        manifest.remove(key);
        manifest_dirty = true;
        report.removed.push(key.clone());
    }

    if manifest_dirty {
        write_manifest(io.as_ref(), root, &manifest)?;
    }

    Ok(report)
}

/// 企业策略文件：`default_on` 的技能 id 列表，由 `sync` 写、`manifest_to_skill` /
/// `resolve_skill_ids` 读。
const POLICY_FILE: &str = ".org_policy.json";

#[derive(Debug, Default, Clone, serde::Serialize, Deserialize)]
struct Policy {
    #[serde(default, rename = "defaultOn")]
    default_on: Vec<String>,
}

/// 策略文件在共享缓存里（`{app_data}/org-skills|user-skills-dist`）：系统资源，
/// 走 [`cache_io`]。用户树里的那份是 `materialize_cache_into` 复制过去的镜像。
fn write_policy(root: &Path, default_on: Vec<String>) -> Result<()> {
    let io = cache_io();
    let path = root.join(POLICY_FILE);
    let body = serde_json::to_vec_pretty(&Policy { default_on })?;
    let tmp = root.join(format!("{POLICY_FILE}.part"));
    io.write_file(&tmp, &body)?;
    io.rename(&tmp, &path)?;
    Ok(())
}

fn read_policy(root: &Path) -> Vec<String> {
    let Ok(raw) = cache_io().read_to_string(&root.join(POLICY_FILE)) else {
        return Vec::new();
    };
    serde_json::from_str::<Policy>(&raw)
        .map(|p| p.default_on)
        .unwrap_or_default()
}

/// 缓存：技能目录每次加载都会问一遍，不能每个技能读一次文件。
/// 用 (mtime, 长度) 当 key——文件一变就重读，测试里也不会有陈旧值。
/// 策略缓存：(文件 mtime, 长度, 解析结果)。
type PolicyCache = std::sync::Mutex<Option<(std::time::SystemTime, u64, Vec<String>)>>;

fn policy_root_for_default_on() -> Option<PathBuf> {
    // Always read the host control-plane cache: Docker mounts that tree `:ro`
    // into the guest, so the agent process can still open the file on the host.
    external::org_skills_cache_dir().ok()
}

fn cached_default_on() -> Vec<String> {
    use std::sync::OnceLock;

    static CACHE: OnceLock<PolicyCache> = OnceLock::new();
    let Some(root) = policy_root_for_default_on() else {
        return Vec::new();
    };
    let path = root.join(POLICY_FILE);
    let Ok(meta) = cache_io().metadata(&path) else {
        return Vec::new();
    };
    let key = (meta.modified.unwrap_or(std::time::UNIX_EPOCH), meta.len);

    let cell = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = match cell.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some((mtime, len, ids)) = guard.as_ref() {
        if *mtime == key.0 && *len == key.1 {
            return ids.clone();
        }
    }
    let fresh = read_policy(&root);
    *guard = Some((key.0, key.1, fresh.clone()));
    fresh
}

/// 该技能是否被企业设为「默认启用」。
pub fn is_default_on(skill_id: &str) -> bool {
    cached_default_on().iter().any(|id| id == skill_id)
}

/// 企业设为 `default_on` 的技能 id（供 agent 解析默认技能列表时合并）。
pub fn default_on_skill_ids() -> Vec<String> {
    cached_default_on()
}

/// 目录缓存：让 UI 能列出「企业提供了哪些插件、哪些还没装」。
const CATALOG_CACHE: &str = ".org_catalog.json";

fn write_catalog_cache(root: &Path, catalog: &Catalog) -> Result<()> {
    let io = cache_io();
    let path = root.join(CATALOG_CACHE);
    let body = serde_json::to_vec_pretty(catalog)?;
    let tmp = root.join(format!("{CATALOG_CACHE}.part"));
    io.write_file(&tmp, &body)?;
    io.rename(&tmp, &path)?;
    Ok(())
}

fn read_catalog_cache_at(root: &Path) -> Vec<RemoteSkill> {
    let Ok(raw) = cache_io().read_to_string(&root.join(CATALOG_CACHE)) else {
        return Vec::new();
    };
    serde_json::from_str::<Catalog>(&raw)
        .map(|c| c.skills)
        .unwrap_or_default()
}

/// 读上次同步下来的目录（不联网）。UI 用它列出可安装的插件。
///
/// Skills merge `org-skills` + `user-skills-dist` caches.
pub fn read_catalog_cache(kind: PackageKind) -> Vec<RemoteSkill> {
    match kind {
        PackageKind::Plugin => {
            let Ok(root) = kind.cache_root() else {
                return Vec::new();
            };
            read_catalog_cache_at(&root)
        }
        PackageKind::Skill => {
            let mut out = Vec::new();
            if let Ok(root) = external::org_skills_cache_dir() {
                out.extend(read_catalog_cache_at(&root));
            }
            if let Ok(root) = user_skills_dist_cache_dir() {
                out.extend(read_catalog_cache_at(&root));
            }
            out.sort_by(|a, b| a.slug.cmp(&b.slug));
            out
        }
    }
}

fn read_catalog_recommended_at(root: &Path) -> Vec<String> {
    let Ok(raw) = cache_io().read_to_string(&root.join(CATALOG_CACHE)) else {
        return Vec::new();
    };
    serde_json::from_str::<Catalog>(&raw)
        .map(|c| c.recommended)
        .unwrap_or_default()
}

/// 读上次同步下来的推荐位 slug（有序，不联网）。未同步 / 老控制面 → 空。
///
/// 技能读 org 缓存（`user-skills-dist` 只放 user 库条目，推荐位以 org 缓存为准，
/// 缺失时再兜底读 user 缓存）。
pub fn read_catalog_recommended(kind: PackageKind) -> Vec<String> {
    match kind {
        PackageKind::Plugin => match kind.cache_root() {
            Ok(root) => read_catalog_recommended_at(&root),
            Err(_) => Vec::new(),
        },
        PackageKind::Skill => {
            if let Ok(root) = external::org_skills_cache_dir() {
                let list = read_catalog_recommended_at(&root);
                if !list.is_empty() {
                    return list;
                }
            }
            match user_skills_dist_cache_dir() {
                Ok(root) => read_catalog_recommended_at(&root),
                Err(_) => Vec::new(),
            }
        }
    }
}

/// 企业下发包头像缓存根：`{app_data}/org-marketplace/avatars/{skills|plugins}`。
///
/// 刻意不放在 `org-skills` / `org-plugins` / `user-skills-dist` 下面——那三个目录
/// 会被当成本地包目录扫描 / 清理，头像缓存不能混进去。
fn org_avatar_root(kind: PackageKind) -> Result<PathBuf> {
    Ok(crate::host::app_data()?
        .join("org-marketplace")
        .join("avatars")
        .join(kind.segment()))
}

/// 企业下发包（技能 / 插件）头像：读目录缓存 → 取该 slug 的 `avatarUrl` →
/// 带 Bearer 拉取并缓存到 `{app_data}/org-marketplace/avatars/<kind>/<slug>/<version>.<ext>`。
///
/// 拉取 / 缓存逻辑与连接器市场共用 [`crate::marketplace_avatar::cached_avatar_path`]。
/// - 目录缓存里没有该 slug，或条目没有 `avatarUrl` → `Ok(None)`（前端回退首字占位）。
/// - 拉取失败 / 404 → `Ok(None)`，不写负缓存（下次调用会重试）。
pub async fn org_package_avatar_path(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    slug: &str,
) -> Result<Option<PathBuf>> {
    if !crate::marketplace_avatar::is_safe_avatar_slug(slug) {
        return Ok(None);
    }
    let Some(item) = read_catalog_cache(kind)
        .into_iter()
        .find(|item| item.slug.trim() == slug.trim())
    else {
        return Ok(None);
    };
    if item.avatar_url.trim().is_empty() {
        return Ok(None);
    }
    crate::marketplace_avatar::cached_avatar_path(
        auth,
        &org_avatar_root(kind)?,
        crate::marketplace_avatar::RemoteAvatar {
            slug: &item.slug,
            version: &item.version,
            avatar_url: &item.avatar_url,
        },
    )
    .await
}

/// 目录缓存里的平台技能 id 集合（只收稳定 slug），用来区分「平台技能」与员工
/// 自己导入的技能：前者未启用就不进注册表，后者不受影响。
pub fn platform_skill_ids() -> HashSet<String> {
    let mut out = HashSet::new();
    for item in read_catalog_cache(PackageKind::Skill) {
        let slug = item.slug.trim();
        if !slug.is_empty() {
            out.insert(slug.to_string());
        }
    }
    out
}

/// 设置页「可启用」区的一条平台技能：目录缓存里有、本地还没下载。
///
/// `id` 用目录里的稳定 slug（缺 slug 才退回显示名）：员工勾选后写进
/// `agentSkillState`，由设置保存路径触发按需下载。技能包内 `SkillDef.id`
/// 也取同一个 slug（包内 `slug` 优先，其次安装目录名），两边键一致。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct AvailableOrgSkill {
    pub id: String,
    pub slug: String,
    pub name: String,
    /// 简介。控制面还没下发时为空，UI 自行退回 slug。
    #[serde(default)]
    pub description: String,
    pub library: String,
    pub version: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: i64,
    /// 该用户当前是否已启用：`true` 但不在注册表里 = 正在下载。
    pub enabled: bool,
    /// 企业策略 `default_on`：没被员工显式关掉时默认启用。
    #[serde(default, rename = "defaultEnabled")]
    pub default_enabled: bool,
    /// 市场头像地址（目录条目原样透传）；空串表示没有头像。
    #[serde(default, rename = "avatarUrl")]
    pub avatar_url: String,
    /// 技能分类（目录条目原样透传）；缺省为空数组。
    #[serde(default)]
    pub categories: Vec<String>,
}

/// 某个平台技能键（slug）当前的落盘状态（下载轮询用）。
///
/// 只读内存注册表得出，不触发全量重扫；下载线程落盘后已自行 `reload_meta`。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrgSkillInstallStatus {
    /// 查询时传入的键（原样回传，调用方按它对应回「可启用」条目）。
    pub key: String,
    /// 是否已落盘（注册表里能找到）。
    pub installed: bool,
    /// 落盘后的技能定义；未落盘时不序列化该字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill: Option<crate::models::SkillDef>,
}

/// 目录条目在 UI 侧的稳定键：优先用 slug（目录名、下载 URL、本地包目录都
/// 按它对齐），没有 slug 才退回显示名。显示名会随语言/运营改，不能当启用键。
fn available_key(item: &RemoteSkill) -> String {
    let slug = item.slug.trim();
    if !slug.is_empty() {
        return slug.to_string();
    }
    item.name.trim().to_string()
}

/// 目录缓存 → 「可启用」列表：去掉已经落到本机（`present`）的，其余带上启用标记。
pub fn available_from_catalog(
    items: Vec<RemoteSkill>,
    present: &HashSet<String>,
    enabled: &HashSet<String>,
) -> Vec<AvailableOrgSkill> {
    items
        .into_iter()
        .filter(|item| {
            let key = available_key(item);
            !(present.contains(&key) || present.contains(item.slug.trim()))
        })
        .map(|item| {
            let id = available_key(&item);
            let slug = item.slug.trim().to_string();
            let name = item.name.trim();
            let default_enabled = item.is_default_on();
            // 启用键就是 slug（= `SkillDef.id`），不再认显示名 / 包内 name。
            let enabled = enabled.contains(&id);
            AvailableOrgSkill {
                enabled,
                id,
                slug,
                name: if name.is_empty() {
                    item.slug.trim().to_string()
                } else {
                    name.to_string()
                },
                description: item.description.trim().to_string(),
                library: item.library.trim().to_string(),
                version: item.version.trim().to_string(),
                size_bytes: item.size_bytes,
                default_enabled,
                avatar_url: item.avatar_url.trim().to_string(),
                categories: item
                    .categories
                    .iter()
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect(),
            }
        })
        .collect()
}

/// 读目录缓存（不联网）后转成「可启用」列表。
pub fn available_org_skills(
    present: &HashSet<String>,
    enabled: &HashSet<String>,
) -> Vec<AvailableOrgSkill> {
    available_from_catalog(read_catalog_cache(PackageKind::Skill), present, enabled)
}

/// 读本地缓存里的企业技能包正文（设置页详情用；未安装 / 已停用但缓存仍在）。
///
/// 只读共享缓存，不联网、不下载。按目录条目的 `library` 选缓存根（org →
/// `org-skills`，user → `user-skills-dist`），另一个根兜底；目录缓存里没有该条目
/// 时按 `key` 当目录名两个根都试。返回 `(SKILL.md 正文, SKILL.md 路径)`；
/// 未缓存 / 读不到返回 `None`。
pub fn read_cached_skill_instructions(key: &str) -> Option<(String, PathBuf)> {
    let key = key.trim();
    if key.is_empty() || key.contains(['/', '\\']) || key.contains("..") {
        return None;
    }
    let item = read_catalog_cache(PackageKind::Skill)
        .into_iter()
        .find(|item| catalog_item_matches(PackageKind::Skill, item, key));
    let dir_name = item
        .as_ref()
        .map(|item| item.slug.trim().to_string())
        .filter(|slug| !slug.is_empty())
        .unwrap_or_else(|| key.to_string());
    if dir_name.contains(['/', '\\']) || dir_name.contains("..") {
        return None;
    }

    let org_root = external::org_skills_cache_dir().ok();
    let user_root = user_skills_dist_cache_dir().ok();
    let roots = match item.as_ref().map(|item| item.is_user_library()) {
        Some(true) => [user_root, org_root],
        _ => [org_root, user_root],
    };

    let io = cache_io();
    for root in roots.into_iter().flatten() {
        let dir = root.join(&dir_name);
        let Some(manifest) = external::manifest_path_in_dir(io.as_ref(), &dir) else {
            continue;
        };
        if let Ok((_name, body)) = external::read_skill_instructions_from_dir(io.as_ref(), &dir) {
            let body = super::substitute_base_dir_in_skill_body(&body, &dir);
            return Some((body, manifest));
        }
    }
    None
}

/// 用户设置里各 agent 显式 `on` 的技能 id 并集（`agentSkillState`）。
///
/// 只看 `on`：`off` 是「减掉」，不算启用；企业 `default_on` 由
/// [`enabled_skill_ids_for_user`] 另外并入。
pub fn union_enabled_skill_ids(user: &crate::models::UserSettings) -> HashSet<String> {
    let mut out = HashSet::new();
    for toggles in user.agent_skill_state.values() {
        for (id, toggle) in toggles {
            if !matches!(toggle, crate::models::SkillToggle::On) {
                continue;
            }
            let id = id.trim();
            if !id.is_empty() {
                out.insert(id.to_string());
            }
        }
    }
    out
}

/// 指定用户的已启用技能 id 并集：显式 `on` ∪ 企业 `default_on`。
///
/// `default_on` 恒算启用：员工关掉只影响注入（`resolve_skill_ids` 的 `off`），
/// 包不删 —— 否则设置页没法把它重新勾回来。没有用户 / 读不到设置 → 空集合。
pub fn enabled_skill_ids_for_user(session_user_id: &str) -> HashSet<String> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return HashSet::new();
    }
    match crate::storage::load_user_settings_for(uid) {
        Ok(user) => {
            let mut out = union_enabled_skill_ids(&user);
            out.extend(default_on_skill_ids());
            out
        }
        Err(err) => {
            log::warn!(
                "org skills: read enabled set failed user={}: {err:#}",
                crate::user_key::user_key(uid)
            );
            HashSet::new()
        }
    }
}

/// 当前会话用户的已启用技能 id 并集。拿不到身份 → 空集合。
pub fn enabled_skill_ids_current() -> HashSet<String> {
    match crate::session_user_env::current_identity() {
        Some(uid) => enabled_skill_ids_for_user(&uid),
        None => HashSet::new(),
    }
}

fn split_skill_catalog(catalog: &Catalog) -> (Catalog, Catalog) {
    let mut org = Catalog {
        catalog_hash: catalog.catalog_hash.clone(),
        skills: Vec::new(),
        recommended: catalog.recommended.clone(),
    };
    let mut user = Catalog {
        catalog_hash: catalog.catalog_hash.clone(),
        skills: Vec::new(),
        recommended: catalog.recommended.clone(),
    };
    for skill in &catalog.skills {
        if skill.is_user_library() {
            user.skills.push(skill.clone());
        } else {
            org.skills.push(skill.clone());
        }
    }
    (org, user)
}

fn merge_sync_reports(mut a: SyncReport, b: SyncReport) -> SyncReport {
    a.installed.extend(b.installed);
    a.unchanged.extend(b.unchanged);
    a.removed.extend(b.removed);
    a.deferred.extend(b.deferred);
    a.failed.extend(b.failed);
    a
}

/// 目录里 `default_on` 的包 id 列表（策略文件内容）。
fn default_on_keys(kind: PackageKind, catalog: &Catalog) -> Vec<String> {
    catalog
        .skills
        .iter()
        .filter(|item| item.is_default_on())
        .filter_map(|item| install_key(kind, item).ok())
        .collect()
}

/// 写目录元数据缓存（目录 + `default_on` 策略），**不下载任何包**。
///
/// `sync` 与 [`refresh_catalog`] 共用：两边写出的缓存形状必须一致。
fn write_metadata_cache(kind: PackageKind, catalog: &Catalog) -> Result<()> {
    match kind {
        PackageKind::Skill => {
            let (org_catalog, user_catalog) = split_skill_catalog(catalog);
            let org_root = external::org_skills_cache_dir()?;
            let user_root = user_skills_dist_cache_dir()?;

            write_catalog_cache(&org_root, &org_catalog)?;
            write_catalog_cache(&user_root, &user_catalog)?;
            // Merged default_on (both libraries) lives on the org cache so
            // `is_default_on` keeps a single host-readable policy file.
            write_policy(&org_root, default_on_keys(kind, catalog))?;
            write_policy(&user_root, default_on_keys(kind, &user_catalog))?;
        }
        PackageKind::Plugin => {
            let root = kind.cache_root()?;
            write_catalog_cache(&root, catalog)?;
        }
    }
    Ok(())
}

async fn sync_root(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    root: &Path,
    catalog: &Catalog,
    enabled: &HashSet<String>,
) -> Result<SyncReport> {
    let plan = plan(root, kind, catalog, enabled)?;
    let mut packages: HashMap<String, Vec<u8>> = HashMap::new();
    for skill in &plan.download {
        match download_package(auth, &skill.url).await {
            Ok(bytes) => {
                packages.insert(skill.slug.clone(), bytes);
            }
            Err(err) => log::warn!(
                "org {} {} 下载失败: {err:#}",
                kind.segment(),
                skill.slug
            ),
        }
    }
    let report = apply(root, kind, &plan, &packages)?;
    Ok(report)
}

fn absolute_url(base: &str, url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("{}{}", base.trim_end_matches('/'), url)
    }
}

/// `GET {api_base}/auth/partner/{skills|plugins}`
pub async fn fetch_catalog(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
) -> Result<Catalog> {
    let url = format!(
        "{}/auth/partner/{}",
        auth.request_base().trim_end_matches('/'),
        kind.segment()
    );
    // A 401 here means the platform rejected a token this process still thought
    // was valid; renew once and retry instead of reporting "session expired".
    let resp = auth
        .with_token_retry(|token| {
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .get(&url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("拉取下发目录失败")
            }
        })
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("拉取下发目录失败：HTTP {}", resp.status()));
    }
    resp.json::<Catalog>().await.context("解析下发目录失败")
}

async fn download_package(
    auth: &crate::platform_auth::PlatformAuthManager,
    url: &str,
) -> Result<Vec<u8>> {
    let url = absolute_url(&auth.request_base(), url);
    let resp = auth
        .with_token_retry(|token| {
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .get(&url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("下载技能包失败")
            }
        })
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("下载技能包失败：HTTP {}", resp.status()));
    }
    Ok(resp.bytes().await?.to_vec())
}

/// 同步一次：拉目录 → 规划 → 下载已启用的包 → 落共享缓存。
///
/// **只写控制面缓存**（目录 + 包），不碰任何用户树：物化交给「启用动作」与
/// 「建环境」（`SessionEnv::open_local*`）两处。
pub async fn sync(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    enabled: &HashSet<String>,
) -> Result<SyncReport> {
    let catalog = fetch_catalog(auth, kind).await?;

    let report = if kind == PackageKind::Skill {
        let (org_catalog, user_catalog) = split_skill_catalog(&catalog);
        let org_root = external::org_skills_cache_dir()?;
        let user_root = user_skills_dist_cache_dir()?;

        let org_report = sync_root(auth, kind, &org_root, &org_catalog, enabled).await?;
        let user_report = sync_root(auth, kind, &user_root, &user_catalog, enabled).await?;

        merge_sync_reports(org_report, user_report)
    } else {
        let root = kind.cache_root()?;
        sync_root(auth, kind, &root, &catalog, enabled).await?
    };
    write_metadata_cache(kind, &catalog)?;

    log::info!(
        "org {} sync: cache updated (+{} -{} deferred {})",
        kind.segment(),
        report.installed.len(),
        report.removed.len(),
        report.deferred.len()
    );

    Ok(report)
}

/// 只刷新目录元数据：拉目录 → 写目录缓存与 `default_on` 策略，**不下载包**。
///
/// 后台不再按周期轮询；应用启动与打开面板时用它把「可启用」列表刷到最新。
pub async fn refresh_catalog(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
) -> Result<()> {
    let catalog = fetch_catalog(auth, kind).await?;
    write_metadata_cache(kind, &catalog)?;
    log::info!(
        "org {} catalog refreshed: {} entries",
        kind.segment(),
        catalog.skills.len()
    );
    Ok(())
}

/// 按需安装一个企业包（插件 `optional` 用）。
///
/// 与后台同步的区别：**不看 activation**，明确下载这一个；目录从控制面现拉。
pub async fn install_package(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    slug: &str,
) -> Result<SyncReport> {
    let catalog = fetch_catalog(auth, kind).await?;

    let item = catalog
        .skills
        .iter()
        .find(|item| item.slug == slug)
        .cloned()
        .ok_or_else(|| anyhow!("企业未提供该包：{slug}"))?;

    // Keep the slice of catalog that belongs on this root for UI listing.
    let root = if kind == PackageKind::Skill && item.is_user_library() {
        user_skills_dist_cache_dir()?
    } else {
        kind.cache_root()?
    };
    if kind == PackageKind::Skill {
        let (org_catalog, user_catalog) = split_skill_catalog(&catalog);
        if item.is_user_library() {
            write_catalog_cache(&root, &user_catalog)?;
        } else {
            write_catalog_cache(&root, &org_catalog)?;
        }
    } else {
        write_catalog_cache(&root, &catalog)?;
    }

    install_item(auth, kind, item, auth.platform_user_id().as_deref()).await
}

/// 未下载企业插件的详情预览：拉 zip 到内存，解析 manifest 与技能摘要，不落盘安装。
pub async fn preview_package(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    slug: &str,
) -> Result<OrgPluginPreview> {
    if kind != PackageKind::Plugin {
        return Err(anyhow!("仅插件支持详情预览"));
    }
    let slug = slug.trim();
    if slug.is_empty() {
        return Err(anyhow!("缺少插件 slug"));
    }
    let cached = read_catalog_cache(kind)
        .into_iter()
        .find(|item| item.slug == slug);
    let item = match cached {
        Some(item) => item,
        None => fetch_catalog(auth, kind)
            .await?
            .skills
            .into_iter()
            .find(|item| item.slug == slug)
            .ok_or_else(|| anyhow!("企业未提供该包：{slug}"))?,
    };
    let bytes = download_package(auth, &item.url).await?;
    let mut preview = parse_plugin_preview(&bytes)?;
    if preview.description.trim().is_empty() {
        preview.description = item.description.clone();
    }
    Ok(preview)
}

fn parse_plugin_preview(bytes: &[u8]) -> Result<OrgPluginPreview> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).context("无法读取插件 zip 文件")?;
    let names: Vec<String> = archive
        .file_names()
        .filter_map(Result::ok)
        .map(|name| name.to_string())
        .collect();
    let manifest_path = names
        .iter()
        .filter(|name| name.rsplit('/').next() == Some("pointer-plugin.toml"))
        .min_by_key(|name| (name.matches('/').count(), name.len()))
        .cloned()
        .ok_or_else(|| anyhow!("插件包缺少 pointer-plugin.toml"))?;
    let mut manifest_text = String::new();
    archive
        .by_name(&manifest_path)
        .context("读取 pointer-plugin.toml 失败")?
        .read_to_string(&mut manifest_text)
        .context("读取 pointer-plugin.toml 失败")?;
    let manifest = crate::plugins::manifest::parse(&manifest_text)?;
    let is_expert = crate::plugins::registry::is_expert_manifest(&manifest);
    let to_preview_tag = |tag: crate::plugins::registry::PluginTagView| OrgPluginPreviewTag {
        zh: tag.zh,
        en: tag.en,
    };
    let tags = crate::plugins::registry::plugin_tags(&manifest)
        .into_iter()
        .map(to_preview_tag)
        .collect();
    let quick_prompts = crate::plugins::registry::plugin_prompt_list(&manifest, "quickPrompts", 6)
        .into_iter()
        .map(to_preview_tag)
        .collect();
    let default_init_prompt =
        crate::plugins::registry::plugin_prompt_list(&manifest, "defaultInitPrompt", 1)
            .into_iter()
            .next()
            .map(to_preview_tag);

    let mut skills = Vec::new();
    if is_expert {
        if let Some(dir_ref) = &manifest.skills {
            let rel = dir_ref.path.trim().trim_matches('/');
            if !rel.is_empty() {
                let root_prefix = manifest_path
                    .rsplit_once('/')
                    .map(|(dir, _)| format!("{dir}/"))
                    .unwrap_or_default();
                let prefix = format!("{root_prefix}{rel}/");
                for name in &names {
                    let Some(rest) = name.strip_prefix(&prefix) else {
                        continue;
                    };
                    let mut parts = rest.split('/');
                    let (Some(_skill_dir), Some(file), None) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    if !file.eq_ignore_ascii_case("SKILL.md") {
                        continue;
                    }
                    let Ok(mut entry) = archive.by_name(name) else {
                        continue;
                    };
                    let mut text = String::new();
                    if entry.read_to_string(&mut text).is_err() {
                        continue;
                    }
                    if let Ok((id, name, description)) =
                        external::skill_summary_from_md(&text)
                    {
                        skills.push(OrgPluginPreviewSkill {
                            id,
                            name,
                            description,
                        });
                    }
                }
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    skills.dedup_by(|a, b| a.id == b.id);

    Ok(OrgPluginPreview {
        description: manifest.plugin.description.clone(),
        tags,
        quick_prompts,
        default_init_prompt,
        skills,
        is_expert,
        category_id: crate::plugins::registry::plugin_category_id(&manifest),
    })
}

/// 启用一个企业包：从**目录缓存**取元数据 → 缓存里已有该包就直接物化，否则
/// 下载 → 落到共享缓存 → 物化到该用户树。
///
/// 与 [`install_package`] 共用同一段下载/落盘/物化逻辑，区别只在元数据来源：
/// 启用动作不回源拉目录（元数据常驻是前提），目录缓存里没有这条就报错。
pub async fn enable_package(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    key: &str,
    session_user_id: &str,
) -> Result<SyncReport> {
    let key = key.trim();
    let item = read_catalog_cache(kind)
        .into_iter()
        .find(|item| catalog_item_matches(kind, item, key))
        .ok_or_else(|| anyhow!("企业目录缓存里没有该包：{key}"))?;
    let uid = session_user_id.trim();
    let uid = if uid.is_empty() {
        None
    } else {
        Some(uid)
    };
    install_item(auth, kind, item, uid).await
}

/// 目录条目是否就是 `key`（技能同时认 slug 与 name，见 [`is_enabled`]）。
fn catalog_item_matches(kind: PackageKind, item: &RemoteSkill, key: &str) -> bool {
    if item.slug.trim() == key {
        return true;
    }
    match kind {
        PackageKind::Skill => item.name.trim() == key,
        PackageKind::Plugin => false,
    }
}

/// 下载并落盘**一个**包，然后物化到 `session_user_id` 的用户树。
///
/// 缓存里已经有这个包（包目录在 + 台账里有记录）时跳过下载与落盘：停用只改
/// 启用集合、不删本地包，再次启用直接复用缓存（结果记在 `unchanged`）。
async fn install_item(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
    item: RemoteSkill,
    session_user_id: Option<&str>,
) -> Result<SyncReport> {
    let root = if kind == PackageKind::Skill && item.is_user_library() {
        user_skills_dist_cache_dir()?
    } else {
        kind.cache_root()?
    };

    let io = cache_io();
    let cached_key = install_key(kind, &item).ok().filter(|key| {
        io.metadata(&root.join(key))
            .map(|m| m.is_dir)
            .unwrap_or(false)
            && read_manifest(io.as_ref(), &root).contains_key(key)
    });
    let report = match cached_key {
        Some(key) => {
            let mut report = SyncReport::default();
            report.unchanged.push(key);
            report
        }
        None => {
            let mut packages = HashMap::new();
            packages.insert(item.slug.clone(), download_package(auth, &item.url).await?);

            // 只装这一个，不再过策略（员工是主动点的）。
            let plan = SyncPlan {
                download: vec![item.clone()],
                ..Default::default()
            };
            apply(&root, kind, &plan, &packages)?
        }
    };
    if let Some(uid) = session_user_id.map(str::trim).filter(|uid| !uid.is_empty()) {
        // 物化写的是该用户树：容器可能还没建（启用 / 按需安装都发生在设置侧），
        // 只能看宿主上的用户两棵树，所以是 `EnvUse::Bootstrap`。
        let env = user_tree_env(uid)?;
        if kind == PackageKind::Skill && item.is_user_library() {
            if let Err(err) = materialize_user_dist_for_user(env.as_ref(), uid) {
                log::warn!(
                    "user-dist materialize after install failed user={}: {err:#}",
                    crate::user_key::user_key(uid)
                );
            }
        } else if let Err(err) = materialize_org_for_user(env.as_ref(), uid, kind) {
            log::warn!(
                "org {} materialize after install failed user={}: {err:#}",
                kind.segment(),
                crate::user_key::user_key(uid)
            );
        }
    }
    Ok(report)
}

/// 禁用一个企业包：删共享缓存里的包目录 + 该用户树里的副本，并清掉台账。
///
/// 技能的用户树 `skills/org` 是共享缓存的软链，两处删的是同一个目录；
/// 插件的用户树是拷贝，需要两边各删一次。`library=user` 的副本只在目录里
/// 确认是平台包时才删（避免误删员工自己导入的同名技能）。
///
/// 缓存侧走 [`cache_io`]（系统资源），用户树侧走 [`user_tree_env`]（该用户树视图）。
pub fn disable_package(kind: PackageKind, key: &str, session_user_id: &str) -> Result<bool> {
    let key = key.trim();
    if key.is_empty() || key.contains(['/', '\\']) || key.contains("..") {
        // 键来自用户设置，不能带路径分隔符——否则 `root.join(key)` 会跳出下发缓存目录。
        return Ok(false);
    }
    let item = read_catalog_cache(kind)
        .into_iter()
        .find(|item| catalog_item_matches(kind, item, key));
    let mut removed = false;

    let cache = cache_io();
    let mut cache_roots = vec![kind.cache_root()?];
    if kind == PackageKind::Skill {
        cache_roots.push(user_skills_dist_cache_dir()?);
    }
    for root in &cache_roots {
        removed |= remove_package_dir(cache.as_ref(), &root.join(key))?;
    }

    let uid = session_user_id.trim();
    if !uid.is_empty() {
        let env = user_tree_env(uid)?;
        if let Ok(user_root) = user_org_bucket(env.as_ref(), kind) {
            removed |= remove_package_dir(env.as_ref(), &user_root.join(key))?;
        }
        let user_library = item.as_ref().is_some_and(|item| item.is_user_library());
        if kind == PackageKind::Skill && user_library {
            if let Ok(user_root) = user_skills_bucket(env.as_ref()) {
                removed |= remove_package_dir(env.as_ref(), &user_root.join(key))?;
            }
        }
    }

    if removed {
        forget_package(kind, key)?;
        log::info!(
            "org {} disable: removed package key={key} user={}",
            kind.segment(),
            crate::user_key::user_key(uid)
        );
    }
    Ok(removed)
}

fn remove_package_dir(io: &dyn Environment, dir: &Path) -> Result<bool> {
    if !io.metadata(dir).map(|m| m.is_dir).unwrap_or(false) {
        return Ok(false);
    }
    io.remove_dir_all(dir)
        .with_context(|| format!("删除 {}", dir.display()))?;
    Ok(true)
}

/// 从台账里删掉一条（卸载 / 测试清理用）。目录本身由调用方删除。
pub fn forget_package(kind: PackageKind, key: &str) -> Result<()> {
    let mut roots = vec![kind.cache_root()?];
    if kind == PackageKind::Skill {
        roots.push(user_skills_dist_cache_dir()?);
    }
    let io = cache_io();
    for root in roots {
        let mut manifest = read_manifest(io.as_ref(), &root);
        if manifest.remove(key).is_some() {
            write_manifest(io.as_ref(), &root, &manifest)?;
        }
    }
    Ok(())
}

/// 后台同步用的「已启用集合」。
///
/// 技能 = 该平台用户所有 agent 的启用技能并集（`agentSkillState`）；
/// 插件 = 插件注册表里状态为 Enabled 的插件 id。两者都不看服务端 `activation`
/// （那只是 UI 推荐标记）。
fn enabled_install_keys(state: &crate::chat_service::AppState, kind: PackageKind) -> HashSet<String> {
    match kind {
        PackageKind::Skill => match state.platform_auth.platform_user_id() {
            Some(uid) => enabled_skill_ids_for_user(&uid),
            None => HashSet::new(),
        },
        PackageKind::Plugin => state.enabled_plugin_ids_for_sync().into_iter().collect(),
    }
}

/// 启动后台同步：延迟 15s 对技能 / 插件各同步一次即结束（不按周期轮询）。
///
/// 只更新共享缓存与目录（`write_metadata_cache`），**不写任何用户树**：
/// 物化由「启用动作」与「建环境」（`SessionEnv::open_local*`）负责。
/// 打开面板等按需刷新走 [`refresh_catalog`]（只拉元数据）。
pub fn start_background_sync(state: std::sync::Arc<crate::chat_service::AppState>) {
    if !crate::platform_endpoints::control_plane_bound() {
        log::debug!("org skills: control plane not bound, skip background sync");
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let mut skills_changed = false;
        let mut plugins_changed = false;
        let mut login_required = false;
        for kind in [PackageKind::Skill, PackageKind::Plugin] {
            let enabled = enabled_install_keys(&state, kind);
            match sync(state.platform_auth.as_ref(), kind, &enabled).await {
                Ok(report) => {
                    if !report.installed.is_empty() || !report.removed.is_empty() {
                        match kind {
                            PackageKind::Skill => skills_changed = true,
                            PackageKind::Plugin => plugins_changed = true,
                        }
                        log::info!(
                            "org {} synced: +{} -{} (unchanged {})",
                            kind.segment(),
                            report.installed.len(),
                            report.removed.len(),
                            report.unchanged.len()
                        );
                    }
                    for (key, reason) in &report.failed {
                        log::warn!("org {} {key} 未处理: {reason}", kind.segment());
                    }
                }
                // 未登录 / 未接平台：预期状态，不是故障。不按失败重试、不打 WARN，
                // 只按状态打一条 INFO（进程内一次）。
                Err(err) if crate::platform_auth::PlatformLoginRequired::matches(&err) => {
                    login_required = true;
                }
                Err(err) => {
                    log::warn!("org {} sync failed: {err:#}", kind.segment());
                }
            }
        }
        if login_required {
            crate::log_once::log_when_changed(
                crate::log_once::CHANNEL_ORG_SYNC,
                "org sync: 需要登录平台，启动同步跳过".to_string(),
            );
        }
        if skills_changed || plugins_changed {
            match state.settings_user_env() {
                Ok((env, _guard)) => {
                    if skills_changed {
                        if let Err(err) = state.skills().reload_meta(Some(env.as_ref())) {
                            log::warn!("org skills: reload registry failed: {err:#}");
                        }
                    }
                    if plugins_changed {
                        // 插件落了盘还要重扫 + 装配；只扫不激活。
                        match state.plugins.scan_bound() {
                            Ok(_) => state.apply_plugins(Some(&env)),
                            Err(err) => log::warn!("org plugins: rescan failed: {err:#}"),
                        }
                    }
                }
                Err(err) => log::warn!("org sync: bind user env before reload failed: {err:#}"),
            }
        }
    });
}

// 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg(test)]
fn temp_root(tag: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "pointer-org-skills-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&path).expect("temp root");
    path
}

// 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg(test)]
fn build_zip(manifest_name: &str, body: &str) -> Vec<u8> {
    use std::io::Write;
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("SKILL.md", options).expect("start");
        write!(
            writer,
            "---\nname: {manifest_name}\ndescription: 测试技能\n---\n\n{body}\n"
        )
        .expect("write");
        writer.finish().expect("finish");
    }
    buffer
}

// 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg(test)]
fn build_plugin_zip(plugin_id: &str) -> Vec<u8> {
    use std::io::Write;
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("pointer-plugin.toml", options).expect("start");
        write!(
            writer,
            "[plugin]\nid = \"{plugin_id}\"\nname = \"示例插件\"\nversion = \"1.0.0\"\napi_version = \"v1\"\n"
        )
        .expect("write");
        writer.start_file("README.md", options).expect("start readme");
        writer.write_all(b"# demo\n").expect("write readme");
        writer.finish().expect("finish");
    }
    buffer
}

// 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg(test)]
fn remote(slug: &str, hash: &str) -> RemoteSkill {
    RemoteSkill {
        slug: slug.to_string(),
        name: slug.to_string(),
        description: String::new(),
        plugin_id: None,
        version: "1.0.0".to_string(),
        hash: hash.to_string(),
        size_bytes: 0,
        activation: "optional".to_string(),
        library: "org".to_string(),
        url: format!("/auth/partner/skills/{slug}/1.0.0/download"),
        avatar_url: String::new(),
        categories: Vec::new(),
        preview: None,
    }
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    fn catalog_with(skills: Vec<RemoteSkill>) -> Catalog {
        Catalog {
            skills,
            catalog_hash: "c".into(),
            recommended: Vec::new(),
        }
    }

    fn demo_plugin_zip() -> Vec<u8> {
        use std::io::Write;

        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("workbuddy.demo/pointer-plugin.toml", opts)
                .unwrap();
            zw.write_all(
                r#"[plugin]
id = "workbuddy.demo"
name = "演示专家"
version = "1.0.0"
api_version = "v1"
description = "演示专家简介"

[skills]
path = "skills/"

[metadata]
source = "workbuddy-expert"
tags = '[{"zh":"演示","en":"Demo"}]'
quickPrompts = '[{"zh":"帮我看看","en":"Help me"}]'
defaultInitPrompt = '{"zh":"开始演示","en":"Start demo"}'
expertType = "agent"
"#
                .as_bytes(),
            )
            .unwrap();
            zw.start_file("workbuddy.demo/skills/demo-kb/SKILL.md", opts)
                .unwrap();
            zw.write_all(
                "---\nname: demo-kb\ndescription: 演示技能\n---\n# body\n".as_bytes(),
            )
            .unwrap();
            zw.finish().unwrap();
        }
        buf
    }

    /// 「全部启用」集合（install key 口径），绝大多数用例只关心这条路径。
    fn enabled_all(catalog: &Catalog, kind: PackageKind) -> HashSet<String> {
        catalog
            .skills
            .iter()
            .filter_map(|item| install_key(kind, item).ok())
            .collect()
    }

    fn install(root: &Path, slug: &str, zip: Vec<u8>, hash: &str) {
        let catalog = catalog_with(vec![remote(slug, hash)]);
        let enabled = enabled_all(&catalog, PackageKind::Skill);
        let plan1 = plan(root, PackageKind::Skill, &catalog, &enabled).expect("plan");
        let mut packages = HashMap::new();
        packages.insert(slug.to_string(), zip);
        apply(root, PackageKind::Skill, &plan1, &packages).expect("apply");
    }

    #[test]
    fn fresh_install_then_idempotent() {
        let root = temp_root("fresh");
        let zip = build_zip("travel", "# 差旅");
        let catalog = catalog_with(vec![remote("travel", "zip-hash-v1")]);

        let enabled = enabled_all(&catalog, PackageKind::Skill);

        let plan1 = plan(&root, PackageKind::Skill, &catalog, &enabled).expect("plan1");
        assert_eq!(plan1.download.len(), 1);

        let mut packages = HashMap::new();
        packages.insert("travel".to_string(), zip);
        let report = apply(&root, PackageKind::Skill, &plan1, &packages).expect("apply");
        assert_eq!(report.installed, vec!["travel"]);
        assert!(root.join("travel/SKILL.md").is_file());

        let manifest = read_manifest(cache_io().as_ref(), &root);
        let entry = manifest.get("travel").expect("manifest entry");
        assert_eq!(entry.remote_hash, "zip-hash-v1");
        assert_eq!(
            entry.local_hash,
            provenance::skill_dir_hash(crate::env::process_io().as_ref(), &root.join("travel")).expect("dir hash")
        );

        // 第二次：两个哈希都没变 → 不下载
        let enabled = enabled_all(&catalog, PackageKind::Skill);
        let plan2 = plan(&root, PackageKind::Skill, &catalog, &enabled).expect("plan2");
        assert!(plan2.download.is_empty());
        assert_eq!(plan2.unchanged, vec!["travel"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn local_modification_blocks_overwrite() {
        let root = temp_root("modified");
        install(&root, "travel", build_zip("travel", "# 差旅"), "zip-hash-v1");

        // 员工改了 SKILL.md
        fs::write(
            root.join("travel/SKILL.md"),
            "---\nname: travel\ndescription: 改过\n---\n\n本地改动\n",
        )
        .expect("modify");

        let catalog2 = catalog_with(vec![remote("travel", "zip-hash-v2")]);
        let enabled = enabled_all(&catalog2, PackageKind::Skill);
        let plan2 = plan(&root, PackageKind::Skill, &catalog2, &enabled).expect("plan2");
        assert!(plan2.download.is_empty(), "本地改过就不该覆盖");
        assert_eq!(plan2.blocked.len(), 1);
        assert!(plan2.blocked[0].1.contains("本地已修改"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_upgrade_reinstalls_when_local_untouched() {
        let root = temp_root("upgrade");
        install(&root, "travel", build_zip("travel", "# v1"), "zip-hash-v1");

        let catalog2 = catalog_with(vec![remote("travel", "zip-hash-v2")]);
        let enabled = enabled_all(&catalog2, PackageKind::Skill);
        let plan2 = plan(&root, PackageKind::Skill, &catalog2, &enabled).expect("plan2");
        assert_eq!(plan2.download.len(), 1, "远端换了哈希应重新下载");

        let mut packages = HashMap::new();
        packages.insert("travel".to_string(), build_zip("travel", "# v2"));
        apply(&root, PackageKind::Skill, &plan2, &packages).expect("apply");
        let entry = read_manifest(cache_io().as_ref(), &root)
            .remove("travel")
            .expect("entry");
        assert_eq!(entry.remote_hash, "zip-hash-v2");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn removed_remote_skill_is_deleted() {
        let root = temp_root("removed");
        install(&root, "travel", build_zip("travel", "# 差旅"), "zip-hash-v1");

        let empty = Catalog::default();
        let enabled = enabled_all(&empty, PackageKind::Skill);
        let plan2 = plan(&root, PackageKind::Skill, &empty, &enabled).expect("plan2");
        assert_eq!(plan2.remove, vec!["travel"]);
        let report = apply(&root, PackageKind::Skill, &plan2, &HashMap::new()).expect("apply");
        assert_eq!(report.removed, vec!["travel"]);
        assert!(!root.join("travel").exists());
        assert!(!read_manifest(cache_io().as_ref(), &root).contains_key("travel"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn foreign_directory_is_not_touched() {
        let root = temp_root("foreign");
        fs::create_dir_all(root.join("handmade")).expect("dir");
        fs::write(
            root.join("handmade/SKILL.md"),
            "---\nname: handmade\ndescription: 手放进去的\n---\n",
        )
        .expect("write");

        let catalog = catalog_with(vec![remote("handmade", "zip-hash")]);
        let enabled = enabled_all(&catalog, PackageKind::Skill);
        let plan1 = plan(&root, PackageKind::Skill, &catalog, &enabled).expect("plan");
        assert!(plan1.download.is_empty());
        assert_eq!(plan1.blocked.len(), 1);

        let empty = Catalog::default();
        let enabled = enabled_all(&empty, PackageKind::Skill);
        let plan2 = plan(&root, PackageKind::Skill, &empty, &enabled).expect("plan2");
        assert!(plan2.remove.is_empty(), "没下发记录的不删");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_skill_zip_is_rejected() {
        use std::io::Write;
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("a/SKILL.md", options).expect("a");
            write!(writer, "---\nname: a\ndescription: x\n---\n").expect("write");
            writer.start_file("b/SKILL.md", options).expect("b");
            write!(writer, "---\nname: b\ndescription: y\n---\n").expect("write");
            writer.finish().expect("finish");
        }
        let root = temp_root("multi");
        assert!(external::import_skill_zip_into(&root, &buffer).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_package_is_reported_not_panicked() {
        let root = temp_root("missing");
        let catalog = catalog_with(vec![remote("travel", "zip-hash-v1")]);
        let enabled = enabled_all(&catalog, PackageKind::Skill);
        let plan1 = plan(&root, PackageKind::Skill, &catalog, &enabled).expect("plan1");
        let report = apply(&root, PackageKind::Skill, &plan1, &HashMap::new()).expect("apply");
        assert!(report.installed.is_empty());
        assert_eq!(report.failed.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_install_uses_plugin_id_as_directory() {
        let root = temp_root("plugin");
        let zip = build_plugin_zip("com.example.demo");
        let mut item = remote("demo-plugin", "zip-hash-v1");
        item.plugin_id = Some("com.example.demo".to_string());
        // 插件只有 default_on 才会自动下发。
        item.activation = "default_on".to_string();
        let catalog = catalog_with(vec![item]);

        let enabled = enabled_all(&catalog, PackageKind::Plugin);

        let plan1 = plan(&root, PackageKind::Plugin, &catalog, &enabled).expect("plan");
        assert_eq!(plan1.download.len(), 1);

        let mut packages = HashMap::new();
        packages.insert("demo-plugin".to_string(), zip);
        let report = apply(&root, PackageKind::Plugin, &plan1, &packages).expect("apply");
        assert_eq!(report.installed, vec!["com.example.demo"]);
        assert!(root.join("com.example.demo/pointer-plugin.toml").is_file());
        assert!(read_manifest(cache_io().as_ref(), &root)
            .contains_key("com.example.demo"));

        // 第二次：哈希不变 → 不重装
        let enabled = enabled_all(&catalog, PackageKind::Plugin);
        let plan2 = plan(&root, PackageKind::Plugin, &catalog, &enabled).expect("plan2");
        assert!(plan2.download.is_empty());
        assert_eq!(plan2.unchanged, vec!["com.example.demo"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_without_plugin_id_is_blocked() {
        let root = temp_root("plugin-noid");
        let catalog = catalog_with(vec![remote("demo-plugin", "zip-hash-v1")]);
        let enabled = enabled_all(&catalog, PackageKind::Plugin);
        let plan1 = plan(&root, PackageKind::Plugin, &catalog, &enabled).expect("plan");
        assert!(plan1.download.is_empty());
        assert_eq!(plan1.blocked.len(), 1);
        assert!(plan1.blocked[0].1.contains("pluginId"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn optional_plugin_is_deferred_not_downloaded() {
        let root = temp_root("defer");
        let mut optional = remote("optional-plugin", "hash-a");
        optional.plugin_id = Some("com.example.optional".to_string());
        optional.activation = "optional".to_string();

        let mut forced = remote("default-plugin", "hash-b");
        forced.plugin_id = Some("com.example.default".to_string());
        forced.activation = "default_on".to_string();

        let catalog = catalog_with(vec![optional, forced]);
        // 只有启用的那个插件在集合里；`activation` 不再是下载判据。
        let enabled = HashSet::from(["com.example.default".to_string()]);
        let plan1 = plan(&root, PackageKind::Plugin, &catalog, &enabled).expect("plan");

        assert_eq!(plan1.download.len(), 1);
        assert_eq!(plan1.download[0].slug, "default-plugin");
        assert_eq!(plan1.deferred.len(), 1);
        assert_eq!(plan1.deferred[0].slug, "optional-plugin");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_outside_enabled_set_is_deferred_not_downloaded() {
        let root = temp_root("skill-all");
        let mut travel = remote("travel", "hash-a");
        // 企业标了 default_on 也不自动下载：`activation` 只是 UI 推荐标记。
        travel.activation = "default_on".to_string();
        let catalog = catalog_with(vec![travel]);

        let plan1 = plan(&root, PackageKind::Skill, &catalog, &HashSet::new()).expect("plan");
        assert!(plan1.download.is_empty(), "未启用不该下载");
        assert_eq!(plan1.deferred.len(), 1);
        assert_eq!(plan1.deferred[0].slug, "travel");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_downloads_only_enabled_packages() {
        let root = temp_root("enabled-only");
        let catalog = catalog_with(vec![
            remote("travel", "h1"),
            remote("expense", "h2"),
            remote("notes", "h3"),
        ]);
        let enabled = HashSet::from(["travel".to_string(), "notes".to_string()]);
        let plan1 = plan(&root, PackageKind::Skill, &catalog, &enabled).expect("plan");

        let mut slugs: Vec<&str> = plan1.download.iter().map(|item| item.slug.as_str()).collect();
        slugs.sort();
        assert_eq!(slugs, vec!["notes", "travel"], "只下载已启用的两个");
        assert_eq!(plan1.deferred.len(), 1);
        assert_eq!(plan1.deferred[0].slug, "expense");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cached_skill_instructions_rejects_path_like_keys() {
        // 空键 / 带路径分隔符 / `..` 一律不读盘。
        assert!(read_cached_skill_instructions("").is_none());
        assert!(read_cached_skill_instructions("   ").is_none());
        assert!(read_cached_skill_instructions("../travel").is_none());
        assert!(read_cached_skill_instructions("a/b").is_none());
        assert!(read_cached_skill_instructions("a\\b").is_none());
    }

    #[test]
    fn downloaded_but_disabled_package_is_left_alone() {
        let root = temp_root("disabled-present");
        install(&root, "travel", build_zip("travel", "# v1"), "h1");

        // 远端发了新版本，但员工没启用这个技能：不刷新、也不删历史包。
        let catalog = catalog_with(vec![remote("travel", "h2")]);
        let plan2 = plan(&root, PackageKind::Skill, &catalog, &HashSet::new()).expect("plan2");
        assert!(plan2.download.is_empty(), "未启用不该刷新版本");
        assert!(plan2.remove.is_empty(), "未启用也不删已下载的包");
        assert!(root.join("travel/SKILL.md").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn enabled_set_counts_only_explicit_on() {
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "travel".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        user.agent_skill_state.insert(
            "coder".to_string(),
            std::collections::BTreeMap::from([
                ("expense".to_string(), crate::models::SkillToggle::On),
                ("travel".to_string(), crate::models::SkillToggle::On),
                // `off` 是「减掉」，不算启用。
                ("xlsx".to_string(), crate::models::SkillToggle::Off),
            ]),
        );

        let ids = union_enabled_skill_ids(&user);
        assert_eq!(
            ids,
            HashSet::from(["travel".to_string(), "expense".to_string()])
        );
    }

    #[test]
    fn plan_apply_only_writes_the_cache_root() {
        // 同步写路径（plan + apply + 目录缓存）只碰缓存根：用户树必须原样。
        let cache = temp_root("cache-only");
        let user_tree = temp_root("user-tree-untouched");
        fs::write(user_tree.join("marker.txt"), b"keep").expect("marker");
        let before = fs::metadata(&user_tree)
            .expect("metadata")
            .modified()
            .expect("mtime");

        let catalog = catalog_with(vec![remote("travel", "h1")]);
        let enabled = HashSet::from(["travel".to_string()]);
        let plan1 = plan(&cache, PackageKind::Skill, &catalog, &enabled).expect("plan");
        let mut packages = HashMap::new();
        packages.insert("travel".to_string(), build_zip("travel", "# v1"));
        apply(&cache, PackageKind::Skill, &plan1, &packages).expect("apply");
        write_catalog_cache(&cache, &catalog).expect("catalog");

        assert!(cache.join("travel/SKILL.md").is_file());
        assert!(user_tree.join("marker.txt").is_file(), "用户树不该被同步改写");
        assert_eq!(
            fs::metadata(&user_tree)
                .expect("metadata")
                .modified()
                .expect("mtime"),
            before,
            "用户树 mtime 不该变（同步不物化）"
        );

        let _ = fs::remove_dir_all(&cache);
        let _ = fs::remove_dir_all(&user_tree);
    }

    #[test]
    fn disable_package_removes_cache_package() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let cache = PackageKind::Skill.cache_root().unwrap();
        let skill = cache.join("travel");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: travel\ndescription: org travel\n---\nbody\n",
        )
        .unwrap();
        write_catalog_cache(&cache, &catalog_with(vec![remote("travel", "h1")])).unwrap();
        write_manifest(
            cache_io().as_ref(),
            &cache,
            &HashMap::from([(
                "travel".to_string(),
                ManifestEntry {
                    remote_hash: "h1".into(),
                    local_hash: "local-1".into(),
                },
            )]),
        )
        .unwrap();

        let removed = disable_package(PackageKind::Skill, "travel", "u-disable").unwrap();
        assert!(removed, "禁用一个已下载的包应真的删掉目录");
        assert!(!skill.exists(), "缓存里的包目录应被删除");
        assert!(
            !read_manifest(cache_io().as_ref(), &cache).contains_key("travel"),
            "台账也要清掉"
        );

        // 再禁用一次是幂等的（目录已经不在）。
        assert!(!disable_package(PackageKind::Skill, "travel", "u-disable").unwrap());
    }

    /// 停用不删包 → 再次启用命中缓存：跳过下载（下载端点没挂 mock，发请求就会失败），
    /// 只做用户树物化，结果记在 `unchanged`。
    #[tokio::test]
    async fn enable_package_reuses_cached_package_without_download() {
        use crate::platform_auth::{PlatformAuthManager, PlatformSession, PlatformUserSummary};

        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let server = wiremock::MockServer::start().await;
        let auth = PlatformAuthManager::new();
        auth.set_request_base_for_test(server.uri());
        auth.set_session(PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "u-enable-cache".into(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });

        let uid = "u-enable-cache";
        let cache = PackageKind::Skill.cache_root().unwrap();
        let skill = cache.join("travel");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: travel\ndescription: org travel\n---\nbody\n",
        )
        .unwrap();
        let hash = provenance::skill_dir_hash(crate::env::process_io().as_ref(), &skill).unwrap();
        write_manifest(
            cache_io().as_ref(),
            &cache,
            &HashMap::from([(
                "travel".to_string(),
                ManifestEntry {
                    remote_hash: "h1".into(),
                    local_hash: hash,
                },
            )]),
        )
        .unwrap();
        write_catalog_cache(&cache, &catalog_with(vec![remote("travel", "h1")])).unwrap();

        let report = enable_package(&auth, PackageKind::Skill, "travel", uid)
            .await
            .expect("命中缓存应直接成功");
        assert!(report.installed.is_empty(), "缓存命中不该重新安装");
        assert_eq!(
            report.unchanged,
            vec!["travel".to_string()],
            "应走缓存复用分支"
        );
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "命中缓存不该发下载请求"
        );

        // 用户树已物化（用户树里的 org 桶指向共享缓存）。
        let env = user_tree_env(uid).expect("user tree env");
        let user_root = user_org_bucket(env.as_ref(), PackageKind::Skill).unwrap();
        assert!(
            user_root.join("travel").join("SKILL.md").is_file(),
            "命中缓存也要物化到用户树"
        );
    }

    /// 只有包目录、台账里没有记录 → 不算缓存命中，仍然走下载（会真的发请求）。
    #[tokio::test]
    async fn enable_package_downloads_when_cache_has_no_manifest_entry() {
        use crate::platform_auth::{PlatformAuthManager, PlatformSession, PlatformUserSummary};

        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let server = wiremock::MockServer::start().await;
        let auth = PlatformAuthManager::new();
        auth.set_request_base_for_test(server.uri());
        auth.set_session(PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "u-enable-nomanifest".into(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });

        let cache = PackageKind::Skill.cache_root().unwrap();
        let skill = cache.join("travel");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: travel\ndescription: org travel\n---\nbody\n",
        )
        .unwrap();
        write_catalog_cache(&cache, &catalog_with(vec![remote("travel", "h1")])).unwrap();

        // 没挂下载 mock → 404；真发了请求才会报错。
        let err = enable_package(&auth, PackageKind::Skill, "travel", "u-enable-nomanifest")
            .await
            .expect_err("无台账记录时应重新下载（这里下载失败）");
        assert!(
            err.to_string().contains("下载技能包失败"),
            "应因下载失败报错，实际：{err:#}"
        );
        assert!(
            !server.received_requests().await.unwrap().is_empty(),
            "无台账记录时必须重新下载"
        );
    }

    #[test]
    fn catalog_cache_roundtrip() {
        let root = temp_root("cache");
        let catalog = catalog_with(vec![remote("travel", "hash-a")]);
        write_catalog_cache(&root, &catalog).expect("write");
        let raw = fs::read_to_string(root.join(CATALOG_CACHE)).expect("read");
        let parsed: Catalog = serde_json::from_str(&raw).expect("parse");
        assert_eq!(parsed.skills.len(), 1);
        assert_eq!(parsed.skills[0].slug, "travel");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn available_from_catalog_marks_enabled_and_hides_downloaded() {
        let items = vec![
            remote("alpha", "h-a"),
            remote("beta", "h-b"),
            remote("gamma", "h-c"),
        ];
        let enabled: HashSet<String> = ["alpha".to_string()].into_iter().collect();

        // 目录里 3 条、启用 1 条、本机一条都没下：全列出，只有 alpha 标记 enabled。
        let list = available_from_catalog(items.clone(), &HashSet::new(), &enabled);
        assert_eq!(list.len(), 3);
        assert_eq!(list.iter().filter(|item| item.enabled).count(), 1);
        let alpha = list
            .iter()
            .find(|item| item.slug == "alpha")
            .expect("alpha listed");
        assert!(alpha.enabled);
        assert_eq!(alpha.id, "alpha", "启用键与 SkillDef.id 同口径");
        assert!(!list.iter().find(|item| item.slug == "beta").unwrap().enabled);

        // 已下载的不再出现在「可启用」里（仍走注册表）。
        let present: HashSet<String> = ["beta".to_string()].into_iter().collect();
        let list = available_from_catalog(items, &present, &enabled);
        assert_eq!(list.len(), 2);
        assert!(!list.iter().any(|item| item.slug == "beta"));
    }

    #[test]
    fn available_from_catalog_passes_skill_categories() {
        let mut item = remote("alpha", "h-a");
        item.categories = vec![
            " 工具>信息查询 ".into(),
            "  ".into(),
            "investment-finance".into(),
        ];
        let list = available_from_catalog(vec![item], &HashSet::new(), &HashSet::new());
        assert_eq!(
            list[0].categories,
            vec!["工具>信息查询", "investment-finance"]
        );

        // 旧目录缓存没有 categories 字段：照常反序列化成空数组。
        let legacy: RemoteSkill =
            serde_json::from_str(r#"{"slug":"old","version":"1.0.0","hash":"h","url":"/x"}"#)
                .expect("legacy catalog entry");
        assert!(legacy.categories.is_empty());
    }

    #[test]
    fn available_from_catalog_empty_catalog_is_empty() {
        let list = available_from_catalog(Vec::new(), &HashSet::new(), &HashSet::new());
        assert!(list.is_empty());
    }

    #[test]
    fn available_org_skills_reads_catalog_cache() {
        let root = temp_root("available");
        let mut item = remote("travel", "hash-a");
        item.name = "Travel Reimburse".to_string();
        item.description = "差旅费报销".to_string();
        item.size_bytes = 2048;
        write_catalog_cache(&root, &catalog_with(vec![item])).expect("write");

        let enabled: HashSet<String> = ["travel".to_string()].into_iter().collect();
        let list = available_from_catalog(read_catalog_cache_at(&root), &HashSet::new(), &enabled);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "travel", "启用键用稳定 slug，不用显示名");
        assert_eq!(list[0].name, "Travel Reimburse");
        assert_eq!(list[0].slug, "travel");
        assert_eq!(list[0].description, "差旅费报销");
        assert_eq!(list[0].size_bytes, 2048);
        assert!(list[0].enabled, "启用键是 slug");

        // 显示名不再当启用键。
        let by_display: HashSet<String> = ["Travel Reimburse".to_string()].into_iter().collect();
        let list = available_from_catalog(read_catalog_cache_at(&root), &HashSet::new(), &by_display);
        assert!(!list[0].enabled, "显示名不是启用键");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn policy_file_roundtrip() {
        let root = temp_root("policy");
        write_policy(&root, vec!["travel".into(), "expense".into()]).expect("write");
        assert_eq!(read_policy(&root), vec!["travel", "expense"]);
        assert_eq!(
            read_policy(&root),
            vec!["travel".to_string(), "expense".to_string()]
        );

        // 空策略也要能读（客户端据此判定「没有企业强制默认」）。
        write_policy(&root, Vec::new()).expect("write empty");
        assert!(read_policy(&root).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_parses_plugin_wire_shape() {
        // 插件的键是 `plugins`，不是 `skills`——漏了 alias 会静默变空列表。
        let raw = r#"{
            "catalogHash": "abc",
            "plugins": [{
                "slug": "e2e-plugin",
                "name": "E2E 插件",
                "pluginId": "com.example.e2e",
                "activation": "default_on",
                "version": "1.0.0",
                "hash": "deadbeef",
                "sizeBytes": 264,
                "url": "/auth/partner/plugins/e2e-plugin/1.0.0/download"
            }]
        }"#;
        let catalog: Catalog = serde_json::from_str(raw).expect("parse");
        assert_eq!(catalog.skills.len(), 1, "插件目录不能被解析成空");
        assert_eq!(catalog.skills[0].plugin_id.as_deref(), Some("com.example.e2e"));
        assert!(catalog.skills[0].is_default_on());
    }

    #[test]
    fn catalog_parses_control_plane_shape() {
        let raw = r#"{
            "catalogHash": "abc123",
            "skills": [{
                "slug": "travel",
                "name": "差旅报销",
                "version": "1.2.0",
                "hash": "deadbeef",
                "sizeBytes": 2048,
                "url": "/auth/partner/skills/travel/1.2.0/download"
            }]
        }"#;
        let catalog: Catalog = serde_json::from_str(raw).expect("parse");
        assert_eq!(catalog.catalog_hash, "abc123");
        assert_eq!(catalog.skills[0].slug, "travel");
        assert_eq!(catalog.skills[0].size_bytes, 2048);
        assert_eq!(catalog.skills[0].library, "org", "missing library defaults to org");
    }

    #[test]
    fn split_skill_catalog_by_library() {
        let mut org = remote("travel", "h1");
        org.library = "org".into();
        let mut user = remote("notes", "h2");
        user.library = "user".into();
        let catalog = catalog_with(vec![org, user]);
        let (org_c, user_c) = split_skill_catalog(&catalog);
        assert_eq!(org_c.skills.len(), 1);
        assert_eq!(org_c.skills[0].slug, "travel");
        assert_eq!(user_c.skills.len(), 1);
        assert_eq!(user_c.skills[0].slug, "notes");
        assert!(user_c.skills[0].is_user_library());
    }

    /// 推荐位随目录缓存落盘并透传到 org/user 两份目录；读取按 kind 区分；
    /// 老控制面（没有 recommended 字段）解析为空列表。
    #[test]
    fn recommended_roundtrips_through_catalog_cache_and_split() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let legacy: Catalog =
            serde_json::from_str(r#"{"skills":[],"catalogHash":"h"}"#).expect("legacy catalog");
        assert!(legacy.recommended.is_empty());

        let mut org = remote("travel", "h1");
        org.library = "org".into();
        let mut user = remote("notes", "h2");
        user.library = "user".into();
        let mut catalog = catalog_with(vec![org, user]);
        catalog.recommended = vec!["notes".into(), "travel".into()];

        let (org_c, user_c) = split_skill_catalog(&catalog);
        assert_eq!(org_c.recommended, catalog.recommended);
        assert_eq!(user_c.recommended, catalog.recommended);

        write_metadata_cache(PackageKind::Skill, &catalog).expect("write skill metadata");
        assert_eq!(
            read_catalog_recommended(PackageKind::Skill),
            vec!["notes".to_string(), "travel".to_string()]
        );
        assert!(read_catalog_recommended(PackageKind::Plugin).is_empty());

        let mut plugin_catalog = catalog_with(vec![]);
        plugin_catalog.recommended = vec!["workbuddy.ui-designer".into()];
        write_metadata_cache(PackageKind::Plugin, &plugin_catalog)
            .expect("write plugin metadata");
        assert_eq!(
            read_catalog_recommended(PackageKind::Plugin),
            vec!["workbuddy.ui-designer".to_string()]
        );
    }

    /// 只刷元数据的写入：技能落 org/user 两份目录 + 各自 policy，插件落插件目录。
    #[test]
    fn metadata_cache_writes_skill_catalogs_policies_and_plugin_catalog() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let mut org = remote("travel", "h1");
        org.activation = "default_on".into();
        let mut user = remote("notes", "h2");
        user.library = "user".into();
        user.activation = "default_on".into();
        let optional = remote("opt", "h3");
        let catalog = catalog_with(vec![org, user, optional]);

        write_metadata_cache(PackageKind::Skill, &catalog).expect("write skill metadata");

        let org_cache = external::org_skills_cache_dir().unwrap();
        let user_cache = user_skills_dist_cache_dir().unwrap();
        let org_slugs: Vec<String> = read_catalog_cache_at(&org_cache)
            .into_iter()
            .map(|item| item.slug)
            .collect();
        assert_eq!(org_slugs, vec!["travel", "opt"]);
        let user_slugs: Vec<String> = read_catalog_cache_at(&user_cache)
            .into_iter()
            .map(|item| item.slug)
            .collect();
        assert_eq!(user_slugs, vec!["notes"]);
        assert_eq!(read_policy(&org_cache), vec!["travel", "notes"]);
        assert_eq!(read_policy(&user_cache), vec!["notes"]);

        let mut plugin = remote("plug", "h4");
        plugin.plugin_id = Some("demo".into());
        plugin.activation = "default_on".into();
        let plugin_catalog = catalog_with(vec![plugin]);
        write_metadata_cache(PackageKind::Plugin, &plugin_catalog).expect("write plugin metadata");
        let plugin_cache = org_plugins_cache_dir().unwrap();
        let plugin_slugs: Vec<String> = read_catalog_cache_at(&plugin_cache)
            .into_iter()
            .map(|item| item.slug)
            .collect();
        assert_eq!(plugin_slugs, vec!["plug"]);
    }

    #[test]
    fn materialize_symlinks_cache_into_user_org_bucket() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let cache = PackageKind::Skill.cache_root().unwrap();
        let skill = cache.join("travel");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: travel\ndescription: org travel\n---\nbody\n",
        )
        .unwrap();
        let hash = provenance::skill_dir_hash(crate::env::process_io().as_ref(), &skill).unwrap();
        write_manifest(
            cache_io().as_ref(),
            &cache,
            &HashMap::from([(
                "travel".to_string(),
                ManifestEntry {
                    remote_hash: "remote-1".into(),
                    local_hash: hash.clone(),
                },
            )]),
        )
        .unwrap();
        write_policy(&cache, vec!["travel".into()]).unwrap();

        let env = user_tree_env("u-org-mat").expect("user tree env");
        let n = materialize_org_for_user(env.as_ref(), "u-org-mat", PackageKind::Skill).unwrap();
        // Symlink may already exist from ensure_user_layout (0) or be created here (1).
        assert!(n <= 1, "unexpected materialize count {n}");
        let user_root = user_org_bucket(env.as_ref(), PackageKind::Skill).unwrap();
        assert!(
            crate::skills::shared_link::is_symlink_to(&user_root, &cache),
            "org bucket should symlink to shared cache"
        );
        assert!(user_root.join("travel").join("SKILL.md").is_file());
        assert_eq!(read_policy(&user_root), vec!["travel".to_string()]);
        assert!(external::is_org_skills_path(&user_root.join("travel")));

        // Second pass: symlink already correct → no refresh.
        let n2 = materialize_org_for_user(env.as_ref(), "u-org-mat", PackageKind::Skill).unwrap();
        assert_eq!(n2, 0);
    }

    #[test]
    fn materialize_user_dist_into_skills_user() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let cache = user_skills_dist_cache_dir().unwrap();
        let skill = cache.join("notes");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: notes\ndescription: user dist\n---\nbody\n",
        )
        .unwrap();
        let hash = provenance::skill_dir_hash(crate::env::process_io().as_ref(), &skill).unwrap();
        write_manifest(
            cache_io().as_ref(),
            &cache,
            &HashMap::from([(
                "notes".to_string(),
                ManifestEntry {
                    remote_hash: "remote-1".into(),
                    local_hash: hash,
                },
            )]),
        )
        .unwrap();

        let env = user_tree_env("u-user-mat").expect("user tree env");
        let n = materialize_user_dist_for_user(env.as_ref(), "u-user-mat").unwrap();
        assert_eq!(n, 1);
        let user_root = user_skills_bucket(env.as_ref()).unwrap();
        assert!(user_root.join("notes").join("SKILL.md").is_file());
    }

    /// 物化落在 Bootstrap 用户树：`env.home_root()/.pointer/skills/...`。
    ///
    /// 建环境期只能看宿主上的用户两棵树（`user_host_view_env` 与 `EnvUse::Bootstrap`
    /// 同一实现），物化必须写进这棵树的 `skills/org`（共享缓存软链）。
    #[test]
    fn materialize_writes_into_bootstrap_home_root() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let uid = "u-bootstrap-home";
        let cache = PackageKind::Skill.cache_root().unwrap();
        let skill = cache.join("travel");
        fs::create_dir_all(&skill).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: travel\ndescription: org travel\n---\nbody\n",
        )
        .unwrap();
        let hash = provenance::skill_dir_hash(crate::env::process_io().as_ref(), &skill).unwrap();
        write_manifest(
            cache_io().as_ref(),
            &cache,
            &HashMap::from([(
                "travel".to_string(),
                ManifestEntry {
                    remote_hash: "r1".into(),
                    local_hash: hash,
                },
            )]),
        )
        .unwrap();

        // Bootstrap 用户树视图（`EnvUse::Bootstrap` 的实现）。
        let env = crate::env::session_env::user_host_view_env(uid).expect("bootstrap env");
        // 整条物化链（org 技能 + 插件 + 用户库）都只拿到这一份用户树视图。
        materialize_all_for_user(env.as_ref(), uid);

        let skill_md = env
            .home_root()
            .join(".pointer")
            .join("skills")
            .join("org")
            .join("travel")
            .join("SKILL.md");
        assert!(
            env.metadata(&skill_md).map(|m| m.is_file).unwrap_or(false),
            "物化应落在 Bootstrap 用户树 {}",
            skill_md.display()
        );
        // 用户树之外写不进去：这份视图的路径表只挂该用户 home / data（+ 共享技能树），
        // 物化链拿到的环境不会把宿主当成自己的根。
        let outside = temp.path().join("outside-user-tree.txt");
        let denied = env.write_file(&outside, b"escape");
        assert!(
            denied.is_err(),
            "Bootstrap 用户树视图不该能写 {}（写到了整机直通）",
            outside.display()
        );
        assert!(!outside.exists(), "越界写入不应落盘");
    }

    /// 目录里有的平台技能，未启用就不进注册表、也不注入 `<available_skills>`；
    /// 启用后才出现。用户树里已有的包（历史全量下载）同样按这个口径过滤。
    #[test]
    fn reload_meta_hides_platform_skill_until_enabled() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let uid = "u-org-filter";
        let session = crate::env::SessionEnv::open_local(uid, "org-filter").expect("session");
        let env = session.environment();
        let org_dir = env.home_root().join(".pointer").join("skills").join("org");
        let pkg = org_dir.join("travel");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\nbody\n",
        )
        .unwrap();
        // 目录缓存里登记这个技能 = 平台技能。
        let cache = external::org_skills_cache_dir().unwrap();
        write_catalog_cache(&cache, &catalog_with(vec![remote("travel", "h1")])).unwrap();

        let registry = crate::skills::SkillRegistry::new();
        let _bound = crate::env::EnvironmentGuard::enter(session);

        registry.reload_meta_for(uid, env.as_ref()).expect("reload");
        assert!(
            registry.get("travel").is_none(),
            "未启用的平台技能不该进注册表"
        );
        // 运行时的启用集合（agentSkillState）也是空的 → 不注入 <available_skills>。
        let ids: Vec<String> = enabled_skill_ids_for_user(uid).into_iter().collect();
        assert!(ids.is_empty());
        let (prompts, _tools, _missing) = registry.progressive_context(env.as_ref(), &ids);
        assert!(prompts.is_empty(), "没有启用项就不注入 <available_skills>");

        // 员工勾选后（写进 agentSkillState）才进注册表。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "travel".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        registry.reload_meta_for(uid, env.as_ref()).expect("reload2");
        assert!(registry.get("travel").is_some(), "启用后应进注册表");
        let mut ids: Vec<String> = enabled_skill_ids_for_user(uid).into_iter().collect();
        ids.sort();
        assert_eq!(ids, vec!["travel".to_string()]);
        let (prompts, _tools, _missing) = registry.progressive_context(env.as_ref(), &ids);
        assert!(
            prompts.iter().any(|block| block.contains("<name>travel</name>")),
            "启用后应注入 <available_skills>"
        );
    }

    /// 企业标了 `default_on` 的技能：员工没勾也进注册表，且条目带
    /// `default_enabled = true`；员工关掉只影响注入，注册表保留（可重新勾选）。
    #[test]
    fn default_on_platform_skill_enters_registry_without_explicit_enable() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let uid = "u-org-default-on";
        let session = crate::env::SessionEnv::open_local(uid, "org-default-on").expect("session");
        let env = session.environment();
        let org_dir = env.home_root().join(".pointer").join("skills").join("org");
        let pkg = org_dir.join("travel");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\nbody\n",
        )
        .unwrap();
        let cache = external::org_skills_cache_dir().unwrap();
        write_catalog_cache(&cache, &catalog_with(vec![remote("travel", "h1")])).unwrap();
        // 企业策略：travel 默认启用。
        write_policy(&cache, vec!["travel".to_string()]).unwrap();

        let registry = crate::skills::SkillRegistry::new();
        let _bound = crate::env::EnvironmentGuard::enter(session);

        registry.reload_meta_for(uid, env.as_ref()).expect("reload");
        let skill = registry
            .get("travel")
            .expect("default_on 技能没勾选也应进注册表");
        assert!(
            skill.default_enabled,
            "注册表条目应带 default_enabled=true（企业 activation=default_on）"
        );

        // 员工在 general 里关掉 → 只影响注入，注册表仍保留（设置页能重新勾选）。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "travel".to_string(),
                crate::models::SkillToggle::Off,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        registry.reload_meta_for(uid, env.as_ref()).expect("reload2");
        assert!(
            registry.get("travel").is_some(),
            "关掉只影响注入；注册表保留才能重新勾选"
        );
        let (prompts, _tools, _missing) =
            registry.progressive_context(env.as_ref(), &["other".to_string()]);
        assert!(
            !prompts
                .iter()
                .any(|block| block.contains("<name>travel</name>")),
            "没进启用列表就不该注入 <available_skills>"
        );
    }

    /// 包内 `SKILL.md` 的 name 与安装目录 slug 不同、且没有 `slug` 字段时：
    /// - `SkillDef.id` 取安装目录名（= 平台 slug），name 保留 manifest.name；
    /// - 展示名取平台目录中文名（只做展示）；
    /// - 显示名不再能当 id 查询 / 启用键。
    #[test]
    fn reload_meta_uses_install_dir_slug_as_id() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let uid = "u-org-alias";
        let session = crate::env::SessionEnv::open_local(uid, "org-alias").expect("session");
        let env = session.environment();
        let org_dir = env.home_root().join(".pointer").join("skills").join("org");
        let pkg = org_dir.join("beike-assistant");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("SKILL.md"),
            "---\nname: 贝壳找房智能助手\ndescription: 贝壳找房智能助手\n---\nbody\n",
        )
        .unwrap();
        let cache = external::org_skills_cache_dir().unwrap();
        let mut item = remote("beike-assistant", "h1");
        item.name = "贝壳找房".to_string();
        write_catalog_cache(&cache, &catalog_with(vec![item])).unwrap();

        // 启用集合只认 slug；只写显示名时平台技能不进注册表。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "贝壳找房".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        let registry = crate::skills::SkillRegistry::new();
        let _bound = crate::env::EnvironmentGuard::enter(session);
        registry.reload_meta_for(uid, env.as_ref()).expect("reload");
        assert!(
            registry.get("beike-assistant").is_none(),
            "启用集合只认 slug，显示名启用不算启用"
        );

        // 按 slug 启用后：id = 安装目录名，name 仍是 manifest.name。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "beike-assistant".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");
        registry.reload_meta_for(uid, env.as_ref()).expect("reload");

        let skill = registry
            .get("beike-assistant")
            .expect("按 slug 启用后应进注册表");
        assert_eq!(skill.id, "beike-assistant");
        assert_eq!(skill.name, "贝壳找房智能助手");
        assert_eq!(
            skill.display_name, "贝壳找房",
            "展示名应取平台目录中文名，id 保持稳定 slug"
        );
        assert!(
            registry.get("贝壳找房").is_none(),
            "显示名不再当 id 解析"
        );
        let ids = registry.canonicalize_ids(vec!["贝壳找房".to_string()]);
        assert_eq!(ids, vec!["贝壳找房".to_string()], "不做别名映射");

        let (prompts, _tools, missing) =
            registry.progressive_context(env.as_ref(), &["贝壳找房".to_string()]);
        assert_eq!(missing, vec!["贝壳找房".to_string()], "显示名不再解析");
        assert!(prompts
            .iter()
            .any(|block| block.contains("<name>贝壳找房</name>") && block.contains("未安装")));

        let (prompts, _tools, missing) =
            registry.progressive_context(env.as_ref(), &["beike-assistant".to_string()]);
        assert!(missing.is_empty());
        assert!(
            prompts
                .iter()
                .any(|block| block.contains("<name>beike-assistant</name>")),
            "技能索引的 <name> 是 skill_read 用的 id（slug），不是展示名"
        );
        assert!(
            !prompts.iter().any(|block| {
                block.contains("<name>贝壳找房</name>")
                    || block.contains("<name>贝壳找房智能助手</name>")
            }),
            "展示名 / manifest.name 不能出现在 <name> 里"
        );
    }

    /// 目录 / 包下载走的是自带 HTTP 客户端的路径：401 必须与
    /// `platform_auth` 同口径 —— 先刷新重试一次，只有刷新也失败才算会话失效。
    /// 否则打开工作区面板就会把「token 过期」当成「登录已失效」报给用户。
    mod platform_401_retry {
        use super::*;
        use crate::platform_auth::{PlatformAuthManager, PlatformSession, PlatformUserSummary};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        /// `set_session` / 刷新会写 auth.dat，必须落在临时 app data 目录。
        /// 退出（含 panic）必须清掉这个进程级覆盖，否则残留的已删除目录会
        /// 拖垮其它并发用例。
        struct AppData {
            _guard: std::sync::MutexGuard<'static, ()>,
            _tmp: tempfile::TempDir,
        }

        impl Drop for AppData {
            fn drop(&mut self) {
                crate::storage::clear_test_app_data_dir();
            }
        }

        fn isolated_app_data() -> AppData {
            let guard = crate::storage::test_app_data_dir_lock();
            let tmp = tempfile::tempdir().expect("tempdir");
            crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
            AppData {
                _guard: guard,
                _tmp: tmp,
            }
        }

        fn manager_against(server: &MockServer) -> PlatformAuthManager {
            let auth = PlatformAuthManager::new();
            auth.set_request_base_for_test(server.uri());
            auth
        }

        fn session_with(access_token: &str, refresh_token: &str) -> PlatformSession {
            PlatformSession {
                access_token: access_token.to_string(),
                refresh_token: refresh_token.to_string(),
                expires_at: chrono::Utc::now().timestamp() + 3600,
                agent_id: "agent-1".to_string(),
                user: PlatformUserSummary {
                    id: "test-user".to_string(),
                    nickname: None,
                    is_platform_admin: false,
                    included_tokens: 0,
                    consumed_tokens: 0,
                    token_quota_exhausted: false,
                },
            }
        }

        fn token_body(access_token: &str) -> serde_json::Value {
            serde_json::json!({
                "access_token": access_token,
                "refresh_token": "refresh-token-2",
                "expires_in": 3600,
                "agent_id": "agent-1",
                "user": { "id": "test-user" }
            })
        }

        fn catalog_body(slug: &str) -> serde_json::Value {
            serde_json::json!({
                "catalogHash": "c1",
                "skills": [{
                    "slug": slug,
                    "name": slug,
                    "version": "1.0.0",
                    "hash": "h1",
                    "url": format!("/auth/partner/skills/{slug}/1.0.0/download"),
                }]
            })
        }

        /// 刷新接口返回「refresh token 已死」。
        async fn mount_dead_refresh(server: &MockServer) {
            Mock::given(method("POST"))
                .and(path("/auth/app/token"))
                .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                    "error": "invalid_grant",
                    "error_description": "invalid_refresh_token"
                })))
                .mount(server)
                .await;
        }

        fn token_endpoint_calls(requests: &[wiremock::Request]) -> usize {
            requests
                .iter()
                .filter(|r| r.url.path() == "/auth/app/token")
                .count()
        }

        #[tokio::test]
        async fn fetch_catalog_refreshes_once_on_401() {
            let _app_data = isolated_app_data();
            let server = MockServer::start().await;
            let accepted = Arc::new(AtomicUsize::new(0));
            let counter = accepted.clone();

            Mock::given(method("GET"))
                .and(path("/auth/partner/skills"))
                .and(header("authorization", "Bearer stale-token"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/auth/partner/skills"))
                .and(header("authorization", "Bearer fresh-token"))
                .respond_with(move |_: &wiremock::Request| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    ResponseTemplate::new(200).set_body_json(catalog_body("travel"))
                })
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/auth/app/token"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(token_body("fresh-token")),
                )
                .mount(&server)
                .await;

            let auth = manager_against(&server);
            auth.set_session(session_with("stale-token", "refresh-token-1"));

            let catalog = fetch_catalog(&auth, PackageKind::Skill)
                .await
                .expect("401 应被刷新重试吞掉，不该冒到调用方");

            assert_eq!(catalog.skills.len(), 1);
            assert_eq!(catalog.skills[0].slug, "travel");
            assert_eq!(accepted.load(Ordering::SeqCst), 1, "只重试一次");
            assert!(auth.session_view().logged_in, "401 不该清会话");
            assert_eq!(auth.access_token().as_deref(), Some("fresh-token"));

            let requests = server.received_requests().await.unwrap_or_default();
            assert_eq!(token_endpoint_calls(&requests), 1, "刷新只发生一次");
            let catalog_calls = requests
                .iter()
                .filter(|r| r.url.path() == "/auth/partner/skills")
                .count();
            assert_eq!(catalog_calls, 2, "原始请求 + 一次重试");
        }

        #[tokio::test]
        async fn fetch_catalog_clears_session_when_refresh_is_rejected() {
            let _app_data = isolated_app_data();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/auth/partner/skills"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            mount_dead_refresh(&server).await;

            let auth = manager_against(&server);
            auth.set_session(session_with("stale-token", "dead-refresh"));

            let err = fetch_catalog(&auth, PackageKind::Skill)
                .await
                .expect_err("刷新也被拒时必须报错");
            assert!(
                err.to_string().contains("platform_token_expired"),
                "前端按这个文案映射登录失效：{err:#}"
            );
            assert!(!auth.session_view().logged_in, "会话确实失效，应清掉");
            assert!(auth.access_token().is_none());
        }

        #[tokio::test]
        async fn download_package_refreshes_once_on_401() {
            let _app_data = isolated_app_data();
            let server = MockServer::start().await;
            let accepted = Arc::new(AtomicUsize::new(0));
            let counter = accepted.clone();

            Mock::given(method("GET"))
                .and(path("/pkg.zip"))
                .and(header("authorization", "Bearer stale-token"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/pkg.zip"))
                .and(header("authorization", "Bearer fresh-token"))
                .respond_with(move |_: &wiremock::Request| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    ResponseTemplate::new(200).set_body_bytes(b"zip-bytes".to_vec())
                })
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/auth/app/token"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(token_body("fresh-token")),
                )
                .mount(&server)
                .await;

            let auth = manager_against(&server);
            auth.set_session(session_with("stale-token", "refresh-token-1"));

            let bytes = download_package(&auth, &format!("{}/pkg.zip", server.uri()))
                .await
                .expect("401 应被刷新重试吞掉");
            assert_eq!(bytes, b"zip-bytes".to_vec());
            assert_eq!(accepted.load(Ordering::SeqCst), 1, "只重试一次");
            assert!(auth.session_view().logged_in);

            let requests = server.received_requests().await.unwrap_or_default();
            assert_eq!(token_endpoint_calls(&requests), 1, "刷新只发生一次");
        }

        #[tokio::test]
        async fn download_package_clears_session_when_refresh_is_rejected() {
            let _app_data = isolated_app_data();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/pkg.zip"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            mount_dead_refresh(&server).await;

            let auth = manager_against(&server);
            auth.set_session(session_with("stale-token", "dead-refresh"));

            let err = download_package(&auth, &format!("{}/pkg.zip", server.uri()))
                .await
                .expect_err("刷新也被拒时必须报错");
            assert!(
                err.to_string().contains("platform_token_expired"),
                "前端按这个文案映射登录失效：{err:#}"
            );
            assert!(!auth.session_view().logged_in);
        }

        /// 稳态零网络：token 还有余量时不发刷新请求。
        #[tokio::test]
        async fn fetch_catalog_does_not_refresh_with_a_valid_token() {
            let _app_data = isolated_app_data();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/auth/partner/skills"))
                .respond_with(ResponseTemplate::new(200).set_body_json(catalog_body("travel")))
                .mount(&server)
                .await;

            let auth = manager_against(&server);
            auth.set_session(session_with("good-token", "refresh-token-1"));

            fetch_catalog(&auth, PackageKind::Skill)
                .await
                .expect("有效 token 直接 200");

            let requests = server.received_requests().await.unwrap_or_default();
            assert_eq!(
                token_endpoint_calls(&requests),
                0,
                "有余量时不该发刷新请求"
            );
            assert_eq!(auth.access_token().as_deref(), Some("good-token"));
        }
    }

    #[test]
    fn remote_catalog_deserializes_avatar_url_and_passes_it_to_available() {
        let raw = serde_json::json!({
            "catalogHash": "c",
            "skills": [
                {
                    "slug": "travel",
                    "name": "travel",
                    "version": "1.0.0",
                    "hash": "h",
                    "url": "/auth/partner/skills/travel/1.0.0/download",
                    "avatarUrl": "/auth/partner/skills/travel/1.0.0/avatar"
                },
                {
                    "slug": "plain",
                    "name": "plain",
                    "version": "1.0.0",
                    "hash": "h2",
                    "url": "/auth/partner/skills/plain/1.0.0/download"
                }
            ]
        });
        let catalog: Catalog = serde_json::from_value(raw).expect("catalog");
        assert_eq!(
            catalog.skills[0].avatar_url,
            "/auth/partner/skills/travel/1.0.0/avatar"
        );
        assert_eq!(catalog.skills[1].avatar_url, "");

        let available = available_from_catalog(catalog.skills, &HashSet::new(), &HashSet::new());
        assert_eq!(
            available[0].avatar_url,
            "/auth/partner/skills/travel/1.0.0/avatar"
        );
        assert_eq!(available[1].avatar_url, "");
        let value = serde_json::to_value(&available[0]).expect("json");
        assert_eq!(value["avatarUrl"], "/auth/partner/skills/travel/1.0.0/avatar");
    }

    #[tokio::test]
    async fn org_package_avatar_path_caches_skill_and_plugin_avatars() {
        use crate::platform_auth::{PlatformAuthManager, PlatformSession, PlatformUserSummary};
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let server = MockServer::start().await;
        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 9, 8, 7];
        Mock::given(method("GET"))
            .and(path("/auth/partner/skills/travel/1.0.0/avatar"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/plugins/expert/1.0.0/avatar"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"></svg>"#;
        Mock::given(method("GET"))
            .and(path("/auth/partner/skills/vector/1.0.0/avatar"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(svg.to_vec(), "image/svg+xml"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/skills/gone/1.0.0/avatar"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let mut travel = remote("travel", "h1");
        travel.avatar_url = "/auth/partner/skills/travel/1.0.0/avatar".into();
        let mut gone = remote("gone", "h2");
        gone.avatar_url = "/auth/partner/skills/gone/1.0.0/avatar".into();
        let mut expert = remote("expert", "h3");
        expert.avatar_url = "/auth/partner/plugins/expert/1.0.0/avatar".into();
        let mut vector = remote("vector", "h5");
        vector.avatar_url = "/auth/partner/skills/vector/1.0.0/avatar".into();

        // 目录缓存：技能放 org-skills 缓存根，插件放 org-plugins 缓存根。
        let skill_cache = external::org_skills_cache_dir().expect("skill cache");
        write_catalog_cache(
            &skill_cache,
            &catalog_with(vec![travel, gone, remote("plain", "h4"), vector]),
        )
        .expect("write skill catalog");
        let plugin_cache = org_plugins_cache_dir().expect("plugin cache");
        write_catalog_cache(&plugin_cache, &catalog_with(vec![expert])).expect("write plugin catalog");

        let auth = PlatformAuthManager::new();
        auth.set_session(PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "tester".into(),
                nickname: Some("tester".into()),
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        auth.set_request_base_for_test(&server.uri());

        let skill_path = org_package_avatar_path(&auth, PackageKind::Skill, "travel")
            .await
            .expect("skill avatar")
            .expect("skill avatar present");
        assert_eq!(
            skill_path,
            temp.path()
                .join("org-marketplace/avatars/skills/travel/1.0.0.png")
        );
        assert_eq!(std::fs::read(&skill_path).expect("read"), png);
        // 缓存根不能落在会被扫描 / 清理的包目录下面。
        assert!(!skill_path.starts_with(&skill_cache));
        assert!(!skill_path.starts_with(user_skills_dist_cache_dir().expect("dist")));

        // 第二次命中本地缓存：mock 的 expect(1) 保证不会再次请求。
        let again = org_package_avatar_path(&auth, PackageKind::Skill, "travel")
            .await
            .expect("again")
            .expect("present");
        assert_eq!(again, skill_path);

        // SVG 头像必须带 .svg 后缀：无扩展名会被 Tauri asset 协议判成 text/html。
        let vector_path = org_package_avatar_path(&auth, PackageKind::Skill, "vector")
            .await
            .expect("svg avatar")
            .expect("svg avatar present");
        assert_eq!(
            vector_path,
            temp.path()
                .join("org-marketplace/avatars/skills/vector/1.0.0.svg")
        );
        assert_eq!(std::fs::read(&vector_path).expect("read svg"), svg);

        let plugin_path = org_package_avatar_path(&auth, PackageKind::Plugin, "expert")
            .await
            .expect("plugin avatar")
            .expect("plugin avatar present");
        assert_eq!(
            plugin_path,
            temp.path()
                .join("org-marketplace/avatars/plugins/expert/1.0.0.png")
        );
        assert!(!plugin_path.starts_with(&plugin_cache));
        assert_eq!(std::fs::read(&plugin_path).expect("read"), png);

        // 404 / 没 avatarUrl / 目录里没有 / 非法 slug：都返回 None，不写负缓存。
        assert!(org_package_avatar_path(&auth, PackageKind::Skill, "gone")
            .await
            .expect("gone")
            .is_none());
        assert!(!temp
            .path()
            .join("org-marketplace/avatars/skills/gone/1.0.0.png")
            .exists());
        assert!(org_package_avatar_path(&auth, PackageKind::Skill, "plain")
            .await
            .expect("plain")
            .is_none());
        assert!(org_package_avatar_path(&auth, PackageKind::Skill, "missing")
            .await
            .expect("missing")
            .is_none());
        assert!(org_package_avatar_path(&auth, PackageKind::Skill, "../escape")
            .await
            .expect("bad slug")
            .is_none());

        crate::storage::clear_test_app_data_dir();
        drop(_guard);
    }

    #[test]
    fn parse_plugin_preview_reads_tags_prompts_and_skills() {
        let buf = demo_plugin_zip();
        let preview = parse_plugin_preview(&buf).expect("parse preview");
        assert_eq!(preview.description, "演示专家简介");
        assert_eq!(
            preview.tags,
            vec![OrgPluginPreviewTag {
                zh: "演示".into(),
                en: "Demo".into(),
            }]
        );
        assert_eq!(preview.quick_prompts.len(), 1);
        assert_eq!(preview.quick_prompts[0].zh, "帮我看看");
        assert_eq!(
            preview.default_init_prompt.as_ref().map(|t| t.zh.as_str()),
            Some("开始演示")
        );
        assert!(preview.is_expert);
        assert_eq!(
            preview.skills,
            vec![OrgPluginPreviewSkill {
                id: "demo-kb".into(),
                name: "demo-kb".into(),
                description: "演示技能".into(),
            }]
        );
    }

    #[test]
    fn catalog_item_deserializes_shipped_plugin_preview() {
        let raw = r#"{
            "plugins": [{
                "slug": "workbuddy.demo",
                "name": "演示专家",
                "version": "1.0.0",
                "hash": "h1",
                "url": "/auth/partner/plugins/workbuddy.demo/1.0.0/download",
                "preview": {
                    "description": "演示专家简介",
                    "tags": [{"zh": "演示", "en": "Demo"}],
                    "quickPrompts": [{"zh": "帮我看看", "en": "Take a look"}],
                    "defaultInitPrompt": {"zh": "开始演示", "en": "Start"},
                    "skills": [{"id": "demo-kb", "name": "demo-kb", "description": "演示技能"}],
                    "isExpert": true
                }
            }],
            "catalogHash": "c1"
        }"#;
        let catalog: Catalog = serde_json::from_str(raw).expect("catalog json");
        let preview = catalog.skills[0]
            .preview
            .as_ref()
            .expect("目录应带 preview");
        assert_eq!(preview.description, "演示专家简介");
        assert_eq!(preview.tags[0].zh, "演示");
        assert_eq!(preview.quick_prompts[0].zh, "帮我看看");
        assert_eq!(
            preview.default_init_prompt.as_ref().map(|t| t.zh.as_str()),
            Some("开始演示")
        );
        assert!(preview.is_expert);
        assert_eq!(preview.skills[0].id, "demo-kb");

        // 旧目录缓存没有 preview 字段也能正常解析。
        let legacy: Catalog = serde_json::from_str(
            r#"{"plugins":[{"slug":"old","version":"1.0.0","hash":"h","url":"/x"}],"catalogHash":"c"}"#,
        )
        .expect("legacy catalog");
        assert!(legacy.skills[0].preview.is_none());
    }

    #[tokio::test]
    async fn preview_package_downloads_and_parses_without_installing() {
        use crate::platform_auth::{PlatformAuthManager, PlatformSession, PlatformUserSummary};
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());

        let zip = demo_plugin_zip();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/plugins/workbuddy.demo/1.0.0/download"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .expect(1)
            .mount(&server)
            .await;

        let mut item = remote("workbuddy.demo", "h1");
        item.url = "/auth/partner/plugins/workbuddy.demo/1.0.0/download".into();
        let plugin_cache = org_plugins_cache_dir().expect("plugin cache");
        write_catalog_cache(&plugin_cache, &catalog_with(vec![item])).expect("write catalog");

        let auth = PlatformAuthManager::new();
        auth.set_session(PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "tester".into(),
                nickname: Some("tester".into()),
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        auth.set_request_base_for_test(&server.uri());

        let preview = preview_package(&auth, PackageKind::Plugin, "workbuddy.demo")
            .await
            .expect("preview");
        assert_eq!(preview.description, "演示专家简介");
        assert_eq!(preview.tags.len(), 1);
        assert_eq!(preview.skills.len(), 1);
        // 预览只下载解析，不落到已安装缓存目录。
        assert!(!plugin_cache.join("workbuddy.demo").exists());

        crate::storage::clear_test_app_data_dir();
        drop(_guard);
    }
}
