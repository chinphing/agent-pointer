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
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Host cache for enterprise plugin zips (`{app_data}/org-plugins/`).
pub fn org_plugins_cache_dir() -> Result<PathBuf> {
    let dir = crate::storage::app_data_dir()?.join(ORG_PLUGINS_CACHE_DIR);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Host cache for admin skills marked `library=user` (`{app_data}/user-skills-dist/`).
pub fn user_skills_dist_cache_dir() -> Result<PathBuf> {
    let dir = crate::storage::app_data_dir()?.join(USER_SKILLS_DIST_CACHE_DIR);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Backward-compatible name: now the org-plugins **cache**, not process home.
pub fn plugins_root() -> Result<PathBuf> {
    org_plugins_cache_dir()
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Host path of this user's org bucket under their layout home.
///
/// For skills this may be a symlink to `{app_data}/org-skills`; callers that
/// need a real directory (plugin copy) still get `create_dir_all` here.
pub fn user_org_bucket(session_user_id: &str, kind: PackageKind) -> Result<PathBuf> {
    let layout =
        crate::user_data_paths::ensure_user_layout(session_user_id, "org-materialize")?;
    let dir = layout
        .home
        .join(".pointer")
        .join(kind.session_bucket_name())
        .join("org");
    if kind != PackageKind::Skill {
        fs::create_dir_all(&dir)
            .with_context(|| format!("create user org bucket {}", dir.display()))?;
    } else if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }
    Ok(dir)
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Host path of this user's writable skill library (`skills/user`).
pub fn user_skills_bucket(session_user_id: &str) -> Result<PathBuf> {
    let layout =
        crate::user_data_paths::ensure_user_layout(session_user_id, "user-skills-materialize")?;
    let dir = layout.home.join(".pointer").join("skills").join("user");
    fs::create_dir_all(&dir)
        .with_context(|| format!("create user skills bucket {}", dir.display()))?;
    Ok(dir)
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn copy_dir_overwrite(src: &Path, dst: &Path) -> Result<()> {
    super::runtime_dirs::with_preserved_skill_runtime_dirs(dst, || {
        if dst.exists() {
            fs::remove_dir_all(dst)
                .with_context(|| format!("remove {}", dst.display()))?;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_tree(src, dst)
    })
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        // Materialize copies source trees that should not include a portable venv.
        if super::runtime_dirs::is_skill_runtime_dir_name(&name_str) {
            continue;
        }
        let ty = entry.file_type()?;
        let to = dst.join(&name);
        if ty.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &to).with_context(|| {
                format!("copy {} -> {}", entry.path().display(), to.display())
            })?;
        }
    }
    Ok(())
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn copy_meta_file(cache: &Path, user_root: &Path, name: &str) -> Result<()> {
    let src = cache.join(name);
    if !src.is_file() {
        return Ok(());
    }
    let dst = user_root.join(name);
    fs::copy(&src, &dst)
        .with_context(|| format!("copy meta {} -> {}", src.display(), dst.display()))?;
    Ok(())
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Copy packages from a host cache into a user-tree bucket.
///
/// Skips a destination that diverges from both the cache and the last
/// materialized hash (employee edited). Overwrites when missing or still
/// matching the previous cache hash.
fn materialize_cache_into(
    session_user_id: &str,
    kind: PackageKind,
    cache: &Path,
    user_root: &Path,
    label: &str,
) -> Result<usize> {
    let uid = session_user_id.trim();
    let cache_manifest = read_manifest(cache);
    let mut user_manifest = read_manifest(user_root);
    let mut copied = 0usize;
    let mut dirty = false;

    if cache.is_dir() {
        for entry in fs::read_dir(cache).with_context(|| format!("read {}", cache.display()))? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let dest = user_root.join(name);
            let cache_hash = match dir_hash(kind, &path) {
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

            if !dest.is_dir() {
                copy_dir_overwrite(&path, &dest)?;
                user_manifest.insert(name.to_string(), cache_entry);
                dirty = true;
                copied += 1;
                continue;
            }

            let user_hash = match dir_hash(kind, &dest) {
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
                copy_dir_overwrite(&path, &dest)?;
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
    if user_root.is_dir() {
        let remote_keys: HashSet<String> = cache_manifest.keys().cloned().collect();
        let mut also_present = HashSet::new();
        if cache.is_dir() {
            for entry in fs::read_dir(cache).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        if !name.starts_with('.') {
                            also_present.insert(name.to_string());
                        }
                    }
                }
            }
        }
        let present = if remote_keys.is_empty() {
            also_present
        } else {
            remote_keys.union(&also_present).cloned().collect()
        };
        for entry in fs::read_dir(user_root)
            .with_context(|| format!("read {}", user_root.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || present.contains(name) {
                continue;
            }
            let unmodified = user_manifest
                .get(name)
                .and_then(|e| dir_hash(kind, &path).ok().map(|c| c == e.local_hash))
                .unwrap_or(false);
            if unmodified {
                if let Err(err) = fs::remove_dir_all(&path) {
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
    copy_meta_file(cache, user_root, POLICY_FILE)?;
    copy_meta_file(cache, user_root, CATALOG_CACHE)?;
    if dirty {
        write_manifest(user_root, &user_manifest)?;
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
pub fn materialize_org_for_user(session_user_id: &str, kind: PackageKind) -> Result<usize> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        log::info!("org materialize: skip empty user for {}", kind.segment());
        return Ok(0);
    }
    let cache = kind.cache_root()?;
    let user_root = user_org_bucket(uid, kind)?;
    if kind == PackageKind::Skill {
        let dockerish = crate::server_config::sandbox_tier_configured();
        // Docker / remote: guest already bind-mounts `{app_data}/org-skills`.
        // Do not symlink under the mounted home (host abs path breaks skill_read).
        if dockerish {
            log::info!(
                "org materialize: skip skills symlink/copy (docker/remote shared overlay) user={}",
                crate::user_key::user_key(uid)
            );
            return Ok(0);
        }
        match crate::skills::shared_link::ensure_shared_bucket_symlink(&user_root, &cache) {
            Ok(created) => {
                log::info!(
                    "org materialize: skills symlink user={} created={created} dest={}",
                    crate::user_key::user_key(uid),
                    user_root.display()
                );
                return Ok(usize::from(created));
            }
            Err(err) => {
                log::warn!(
                    "org materialize: skills symlink failed ({err:#}); falling back to copy user={}",
                    crate::user_key::user_key(uid)
                );
            }
        }
    }
    materialize_cache_into(uid, kind, &cache, &user_root, "org")
}

/// Copy admin `library=user` skills into `{home}/.pointer/skills/user`.
pub fn materialize_user_dist_for_user(session_user_id: &str) -> Result<usize> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        log::info!("user-dist materialize: skip empty user");
        return Ok(0);
    }
    let cache = user_skills_dist_cache_dir()?;
    let user_root = user_skills_bucket(uid)?;
    materialize_cache_into(uid, PackageKind::Skill, &cache, &user_root, "user-dist")
}

/// Best-effort: org (+ plugins) then user-library skill dist.
pub fn materialize_all_for_user(session_user_id: &str) {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return;
    }
    for kind in [PackageKind::Skill, PackageKind::Plugin] {
        if let Err(err) = materialize_org_for_user(uid, kind) {
            log::warn!(
                "org materialize kind={} user={}: {err:#}",
                kind.segment(),
                crate::user_key::user_key(uid)
            );
        }
    }
    if let Err(err) = materialize_user_dist_for_user(uid) {
        log::warn!(
            "user-dist materialize user={}: {err:#}",
            crate::user_key::user_key(uid)
        );
    }
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// 插件目录的内容哈希：所有文件的 (相对路径, 内容 sha256) 排序后再哈希。
/// 技能用 `SKILL.md` 单文件哈希就够，插件没有统一入口文件，只能整目录算。
pub fn plugin_dir_hash(dir: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};

    let mut files: Vec<(String, String)> = Vec::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(dir)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        let digest = Sha256::digest(fs::read(entry.path())?);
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
/// 技能按资源 slug 建目录，但 `SkillDef.id` 是 `SKILL.md` 的 `name`——控制面
/// 一直把两者当同一个键（`default_on` 策略文件也是），所以这里同时认 slug 和 name。
/// 插件的 install key 是 `plugin_id`，只按 key 判。
fn is_enabled(
    kind: PackageKind,
    remote: &RemoteSkill,
    key: &str,
    enabled: &HashSet<String>,
) -> bool {
    if enabled.contains(key) {
        return true;
    }
    match kind {
        PackageKind::Skill => {
            let name = remote.name.trim();
            !name.is_empty() && enabled.contains(name)
        }
        PackageKind::Plugin => false,
    }
}

fn dir_hash(kind: PackageKind, dir: &Path) -> Result<String> {
    match kind {
        PackageKind::Skill => provenance::skill_dir_hash(crate::env::process_io().as_ref(), dir),
        PackageKind::Plugin => plugin_dir_hash(dir),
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
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ManifestEntry {
    remote_hash: String,
    local_hash: String,
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn read_manifest(root: &Path) -> HashMap<String, ManifestEntry> {
    let mut out = HashMap::new();
    let Ok(raw) = fs::read_to_string(root.join(ORG_MANIFEST)) else {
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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn write_manifest(root: &Path, entries: &HashMap<String, ManifestEntry>) -> Result<()> {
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
    fs::write(&tmp, body.as_bytes())?;
    fs::rename(&tmp, &path)?;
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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// 纯计算：对比本地目录与远端清单，决定要下载/删除什么。不碰网络。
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
    let manifest = read_manifest(root);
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

        if !dir.is_dir() {
            // 平台包按需下发：只有已启用的包才下载，其余留元数据等员工启用。
            if !is_enabled(kind, skill, &key, enabled) {
                out.deferred.push(skill.clone());
                continue;
            }
            out.download.push(skill.clone());
            continue;
        }

        if !is_enabled(kind, skill, &key, enabled) {
            // 已下载但未启用：留在缓存里不动（历史包不主动删），也不刷新版本。
            continue;
        }

        let Some(entry) = entry else {
            // 目录在、但没有下发记录：不是我们装的，不碰。
            out.blocked
                .push((key, "目录已存在且无下发记录".to_string()));
            continue;
        };

        let current = dir_hash(kind, &dir).ok();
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

    if root.is_dir() {
        for entry in fs::read_dir(root).with_context(|| format!("读取 {}", root.display()))? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || remote.contains(name) {
                continue;
            }
            let unmodified = manifest
                .get(name)
                .and_then(|e| dir_hash(kind, &path).ok().map(|c| c == e.local_hash))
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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// 把计划落到磁盘。`packages` 里是要下载的包的字节（key = 安装目录名）。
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

    let mut manifest = read_manifest(root);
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
                super::runtime_dirs::with_preserved_skill_runtime_dirs(&target, || {
                    external::import_skill_zip_into(root, bytes).and_then(|(dir_name, path)| {
                        if dir_name == key {
                            return Ok(path);
                        }
                        // zip 里的技能名与资源 slug 可能不同（中文名 vs 英文 slug），
                        // 目录统一按 slug 命名，避免两套名字并存。
                        if target.exists() {
                            fs::remove_dir_all(&target)?;
                        }
                        fs::rename(&path, &target).with_context(|| {
                            format!("重命名 {} -> {}", path.display(), target.display())
                        })?;
                        Ok(target.clone())
                    })
                })
            }
            PackageKind::Plugin => crate::plugins::importer::import_plugin_zip(bytes, root)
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
            let local_hash = dir_hash(kind, &target)?;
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
        if let Err(err) = fs::remove_dir_all(&dir) {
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
        write_manifest(root, &manifest)?;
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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn write_policy(root: &Path, default_on: Vec<String>) -> Result<()> {
    let path = root.join(POLICY_FILE);
    let body = serde_json::to_vec_pretty(&Policy { default_on })?;
    let tmp = root.join(format!("{POLICY_FILE}.part"));
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn read_policy(root: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(root.join(POLICY_FILE)) else {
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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn cached_default_on() -> Vec<String> {
    use std::sync::OnceLock;

    static CACHE: OnceLock<PolicyCache> = OnceLock::new();
    let Some(root) = policy_root_for_default_on() else {
        return Vec::new();
    };
    let path = root.join(POLICY_FILE);
    let Ok(meta) = fs::metadata(&path) else {
        return Vec::new();
    };
    let key = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());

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

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn write_catalog_cache(root: &Path, catalog: &Catalog) -> Result<()> {
    let path = root.join(CATALOG_CACHE);
    let body = serde_json::to_vec_pretty(catalog)?;
    let tmp = root.join(format!("{CATALOG_CACHE}.part"));
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// 宿主访问例外：组织技能/插件同步在 `host::skills_root()` 与 `host::plugins_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn read_catalog_cache_at(root: &Path) -> Vec<RemoteSkill> {
    let Ok(raw) = fs::read_to_string(root.join(CATALOG_CACHE)) else {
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

/// 目录缓存里的平台技能 id 集合（slug + `name`），用来区分「平台技能」与员工
/// 自己导入的技能：前者未启用就不进注册表，后者不受影响。
pub fn platform_skill_ids() -> HashSet<String> {
    let mut out = HashSet::new();
    for item in read_catalog_cache(PackageKind::Skill) {
        let slug = item.slug.trim();
        if !slug.is_empty() {
            out.insert(slug.to_string());
        }
        let name = item.name.trim();
        if !name.is_empty() {
            out.insert(name.to_string());
        }
    }
    out
}

/// 设置页「可启用」区的一条平台技能：目录缓存里有、本地还没下载。
///
/// `id` 与 [`crate::models::SkillDef::id`] 同口径（技能 `name`，缺失时退回 slug）：
/// 员工勾选后写进 `agentSkillOverrides`，由设置保存路径触发按需下载。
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
}

/// 目录条目在 UI 侧的启用键：技能用 `name`（注册表 `SkillDef.id` 口径），缺失时退回 slug。
///
/// 目录里两者都被 [`platform_skill_ids`] 认，写进设置后下载侧也能匹配。
fn available_key(item: &RemoteSkill) -> String {
    let name = item.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    item.slug.trim().to_string()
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
            AvailableOrgSkill {
                enabled: enabled.contains(&id) || enabled.contains(slug.as_str()),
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

/// 用户设置里各 agent 启用技能 id 的并集（`agentSkillOverrides`）。
///
/// 保留键（`_orgOptOut`）记录的是「显式关掉」，不是启用项，必须排除。
pub fn union_enabled_skill_ids(user: &crate::models::UserSettings) -> HashSet<String> {
    let mut out = HashSet::new();
    for (agent, ids) in &user.agent_skill_overrides {
        if agent == crate::agents::ORG_OPT_OUT_KEY {
            continue;
        }
        for id in ids {
            let id = id.trim();
            if !id.is_empty() {
                out.insert(id.to_string());
            }
        }
    }
    out
}

/// 指定用户的已启用技能 id 并集。没有用户 / 读不到设置 → 空集合
/// （平台技能默认不启用）。
pub fn enabled_skill_ids_for_user(session_user_id: &str) -> HashSet<String> {
    let uid = session_user_id.trim();
    if uid.is_empty() {
        return HashSet::new();
    }
    match crate::storage::load_user_settings_for(uid) {
        Ok(user) => union_enabled_skill_ids(&user),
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
    };
    let mut user = Catalog {
        catalog_hash: catalog.catalog_hash.clone(),
        skills: Vec::new(),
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
    write_catalog_cache(root, catalog)?;
    Ok(report)
}

fn api_base() -> String {
    crate::platform_endpoints::api_base()
}

fn absolute_url(url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("{}{}", api_base().trim_end_matches('/'), url)
    }
}

/// `GET {api_base}/auth/partner/{skills|plugins}`
pub async fn fetch_catalog(
    auth: &crate::platform_auth::PlatformAuthManager,
    kind: PackageKind,
) -> Result<Catalog> {
    let token = auth.ensure_access_token().await?;
    let url = format!(
        "{}/auth/partner/{}",
        api_base().trim_end_matches('/'),
        kind.segment()
    );
    let resp = reqwest::Client::new()
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .context("拉取下发目录失败")?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(anyhow!("platform_token_expired"));
    }
    if !resp.status().is_success() {
        return Err(anyhow!("拉取下发目录失败：HTTP {}", resp.status()));
    }
    resp.json::<Catalog>().await.context("解析下发目录失败")
}

async fn download_package(
    auth: &crate::platform_auth::PlatformAuthManager,
    url: &str,
) -> Result<Vec<u8>> {
    let token = auth.ensure_access_token().await?;
    let resp = reqwest::Client::new()
        .get(absolute_url(url))
        .bearer_auth(token)
        .send()
        .await
        .context("下载技能包失败")?;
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

        // Merged default_on (both libraries) lives on the org cache so
        // `is_default_on` keeps a single host-readable policy file.
        let default_on: Vec<String> = catalog
            .skills
            .iter()
            .filter(|item| item.is_default_on())
            .filter_map(|item| install_key(kind, item).ok())
            .collect();
        write_policy(&org_root, default_on)?;
        let user_default_on: Vec<String> = user_catalog
            .skills
            .iter()
            .filter(|item| item.is_default_on())
            .filter_map(|item| install_key(kind, item).ok())
            .collect();
        write_policy(&user_root, user_default_on)?;

        merge_sync_reports(org_report, user_report)
    } else {
        let root = kind.cache_root()?;
        sync_root(auth, kind, &root, &catalog, enabled).await?
    };

    log::info!(
        "org {} sync: cache updated (+{} -{} deferred {})",
        kind.segment(),
        report.installed.len(),
        report.removed.len(),
        report.deferred.len()
    );

    Ok(report)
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

/// 启用一个企业包：从**目录缓存**取元数据 → 下载 → 落到共享缓存 → 物化到该用户树。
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

    let mut packages = HashMap::new();
    packages.insert(item.slug.clone(), download_package(auth, &item.url).await?);

    // 只装这一个，不再过策略（员工是主动点的）。
    let plan = SyncPlan {
        download: vec![item.clone()],
        ..Default::default()
    };
    let report = apply(&root, kind, &plan, &packages)?;
    if let Some(uid) = session_user_id.map(str::trim).filter(|uid| !uid.is_empty()) {
        if kind == PackageKind::Skill && item.is_user_library() {
            if let Err(err) = materialize_user_dist_for_user(uid) {
                log::warn!(
                    "user-dist materialize after install failed user={}: {err:#}",
                    crate::user_key::user_key(uid)
                );
            }
        } else if let Err(err) = materialize_org_for_user(uid, kind) {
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
// 宿主访问例外：删的是 `host::app_data()` 下的下发缓存与 `host::user_home` 下的用户树。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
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

    let mut cache_roots = vec![kind.cache_root()?];
    if kind == PackageKind::Skill {
        cache_roots.push(user_skills_dist_cache_dir()?);
    }
    for root in &cache_roots {
        removed |= remove_package_dir(&root.join(key))?;
    }

    let uid = session_user_id.trim();
    if !uid.is_empty() {
        if let Ok(user_root) = user_org_bucket(uid, kind) {
            removed |= remove_package_dir(&user_root.join(key))?;
        }
        let user_library = item.as_ref().is_some_and(|item| item.is_user_library());
        if kind == PackageKind::Skill && user_library {
            if let Ok(user_root) = user_skills_bucket(uid) {
                removed |= remove_package_dir(&user_root.join(key))?;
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

// 宿主访问例外：删的是下发缓存与用户树里的包目录（`host::app_data()` / `host::user_home`）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn remove_package_dir(dir: &Path) -> Result<bool> {
    if !dir.is_dir() {
        return Ok(false);
    }
    fs::remove_dir_all(dir).with_context(|| format!("删除 {}", dir.display()))?;
    Ok(true)
}

/// 从台账里删掉一条（卸载 / 测试清理用）。目录本身由调用方删除。
pub fn forget_package(kind: PackageKind, key: &str) -> Result<()> {
    let mut roots = vec![kind.cache_root()?];
    if kind == PackageKind::Skill {
        roots.push(user_skills_dist_cache_dir()?);
    }
    for root in roots {
        let mut manifest = read_manifest(&root);
        if manifest.remove(key).is_some() {
            write_manifest(&root, &manifest)?;
        }
    }
    Ok(())
}

/// 后台同步用的「已启用集合」。
///
/// 技能 = 该平台用户所有 agent 的启用技能并集（`agentSkillOverrides`）；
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

/// 启动后台同步：首次延迟 15s（别和登录/启动抢资源），之后每 6 小时一次。
///
/// 循环只更新共享缓存与目录（`write_catalog_cache`），**不写任何用户树**：
/// 物化由「启用动作」与「建环境」（`SessionEnv::open_local*`）负责。
pub fn start_background_loop(state: std::sync::Arc<crate::chat_service::AppState>) {
    if !crate::platform_endpoints::control_plane_bound() {
        log::debug!("org skills: control plane not bound, skip sync loop");
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            let mut skills_changed = false;
            let mut plugins_changed = false;
            let mut failed = false;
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
                    Err(err) => {
                        failed = true;
                        log::warn!("org {} sync failed: {err:#}", kind.segment());
                    }
                }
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
                    Err(err) => log::warn!(
                        "org sync: bind user env before reload failed: {err:#}"
                    ),
                }
            }
            // 失败（常见：还没登录）就快点重试，否则「先启动后登录」的用户要等 6 小时。
            let next = if failed {
                Duration::from_secs(120)
            } else {
                Duration::from_secs(6 * 3600)
            };
            tokio::time::sleep(next).await;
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
    fs::create_dir_all(&path).expect("temp root");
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
    }
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    fn catalog_with(skills: Vec<RemoteSkill>) -> Catalog {
        Catalog {
            skills,
            catalog_hash: "c".into(),
        }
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

        let manifest = read_manifest(&root);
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
        let entry = read_manifest(&root).remove("travel").expect("entry");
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
        assert!(read_manifest(&root).get("travel").is_none());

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
        assert!(read_manifest(&root).get("com.example.demo").is_some());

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
    fn enabled_set_ignores_org_opt_out_key() {
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_overrides
            .insert("general".to_string(), vec!["travel".to_string()]);
        user.agent_skill_overrides.insert(
            "coder".to_string(),
            vec!["expense".to_string(), "travel".to_string()],
        );
        // 保留键记的是「显式关掉」，不能算启用。
        user.agent_skill_overrides.insert(
            crate::agents::ORG_OPT_OUT_KEY.to_string(),
            vec!["old-skill".to_string()],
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
            read_manifest(&cache).get("travel").is_none(),
            "台账也要清掉"
        );

        // 再禁用一次是幂等的（目录已经不在）。
        assert!(!disable_package(PackageKind::Skill, "travel", "u-disable").unwrap());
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

        let enabled: HashSet<String> = ["Travel Reimburse".to_string()].into_iter().collect();
        let list = available_from_catalog(read_catalog_cache_at(&root), &HashSet::new(), &enabled);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "Travel Reimburse");
        assert_eq!(list[0].slug, "travel");
        assert_eq!(list[0].description, "差旅费报销");
        assert_eq!(list[0].size_bytes, 2048);
        assert!(list[0].enabled, "按 name 命中的启用项也要认");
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

        let n = materialize_org_for_user("u-org-mat", PackageKind::Skill).unwrap();
        // Symlink may already exist from ensure_user_layout (0) or be created here (1).
        assert!(n <= 1, "unexpected materialize count {n}");
        let user_root = user_org_bucket("u-org-mat", PackageKind::Skill).unwrap();
        assert!(
            crate::skills::shared_link::is_symlink_to(&user_root, &cache),
            "org bucket should symlink to shared cache"
        );
        assert!(user_root.join("travel").join("SKILL.md").is_file());
        assert_eq!(read_policy(&user_root), vec!["travel".to_string()]);
        assert!(external::is_org_skills_path(&user_root.join("travel")));

        // Second pass: symlink already correct → no refresh.
        let n2 = materialize_org_for_user("u-org-mat", PackageKind::Skill).unwrap();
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

        let n = materialize_user_dist_for_user("u-user-mat").unwrap();
        assert_eq!(n, 1);
        let user_root = user_skills_bucket("u-user-mat").unwrap();
        assert!(user_root.join("notes").join("SKILL.md").is_file());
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
        // 运行时的启用集合（agentSkillOverrides）也是空的 → 不注入 <available_skills>。
        let ids: Vec<String> = enabled_skill_ids_for_user(uid).into_iter().collect();
        assert!(ids.is_empty());
        let (prompts, _tools) = registry.progressive_context(env.as_ref(), &ids);
        assert!(prompts.is_empty(), "没有启用项就不注入 <available_skills>");

        // 员工勾选后（写进 agentSkillOverrides）才进注册表。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_overrides
            .insert("general".to_string(), vec!["travel".to_string()]);
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        registry.reload_meta_for(uid, env.as_ref()).expect("reload2");
        assert!(registry.get("travel").is_some(), "启用后应进注册表");
        let mut ids: Vec<String> = enabled_skill_ids_for_user(uid).into_iter().collect();
        ids.sort();
        assert_eq!(ids, vec!["travel".to_string()]);
        let (prompts, _tools) = registry.progressive_context(env.as_ref(), &ids);
        assert!(
            prompts.iter().any(|block| block.contains("<name>travel</name>")),
            "启用后应注入 <available_skills>"
        );
    }
}
