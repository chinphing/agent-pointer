use crate::models::{SkillDef, SkillImportResult};
use crate::storage;
use anyhow::{anyhow, Context, Result};
use serde::{de, Deserialize, Deserializer};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

const MAX_ZIP_SIZE: usize = 20 * 1024 * 1024;
const MAX_ENTRY_SIZE: u64 = 5 * 1024 * 1024;
const LEGACY_SKILLS_DIR: &str = "skills";
/// 个人技能桶：`{pointer_home}/skills/user`（发现、导入、保洁共用这一个根）。
const USER_SKILLS_BUCKET: &str = "user";
const AGENTS_SKILLS_DIR: &str = ".agents/skills";
/// Control-plane download cache for org skills (`{app_data}/org-skills/`).
/// Sandbox overlays this onto `{home}/.pointer/skills/org`; settings LocalEnv
/// falls back here when the session org bucket is empty (Docker skip-copy).
const ORG_SKILLS_CACHE_DIR: &str = "org-skills";

#[derive(Debug, Deserialize)]
struct SkillManifest {
    name: String,
    /// 技能稳定 id（slug）。只认 `slug`，不做别名；缺省时 `SkillDef.id` 取安装
    /// 目录名，最后才退回 `name`。展示名与 id 分开（见 `display_name`）。
    #[serde(default)]
    slug: String,
    /// 平台技能包可选的中文展示名，只认 `display_name`；`displayName` / `display-name`
    /// 等写法按未知字段忽略（展示名与 id 分开）。
    #[serde(default, rename = "display_name")]
    display_name: String,
    description: String,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    compatibility: Option<String>,
    /// Codex / Claude Code / Agent Zero often use `allowed_tools`; Cursor uses `allowed-tools`.
    #[serde(
        default,
        rename = "allowed-tools",
        alias = "allowed_tools",
        deserialize_with = "deserialize_allowed_tools"
    )]
    allowed_tools: Vec<String>,
    /// Top-level `tags` (Agent Zero / Claude); also accepts `metadata.tags`.
    #[serde(default)]
    tags: Vec<String>,
    /// 技能分类：顶层 `category`（单值）与 `categories`（字符串或数组）。
    /// 值保持原文（如 `productivity`、`工具>信息查询`），规范化交给前端。
    #[serde(default, deserialize_with = "deserialize_string_or_seq")]
    category: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_string_or_seq")]
    categories: Vec<String>,
    /// `disable-model-invocation` / `disable_model_invocation`（默认 false）。
    #[serde(
        default,
        rename = "disable-model-invocation",
        alias = "disable_model_invocation",
        alias = "disableModelInvocation"
    )]
    disable_model_invocation: bool,
    /// `user-invocable` / `user_invocable`（默认 true）。
    #[serde(
        default = "default_true",
        rename = "user-invocable",
        alias = "user_invocable",
        alias = "userInvocable"
    )]
    user_invocable: bool,
    /// `requires: { env: [NAME, ...] }`（也接受 `requires.env` 的扁平写法）。
    #[serde(default)]
    requires: serde_json::Value,
    /// `primaryEnv` / `primary_env`（也接受 `primary-env`）。
    #[serde(
        default,
        rename = "primaryEnv",
        alias = "primary_env",
        alias = "primary-env"
    )]
    primary_env: Option<String>,
    #[serde(default)]
    metadata: serde_json::Value,
    #[serde(skip)]
    body: String,
}

fn default_true() -> bool {
    true
}

/// 从 `requires`（或 `metadata.requires`）里提取 `env` 字符串数组。
fn extract_requires_env(manifest: &SkillManifest) -> Vec<String> {
    fn env_from(value: &serde_json::Value) -> Vec<String> {
        value
            .get("env")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
    let mut env = env_from(&manifest.requires);
    if env.is_empty() {
        if let Some(meta) = manifest.metadata.get("requires") {
            env = env_from(meta);
        }
    }
    let mut seen = HashSet::new();
    env.retain(|name| seen.insert(name.clone()));
    env
}

fn extract_primary_env(manifest: &SkillManifest) -> Option<String> {
    manifest
        .primary_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            manifest
                .metadata
                .get("primaryEnv")
                .or_else(|| manifest.metadata.get("primary_env"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

/// `category` / `categories`：YAML 里可能是字符串（单值）也可能是字符串数组。
fn deserialize_string_or_seq<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_yaml::Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    Ok(match value {
        serde_yaml::Value::String(s) => vec![s],
        serde_yaml::Value::Sequence(items) => items
            .into_iter()
            .filter_map(|item| match item {
                serde_yaml::Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
}

/// 技能分类：顶层 `category` / `categories` + `metadata.category` / `metadata.categories`，
/// 去空、去重（保序）。值保持原文，规范化交给前端。
fn extract_categories(manifest: &SkillManifest) -> Vec<String> {
    fn push(out: &mut Vec<String>, raw: &str) {
        let value = raw.trim();
        if !value.is_empty() && !out.iter().any(|existing| existing == value) {
            out.push(value.to_string());
        }
    }

    let mut out: Vec<String> = Vec::new();
    for item in manifest.category.iter().chain(manifest.categories.iter()) {
        push(&mut out, item);
    }
    for key in ["category", "categories"] {
        let Some(meta) = manifest.metadata.get(key) else {
            continue;
        };
        match meta {
            // metadata 来自 YAML，字符串既可能是单个分类，也可能是 JSON 数组字符串。
            serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(s) {
                Ok(serde_json::Value::Array(items)) => {
                    for item in &items {
                        if let Some(text) = item.as_str() {
                            push(&mut out, text);
                        }
                    }
                }
                _ => push(&mut out, s),
            },
            serde_json::Value::Array(items) => {
                for item in items {
                    if let Some(text) = item.as_str() {
                        push(&mut out, text);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Pointer home (`~/.pointer`), shared across app installs.
/// 统一走 [`crate::storage::pointer_home_dir`]，那里才认 `POINTER_HOME`。
pub fn pointer_home_dir() -> Result<PathBuf> {
    crate::storage::pointer_home_dir()
}

/// 技能桶根（`~/.pointer/skills`，三桶 `user` / `org` / `system` 的父目录）——
/// **只算路径**。
///
/// `POINTER_SKILLS_DIR` 可显式覆盖（测试隔离 / 平台发布目录）。
///
/// 纯路径：不建目录，也不碰 `process_io()` / `host_env()` / `current_env()`。
/// 名字叫「路径」的函数一旦顺手建目录，任何只想算路径的地方都被迫触发 IO 与
/// 环境构造——同线程对 `host_env()` 的 `OnceLock` 二次 `get_or_init` 会挂死。
/// 需要「一个可用的目录」的调用方显式走 [`ensure_pointer_skills_dir`]。
pub fn pointer_skills_dir() -> Result<PathBuf> {
    if let Ok(raw) = std::env::var("POINTER_SKILLS_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    // `pointer_home_dir()` 会建 `~/.pointer`；这里连那个副作用也不要。
    crate::storage::pointer_home_dir_no_create()
        .map(|home| home.join("skills"))
        .ok_or_else(|| anyhow!("无法解析用户主目录"))
}

/// [`pointer_skills_dir`] 的「确保存在」版本：算路径，再用调用方的 IO 建出来。
///
/// 返回**用户技能库** `{pointer_home}/skills/user`——发现链、导入、保洁读写的
/// 都是这一份，宿主侧与会话侧只差 `{home}` 不同。
///
/// `env` 决定在哪个文件系统上建（宿主传 `process_io()`，容器传会话环境）。
/// 建目录是调用方的动作，不是路径函数的行为。
pub fn ensure_pointer_skills_dir(env: &dyn crate::env::Environment) -> Result<PathBuf> {
    let dir = pointer_skills_dir()?.join(USER_SKILLS_BUCKET);
    env.create_dir_all(&dir)?;
    Ok(dir)
}

/// 桌面壳启动：在真实家目录下建技能三桶。
///
/// ```text
/// {pointer_home}/skills/
/// ├── user/                          实体目录（个人技能库）
/// ├── system -> {app_data}/skills    整目录链接（随包系统技能）
/// └── org    -> {app_data}/org-skills 整目录链接（企业技能缓存）
/// ```
///
/// 与 web local / 容器的路径字符串一致，只是 `{home}` 各自解析。
///
/// 三端同一形态：Windows 上链接是**目录联接（junction）**，普通账号也能建，与
/// macOS / Linux 的整目录软链等价（见 [`crate::skills::shared_link`]）。
///
/// 幂等：桶已就位时不重建；只在桌面壳启动调用一次——服务端入口仍走
/// [`crate::user_data_paths::ensure_user_layout`]（它按用户档位选软链 / 挂载点）。
/// 建链失败（无权限 / 跨卷 / 目标不是本地绝对路径）按既有兜底降级：`system`
/// 复制共享内容，`org` 留空目录，只打 warn。
pub fn ensure_host_skill_buckets() -> Result<()> {
    let base = pointer_skills_dir()?;
    let io = crate::env::process_io();
    log::info!("desktop skills: ensuring buckets under {}", base.display());
    io.create_dir_all(&base.join(USER_SKILLS_BUCKET))?;
    log::info!(
        "desktop skills: user bucket ready ({})",
        base.join(USER_SKILLS_BUCKET).display()
    );
    ensure_host_bucket_link(&base.join("system"), system_skills_dir(), "system", true)?;
    ensure_host_bucket_link(&base.join("org"), org_skills_cache_dir(), "org", false)?;
    log::info!("desktop skills: buckets ready");
    Ok(())
}

/// 桌面三桶的共享桶：先试整目录链接（Windows 是 junction，其它平台软链），失败
/// 降级为实体目录（`copy_shared` 决定是否复制共享内容）。
fn ensure_host_bucket_link(
    bucket: &Path,
    shared: Result<PathBuf>,
    label: &str,
    copy_shared: bool,
) -> Result<()> {
    let shared = shared?;
    // 现场排查用：Win7 上崩在桶这一段时，最后一条日志就是定位点。
    log::info!(
        "desktop skills: {label} bucket {} ← shared {}",
        bucket.display(),
        shared.display()
    );
    let result = match crate::skills::shared_link::ensure_shared_bucket_link(bucket, &shared) {
        Ok(_) => Ok(()),
        Err(err) => {
            log::warn!(
                "desktop skills: {label} bucket link failed ({err:#}); falling back to a real directory"
            );
            let io = crate::env::process_io();
            io.create_dir_all(bucket)?;
            if copy_shared {
                copy_missing_skill_dirs(&shared, bucket);
            }
            Ok(())
        }
    };
    match &result {
        Ok(()) => log::info!("desktop skills: {label} bucket ready"),
        Err(err) => log::warn!("desktop skills: {label} bucket failed ({err:#})"),
    }
    result
}

/// 软链不可用时的兜底：把共享树里**缺的**技能目录复制进桶（已存在的名字不动）。
fn copy_missing_skill_dirs(shared: &Path, bucket: &Path) {
    let io = crate::env::process_io();
    let Ok(entries) = io.list_dir(shared) else {
        log::warn!(
            "desktop skills: cannot list shared tree {} for copy fallback",
            shared.display()
        );
        return;
    };
    for entry in entries {
        if !entry.is_dir || is_ignored_skill_dir(Some(std::ffi::OsStr::new(&entry.name))) {
            continue;
        }
        let target = bucket.join(&entry.name);
        if io.exists(&target) {
            continue;
        }
        if let Err(err) = copy_dir_all(&entry.path, &target) {
            log::warn!("desktop skills: copy {} failed ({err:#})", entry.name);
        }
    }
}

/// System bundled skills (`{data_dir}/PointerApp/skills/`), immutable via manifest.
pub fn system_skills_dir() -> Result<PathBuf> {
    let dir = storage::app_data_dir()?.join(LEGACY_SKILLS_DIR);
    // 宿主路径 IO 就是 `host_env()`：它只算路径、不读设置，所以在用户布局
    // （`ensure_user_layout` → 本函数建系统技能桶软链）里调用既不会绕回设置，
    // 也不会造成同线程 `OnceLock` 二次初始化。
    let io = crate::env::host_env();
    io.create_dir_all(&dir)?;
    migrate_system_skills_layout_if_needed(io.as_ref())?;
    Ok(dir)
}

/// User-managed imports: `{home}/.pointer/skills/user`.
///
/// 宿主侧（桌面 / 测试）与有会话环境的一侧解析到**同一个桶**，只是 `{home}` 不同：
/// 宿主侧走 [`pointer_skills_dir`]（认 `POINTER_HOME`），会话侧走
/// `env.home_root()`（用户树或容器 `/home/pointer`）。目录要存在。
pub fn skills_dir(env: &dyn crate::env::Environment) -> Result<PathBuf> {
    if let Some(base) = session_skills_dir(env) {
        let dir = base.join(USER_SKILLS_BUCKET);
        // guest 路径：容器档位下只有会话环境能建这个目录。
        env.create_dir_all(&dir)?;
        return Ok(dir);
    }
    // home 解析不出来（极端环境）：退回指针家目录口径，同样是 `.../skills/user`。
    ensure_pointer_skills_dir(crate::env::process_io().as_ref())
}

/// Control-plane org-skill download cache (`{app_data}/org-skills/`).
///
/// Session discovery uses [`session_org_skills_dir`] / `skill_roots` under the
/// user home tree. Curator archives only `skills/user`, not this cache and not
/// the per-user `skills/org` copy.
pub fn org_skills_cache_dir() -> Result<PathBuf> {
    let dir = storage::app_data_dir()?.join(ORG_SKILLS_CACHE_DIR);
    // 同 `system_skills_dir`：`ensure_user_layout` 建组织技能桶软链时会走到这里，
    // 所以只能用不读设置的宿主 IO（`host_env()` 只算路径）。
    crate::env::host_env().create_dir_all(&dir)?;
    Ok(dir)
}

/// Backward-compatible alias for [`org_skills_cache_dir`].
pub fn org_skills_dir() -> Result<PathBuf> {
    org_skills_cache_dir()
}

/// Bound-session org skills bucket: `{home_root}/.pointer/skills/org`.
pub fn session_org_skills_dir(env: &dyn crate::env::Environment) -> Option<PathBuf> {
    let base = session_skills_dir(env)?;
    Some(base.join("org"))
}

/// True when `path` is under the session (or host-layout) `skills/org` bucket,
/// or the legacy shared cache (for transition).
pub fn is_org_skills_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/");
    if norm.contains("/.pointer/skills/org/") || norm.ends_with("/.pointer/skills/org") {
        return true;
    }
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.windows(3).any(|w| w == [".pointer", "skills", "org"]) {
        return true;
    }
    org_skills_cache_dir()
        .ok()
        .is_some_and(|root| is_under(path, &root))
}

/// True when `path` is under a user-home `skills/system` bucket or the install tree.
pub fn is_system_skills_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/");
    if norm.contains("/.pointer/skills/system/") || norm.ends_with("/.pointer/skills/system") {
        return true;
    }
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.windows(3).any(|w| w == [".pointer", "skills", "system"]) {
        return true;
    }
    system_skills_dir()
        .ok()
        .is_some_and(|root| is_under(path, &root))
}

/// `path` 是否位于 `root` 之下（双方都做 canonicalize，容忍符号链接与相对路径）。
///
/// 两侧都是宿主路径（app data 下的共享技能桶 / 安装目录），所以走宿主环境。
pub fn is_under(path: &Path, root: &Path) -> bool {
    let io = crate::env::process_io();
    let root = io.canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon = io
        .canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf());
    canon.starts_with(&root)
}

/// Inject skill library roots into a terminal child env map.
///
/// `SKILL_DIR` → `{home}/.pointer/skills/org` (enterprise shared library)
/// `SKILL_USER_DIR` → `{home}/.pointer/skills/user` (writable personal library)
///
/// 宿主侧（桌面 / 测试）与有会话环境的一侧走同一个解析：`{home}` 分别是
/// 指针家目录 / 用户树（容器 `/home/pointer`），路径字符串一致。
pub fn apply_skill_dir_env(env: &mut HashMap<String, String>, io: &dyn crate::env::Environment) {
    let Some(base) = session_skills_dir(io) else {
        // home 解析不出来：不塞一个假的技能路径（旧行为也会在同一个地方失败）。
        return;
    };
    let org = base.join("org");
    let user = base.join(USER_SKILLS_BUCKET);
    if let Err(err) = io.create_dir_all(&org) {
        log::debug!(
            "apply_skill_dir_env: ensure org dir {}: {err:#}",
            org.display()
        );
    }
    if let Err(err) = io.create_dir_all(&user) {
        log::debug!(
            "apply_skill_dir_env: ensure user dir {}: {err:#}",
            user.display()
        );
    }
    let org_path = org.to_string_lossy();
    let user_path = user.to_string_lossy();
    if !org_path.is_empty() {
        env.insert("SKILL_DIR".into(), org_path.into_owned());
    }
    if !user_path.is_empty() {
        env.insert("SKILL_USER_DIR".into(), user_path.into_owned());
    }
}

/// Point Python bytecode away from read-only skill overlays (`system` / `org`).
///
/// Without this, CPython tries to write `__pycache__` next to `.py` on :ro mounts
/// and silently skips the cache. Every tier uses `{home}/.cache/pycache`:
/// bound sessions resolve `{home}` to the user tree (or container `/home/pointer`),
/// the desktop passthrough environment to the real home directory. The desktop
/// case matters because `local` has no read-only mounts left — without the
/// variable, scripts run from the shared skill tree drop `__pycache__` there.
pub fn apply_python_cache_env(
    env: &mut HashMap<String, String>,
    session: &dyn crate::env::Environment,
) {
    let home = session.home_root();
    if home.as_os_str().is_empty() {
        // 没有家目录就无从推断缓存位置：宁可不设，也不生成相对路径。
        return;
    }
    let prefix = home.join(".cache").join("pycache");
    if let Err(err) = session.create_dir_all(&prefix) {
        // 不回落宿主：容器档位下 `prefix` 是 guest 路径，宿主上建出来的是无关目录。
        log::debug!(
            "apply_python_cache_env: session mkdir {}: {err:#}",
            prefix.display()
        );
    }
    env.insert(
        "PYTHONPYCACHEPREFIX".into(),
        prefix.to_string_lossy().into_owned(),
    );
}

/// 技能桶根（`{home}/.pointer/skills`），宿主侧与会话侧都解析。
///
/// 宿主侧（整机直通环境）没有会话树：它的 home 就是**指针家目录**，走
/// [`pointer_skills_dir`] 才认 `POINTER_HOME`（测试隔离 / 便携安装）；直接取
/// `env.home_root()` 会绕过那层覆盖。会话侧取 `env.home_root()`（用户树或容器
/// `/home/pointer`）。两条路径在真实桌面 / 容器里指向同一个字符串。
fn session_skills_dir(env: &dyn crate::env::Environment) -> Option<PathBuf> {
    if env.path_map().is_host_passthrough() {
        return pointer_skills_dir().ok();
    }
    let dir = env.home_root().join(".pointer").join("skills");
    if dir.as_os_str().is_empty() {
        None
    } else {
        Some(dir)
    }
}

/// Codex / Agent standard user skill library (`~/.agents/skills`).
pub fn home_agents_skills_dir() -> Option<PathBuf> {
    let home = crate::env::process_io().home_root().to_path_buf();
    if home.as_os_str().is_empty() {
        return None;
    }
    Some(agents_skills_dir_under(&home))
}

/// `~/.agents/skills` for an explicit home. Pure — no env read, so callers that
/// already know the home (tests, multi-tenant hosts) need no process state.
pub fn agents_skills_dir_under(home: &Path) -> PathBuf {
    home.join(AGENTS_SKILLS_DIR)
}

/// True when `path` is under `~/.agents/skills`.
///
/// 两侧都是宿主路径（进程 home 下的兼容技能源），所以走宿主环境。
pub fn is_agents_skills_path(path: &Path) -> bool {
    let Some(root) = home_agents_skills_dir() else {
        return false;
    };
    let io = crate::env::process_io();
    let root = io.canonicalize(&root).unwrap_or(root);
    let canon = io
        .canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf());
    canon.starts_with(&root)
}

fn migrate_system_skills_layout_if_needed(io: &dyn crate::env::Environment) -> Result<()> {
    let marker = storage::app_data_dir()?.join(".skills_system_layout_v2");
    if io.exists(&marker) {
        return Ok(());
    }
    let system = storage::app_data_dir()?.join(LEGACY_SKILLS_DIR);
    if io.metadata(&system).map(|meta| meta.is_dir).unwrap_or(false) {
        for entry in io.list_dir(&system)? {
            if !entry.is_dir || is_ignored_skill_dir(Some(std::ffi::OsStr::new(&entry.name))) {
                continue;
            }
            let path = entry.path;
            let name = entry.name.as_str();
            // 随包系统技能在宿主 app data 下：按宿主口径算哈希，与会话无关。
            if let Ok(hash) = super::provenance::skill_dir_hash(io, &path) {
                let _ =
                    super::provenance::upsert_bundled_manifest_entry_in(io, &system, name, &hash);
            }
        }
    }
    io.write_file(&marker, b"")?;
    Ok(())
}

pub fn is_skill_manifest_path(path: &str) -> bool {
    is_manifest_path(path)
}

fn is_manifest_basename(name: &str) -> bool {
    name.eq_ignore_ascii_case("SKILL.md") || name.eq_ignore_ascii_case("skill.md")
}

/// Copy bundled skill directories into `{data_dir}/skills/` with `.bundled_manifest`.
///
/// 源（安装目录 / 随包 `skills/`）与目标（`{app_data}/skills`）都是宿主路径。
pub fn sync_bundled_skill_dirs(sources: &[PathBuf]) -> Result<Vec<String>> {
    let target_root = system_skills_dir()?;
    let mut installed = Vec::new();
    let mut seen = HashSet::new();

    for source_root in sources {
        let source_io = crate::env::process_io();
        if !source_io.exists(source_root) {
            continue;
        }
        for entry in source_io.list_dir(source_root)? {
            if !entry.is_dir || is_ignored_skill_dir(Some(std::ffi::OsStr::new(&entry.name))) {
                continue;
            }
            let name = entry.name.as_str();
            if !seen.insert(name.to_string()) {
                continue;
            }
            let source = entry.path;
            let target = target_root.join(name);
            let target_io = crate::env::io_for_path(&target)?;
            if target_io.exists(&target) {
                if let Ok(local_hash) = super::provenance::skill_dir_hash(target_io.as_ref(), &target) {
                    if let Some(origin) =
                        super::provenance::read_bundled_origin_hash(&target_root, name)
                    {
                        if origin != local_hash {
                            log::info!("bundled skill skipped (modified): {name}");
                            continue;
                        }
                        target_io.remove_dir_all(&target)?;
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            copy_dir_recursive(&source, &target)?;
            if let Ok(hash) = super::provenance::skill_dir_hash(target_io.as_ref(), &target) {
                super::provenance::upsert_bundled_manifest_entry(&target_root, name, &hash)?;
            }
            installed.push(name.to_string());
            log::info!("bundled skill installed: {name}");
        }
    }
    Ok(installed)
}

/// Deb / FHS install path for bundled skills (see `scripts/build-server-deb.mjs`).
pub const DEB_SHARE_SKILLS_DIR: &str = "/usr/share/pointer-server/skills";

/// Bundled skill source directories for pointer-server deploy.
///
/// Search order:
/// 1. `POINTER_SERVER_SKILLS_DIR`
/// 2. `{exe_dir}/skills` (zip layout)
/// 3. `{exe_dir}/../../skills` (cargo `target/*/pointer-server` → repo `skills/`)
/// 4. `{cwd}/skills`
/// 5. `/usr/share/pointer-server/skills` (Linux `.deb` layout)
///
/// 全部是宿主路径（安装目录 / 进程 cwd），走宿主环境。
pub fn resolve_deploy_bundled_skill_sources() -> Vec<PathBuf> {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    let io = crate::env::process_io();

    let mut push_dir = |path: PathBuf| {
        if io.metadata(&path).map(|meta| meta.is_dir).unwrap_or(false) {
            let key = io.canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.insert(key) {
                sources.push(path);
            }
        }
    };

    if let Ok(raw) = std::env::var("POINTER_SERVER_SKILLS_DIR") {
        push_dir(PathBuf::from(raw.trim()));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push_dir(parent.join("skills"));
            push_dir(parent.join("../../skills"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_dir(cwd.join("skills"));
    }
    // Linux deb: binary is `/usr/bin/pointer-server`, skills live under share/.
    push_dir(PathBuf::from(DEB_SHARE_SKILLS_DIR));

    sources
}

/// Sync default bundled skills into `{data_dir}/PointerApp/skills/` before registry load.
pub fn install_deploy_bundled_skills() -> Result<()> {
    let sources = resolve_deploy_bundled_skill_sources();
    if sources.is_empty() {
        log::warn!(
            "bundled skills: no source directory found (expected skills/ beside pointer-server)"
        );
        return Ok(());
    }
    let installed = sync_bundled_skill_dirs(&sources)?;
    if installed.is_empty() {
        log::info!(
            "bundled skills: all present under {}",
            system_skills_dir()?.display()
        );
    } else {
        log::info!("bundled skills: installed {:?}", installed);
    }
    Ok(())
}

/// 递归复制目录树（源与目标同一侧：随包技能同步都是宿主路径）。
fn copy_dir_recursive(source: &Path, target: &Path) -> Result<()> {
    let io = crate::env::io_for_path(target)?;
    io.create_dir_all(target)?;
    for entry in io.list_dir(source)? {
        let target_path = target.join(&entry.name);
        // 符号链接按目标类型处理（与 `Path::is_dir` / `Path::is_file` 一致）。
        let is_dir = io
            .metadata(&entry.path)
            .map(|meta| meta.is_dir)
            .unwrap_or(entry.is_dir);
        if is_dir {
            copy_dir_recursive(&entry.path, &target_path)?;
        } else {
            io.copy_file(&entry.path, &target_path)?;
        }
    }
    Ok(())
}

/// Scan the configured external skill roots (env-derived).
pub fn load_external_skills(env: &dyn crate::env::Environment) -> Result<Vec<SkillDef>> {
    load_external_skills_from(env, &skill_roots(env)?)
}

/// Scan an explicit list of roots, in order.
///
/// The env-derived roots live in [`load_external_skills`]; this half is pure, so
/// a caller (or a test) can point at any directory without touching process env.
pub fn load_external_skills_from(
    env: &dyn crate::env::Environment,
    roots: &[PathBuf],
) -> Result<Vec<SkillDef>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for root in roots {
        if !path_exists(env, root) {
            continue;
        }
        for path in list_child_paths(env, root)? {
            if !path_is_dir(env, &path) || is_ignored_skill_dir(path.file_name()) {
                continue;
            }
            match load_skill_from_dir(env, &path) {
                Ok(skill) => {
                    if seen.insert(skill.id.clone()) {
                        out.push(skill);
                    }
                }
                Err(err) => {
                    log::warn!(
                        "external skill load failed: {} ({err:#})",
                        path.display()
                    );
                }
            }
        }
    }

    Ok(out)
}

/// Import from a `.zip` file or a skill directory (single skill dir or parent of many).
pub fn import_skill_path(
    env: &dyn crate::env::Environment,
    source: &Path,
) -> Result<SkillImportResult> {
    import_skill_path_to(env, &skills_dir(env)?, source)
}

/// Same as [`import_skill_path`], into an explicit user-library root.
///
/// `root` 可能是 guest 侧用户技能库，也可能是宿主侧企业技能缓存；`source` 是用户给的
/// 路径（容器档位下是 guest 路径）。两侧各按路径侧选环境。
pub fn import_skill_path_to(
    env: &dyn crate::env::Environment,
    root: &Path,
    source: &Path,
) -> Result<SkillImportResult> {
    let source_io = crate::env::io_for_path(source)?;
    let meta = source_io
        .metadata(source)
        .map_err(|_| anyhow!("路径不存在: {}", source.display()))?;
    if meta.is_file {
        return import_skill_zip_file_to(root, source);
    }
    import_skill_dir_to(env, root, source)
}

fn normalize_zip_entry_path(name: &str) -> String {
    let mut s = name.replace('\\', "/");
    while s.starts_with("./") {
        s = s[2..].to_string();
    }
    while s.starts_with('/') {
        s = s[1..].to_string();
    }
    if s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s
}

fn zip_manifest_base(name: &str) -> PathBuf {
    let normalized = normalize_zip_entry_path(name);
    Path::new(&normalized)
        .parent()
        .map(|parent| PathBuf::from(normalize_zip_entry_path(&parent.to_string_lossy())))
        .unwrap_or_default()
}

fn zip_entry_relative_to_base(entry: &str, base: &Path) -> Option<PathBuf> {
    let entry_norm = normalize_zip_entry_path(entry);
    if entry_norm.is_empty() {
        return None;
    }
    let base_norm = normalize_zip_entry_path(&base.to_string_lossy());
    if base_norm.is_empty() {
        return Some(PathBuf::from(entry_norm));
    }
    if entry_norm == base_norm {
        return None;
    }
    let prefix = format!("{base_norm}/");
    if !entry_norm.starts_with(&prefix) {
        return None;
    }
    Some(PathBuf::from(&entry_norm[prefix.len()..]))
}

pub fn import_skill_zip(
    env: &dyn crate::env::Environment,
    bytes: &[u8],
) -> Result<SkillImportResult> {
    import_skill_zip_to(env, &skills_dir(env)?, bytes)
}

/// Same as [`import_skill_zip`], into an explicit user-library root.
pub fn import_skill_zip_to(
    env: &dyn crate::env::Environment,
    root: &Path,
    bytes: &[u8],
) -> Result<SkillImportResult> {
    if bytes.len() > MAX_ZIP_SIZE {
        return Err(anyhow!("Skills zip 文件过大，最大支持 20MB"));
    }

    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("无法读取 Skills zip 文件")?;
    let mut manifests = Vec::new();

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        // zip 9 起 name() 返回 Result<Cow<str>, ZipError>；名字读不出来的条目直接跳过
        let Ok(entry_name) = file.name() else {
            continue;
        };
        // 目录条目按名字尾部的 `/` 判定（`ZipFile::is_dir` 也是这个语义），
        // 不走 `Path::is_dir`：那问的是宿主文件系统。
        if entry_name.ends_with('/') || file.size() > MAX_ENTRY_SIZE {
            continue;
        }
        let name = normalize_zip_entry_path(&entry_name);
        if is_manifest_path(&name) {
            let mut raw = String::new();
            file.read_to_string(&mut raw)?;
            let manifest = parse_skill_md(&raw).with_context(|| format!("解析 {} 失败", name))?;
            let base = zip_manifest_base(&name);
            manifests.push((manifest, base));
        }
    }

    if manifests.is_empty() {
        return Err(anyhow!("zip 中未找到 SKILL.md 或 skill.md"));
    }

    // Re-import replaces the user-library copy (same as directory import).
    // Skipping "already loaded" ids used to swallow auto_enable: the tool
    // returned skipped-only, dispatch never wrote agentSkillState.
    let mut seen_in_zip = HashSet::new();
    let mut imported = Vec::new();
    let mut skipped = Vec::new();

    for (manifest, base) in manifests {
        if let Err(err) = validate_manifest(&manifest) {
            skipped.push(format!("{}: {err}", manifest.name));
            continue;
        }

        if base.file_name().and_then(|name| name.to_str()).is_none() {
            skipped.push(format!("{}: SKILL.md 必须位于 Skill 目录中", manifest.name));
            continue;
        }

        if !seen_in_zip.insert(manifest.name.clone()) {
            skipped.push(format!("{}: zip 中重复", manifest.name));
            continue;
        }

        let target = root.join(manifest.name.trim());
        let target_io = crate::env::io_for_path(&target)?;
        let extract_result = super::runtime_dirs::with_preserved_skill_runtime_dirs(
            target_io.as_ref(),
            &target,
            || {
            if target_io.exists(&target) {
                log::info!(
                    "skill_import: replacing existing user-library skill {}",
                    target.display()
                );
                target_io.remove_dir_all(&target)?;
            }
            target_io.create_dir_all(&target)?;
            extract_skill_dir(&mut archive, &base, &target, target_io.as_ref())?;
            Ok(())
        });
        match extract_result.and_then(|_| manifest_to_skill(env, manifest, &target)) {
            Ok(skill) => {
                super::provenance::mark_agent_created_at(root, &skill.id, Some("zip"));
                imported.push(skill);
            }
            Err(err) => {
                let _ = target_io.remove_dir_all(&target);
                skipped.push(err.to_string());
            }
        }
    }

    Ok(SkillImportResult { imported, skipped })
}

/// 把 zip 解到指定根目录（企业技能下发用），返回 `(目录名, 路径)`。
///
/// 与 [`import_skill_zip`] 的差别：不写用户库、不标记 agent 创建、不静默跳过。
/// 一个包只允许包含一个技能——多技能包在下发场景里语义不清，直接拒绝。
pub fn import_skill_zip_into(root: &Path, bytes: &[u8]) -> Result<(String, PathBuf)> {
    if bytes.len() > MAX_ZIP_SIZE {
        return Err(anyhow!("Skills zip 文件过大，最大支持 20MB"));
    }

    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("无法读取 Skills zip 文件")?;
    let mut manifests = Vec::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        // zip 9 起 name() 返回 Result<Cow<str>, ZipError>；名字读不出来的条目直接跳过
        let Ok(entry_name) = file.name() else {
            continue;
        };
        // 目录条目按名字尾部的 `/` 判定（`ZipFile::is_dir` 也是这个语义），
        // 不走 `Path::is_dir`：那问的是宿主文件系统。
        if entry_name.ends_with('/') || file.size() > MAX_ENTRY_SIZE {
            continue;
        }
        let name = normalize_zip_entry_path(&entry_name);
        if is_manifest_path(&name) {
            let mut raw = String::new();
            file.read_to_string(&mut raw)?;
            let manifest = parse_skill_md(&raw).with_context(|| format!("解析 {name} 失败"))?;
            let base = zip_manifest_base(&name);
            manifests.push((manifest, base));
        }
    }
    if manifests.is_empty() {
        return Err(anyhow!("zip 中未找到 SKILL.md 或 skill.md"));
    }
    if manifests.len() > 1 {
        return Err(anyhow!(
            "技能包只能包含一个技能，实际发现 {} 个",
            manifests.len()
        ));
    }

    let (manifest, base) = manifests.pop().expect("checked non-empty");
    validate_manifest(&manifest)?;

    // 允许两种布局：`SKILL.md` 在根（base 为空）或 `xxx/SKILL.md`（base 为 xxx）。
    let dir_name = manifest.name.trim().to_string();
    let target = root.join(&dir_name);
    let target_io = crate::env::io_for_path(&target)?;
    super::runtime_dirs::with_preserved_skill_runtime_dirs(target_io.as_ref(), &target, || {
        if target_io.exists(&target) {
            target_io.remove_dir_all(&target)?;
        }
        target_io.create_dir_all(&target)?;
        extract_skill_dir(&mut archive, &base, &target, target_io.as_ref())?;
        Ok(())
    })?;
    Ok((dir_name, target))
}

fn import_skill_zip_file_to(root: &Path, path: &Path) -> Result<SkillImportResult> {
    if !is_zip_file(path) {
        return Err(anyhow!(
            "不支持的文件类型: {}（请提供 .zip 或技能目录）",
            path.display()
        ));
    }
    let bytes = crate::env::io_for_path(path)?
        .read_file(path)
        .with_context(|| format!("无法读取文件: {}", path.display()))?;
    let io = crate::env::io_for_path(root)?;
    import_skill_zip_to(io.as_ref(), root, &bytes)
}

fn import_skill_dir_to(
    env: &dyn crate::env::Environment,
    root: &Path,
    source: &Path,
) -> Result<SkillImportResult> {
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = HashSet::new();

    let source_io = crate::env::io_for_path(source)?;
    for skill_dir in discover_skill_dirs(env, source) {
        let key = source_io
            .canonicalize(&skill_dir)
            .unwrap_or_else(|_| skill_dir.clone())
            .to_string_lossy()
            .to_string();
        if !seen.insert(key) {
            continue;
        }
        match install_skill_dir_to(env, root, &skill_dir) {
            Ok(skill) => imported.push(skill),
            Err(err) => skipped.push(format!("{}: {err}", skill_dir.display())),
        }
    }

    if imported.is_empty() && skipped.is_empty() {
        return Err(anyhow!(
            "目录中未找到符合规范的 Skill（需含 SKILL.md 或 skill.md）"
        ));
    }
    Ok(SkillImportResult { imported, skipped })
}

/// 扫描导入源里的技能目录（`root` 是用户给的路径，容器档位下是 guest 路径）。
fn discover_skill_dirs(env: &dyn crate::env::Environment, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if manifest_path_in_dir(env, root).is_some() {
        out.push(root.to_path_buf());
        return out;
    }
    let Ok(io) = crate::env::io_for_path(root) else {
        log::warn!("skill import: no environment for {}", root.display());
        return out;
    };
    let opts = crate::env::WalkOptions::new(64)
        .with_hidden(true)
        .with_git_metadata(false);
    let entries = match io.walk(root, opts) {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!("skill import: walk {} failed: {error:#}", root.display());
            return out;
        }
    };
    for entry in entries {
        if entry.is_dir || !is_manifest_file(&entry.path) {
            continue;
        }
        if let Some(parent) = entry.path.parent() {
            out.push(parent.to_path_buf());
        }
    }
    out.sort_by_key(|p| p.components().count());
    out.dedup();
    out
}

pub fn discover_skill_dirs_in(env: &dyn crate::env::Environment, root: &Path) -> Vec<PathBuf> {
    discover_skill_dirs(env, root)
}

pub fn install_skill_dir(
    env: &dyn crate::env::Environment,
    source: &Path,
) -> Result<SkillDef> {
    install_skill_dir_internal(env, &skills_dir(env)?, source, None)
}

pub fn install_skill_dir_with_provenance(
    env: &dyn crate::env::Environment,
    source: &Path,
    imported_from: &str,
) -> Result<SkillDef> {
    install_skill_dir_internal(env, &skills_dir(env)?, source, Some(imported_from))
}

/// Install into an explicit user-library root (no env read).
pub fn install_skill_dir_to(
    env: &dyn crate::env::Environment,
    root: &Path,
    source: &Path,
) -> Result<SkillDef> {
    install_skill_dir_internal(env, root, source, None)
}

fn install_skill_dir_internal(
    env: &dyn crate::env::Environment,
    root: &Path,
    source: &Path,
    imported_from: Option<&str>,
) -> Result<SkillDef> {
    let preview = load_skill_from_dir(env, source)?;
    let target = root.join(&preview.id);
    let source_io = crate::env::io_for_path(source)?;
    let target_io = crate::env::io_for_path(&target)?;
    let source_canon = source_io
        .canonicalize(source)
        .unwrap_or_else(|_| source.to_path_buf());
    if target_io.exists(&target) {
        let target_canon = target_io
            .canonicalize(&target)
            .unwrap_or_else(|_| target.clone());
        if source_canon == target_canon {
            log::info!(
                "skill_import: path already installed at {}",
                target.display()
            );
            return load_skill_from_dir(env, &target);
        }
    }
    super::runtime_dirs::with_preserved_skill_runtime_dirs(target_io.as_ref(), &target, || {
        if target_io.exists(&target) {
            target_io.remove_dir_all(&target)?;
        }
        target_io.create_dir_all(target.parent().unwrap_or(&target))?;
        copy_dir_all(source, &target)?;
        Ok(())
    })?;
    let skill = load_skill_from_dir(env, &target)?;
    super::provenance::mark_agent_created_at(root, &skill.id, imported_from);
    Ok(skill)
}

/// 整目录复制（源与目标各自按路径侧选环境：导入源在 guest 侧，目标在用户库）。
fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    let src_io = crate::env::io_for_path(src)?;
    let dst_io = crate::env::io_for_path(dst)?;
    dst_io.create_dir_all(dst)?;
    let opts = crate::env::WalkOptions::new(64)
        .with_hidden(true)
        .with_git_metadata(false);
    for entry in src_io.walk(src, opts)? {
        let rel = entry
            .path
            .strip_prefix(src)
            .unwrap_or(&entry.path)
            .to_path_buf();
        if rel.as_os_str().is_empty() {
            continue;
        }
        // Do not copy a source .venv into the install tree (host paths are not portable).
        if super::runtime_dirs::path_starts_with_skill_runtime_dir(&rel) {
            continue;
        }
        let target = dst.join(&rel);
        if entry.is_dir {
            dst_io.create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                dst_io.create_dir_all(parent)?;
            }
            dst_io.copy_file(&entry.path, &target)?;
        }
    }
    Ok(())
}

fn is_zip_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Runtime discovery roots: `{home}/.pointer/skills/{user,org,system}`.
///
/// Order: user-added skills, then org, then system.
/// Process home, `POINTER_HOME`, and `POINTER_SKILLS_DIR` are not session roots.
///
/// `org` / `system` are shared trees (Docker `:ro` overlay, or host symlink to
/// `{app_data}/org-skills` / `{app_data}/skills`). LocalEnv PathMap includes
/// those shared roots so discovery sees the same content for every user.
///
/// 只认三个桶：桶根的扁平技能不再进入发现链（存量数据不自动迁移，见
/// `docs/zh-CN/design/local-tier-directory-unification.md` §7）。
pub(crate) fn skill_roots(env: &dyn crate::env::Environment) -> Result<Vec<PathBuf>> {
    let Some(base) = session_skills_dir(env) else {
        log::info!("skill_roots: no skill bucket root for this environment");
        return Ok(Vec::new());
    };
    let mut roots = Vec::new();
    for name in [USER_SKILLS_BUCKET, "org", "system"] {
        let dir = base.join(name);
        if path_is_dir(env, &dir) {
            roots.push(dir);
        }
    }
    Ok(roots)
}

/// Skip vendor/system skill buckets (e.g. Codex `.system`, Cursor `skills-cursor`).
pub fn is_ignored_skill_dir(name: Option<&std::ffi::OsStr>) -> bool {
    let Some(name) = name.and_then(|n| n.to_str()) else {
        return true;
    };
    if name.starts_with('.') {
        return true;
    }
    name.eq_ignore_ascii_case("skills-cursor") || name.eq_ignore_ascii_case(".archive")
}

pub fn load_skill_from_dir(env: &dyn crate::env::Environment, dir: &Path) -> Result<SkillDef> {
    let manifest_path =
        manifest_path_in_dir(env, dir).ok_or_else(|| anyhow!("未找到 SKILL.md 或 skill.md"))?;

    let raw = env.read_to_string(&manifest_path)?;
    let manifest = parse_skill_md(&raw)?;
    manifest_to_skill(env, manifest, dir)
}

/// 技能包内头像文件：`avatars/` 下按文件名排序的第一张图片；没有则回退
/// `assets/avatar.png`（与插件包 `plugin_avatar_path` 同规则，走 Environment 以适配沙箱）。
pub fn skill_avatar_path(env: &dyn crate::env::Environment, dir: &Path) -> Option<PathBuf> {
    let is_image = |name: &str| {
        Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "svg"
                )
            })
            .unwrap_or(false)
    };
    let avatars = dir.join("avatars");
    if let Ok(entries) = env.list_dir(&avatars) {
        let mut files: Vec<String> = entries
            .into_iter()
            .filter(|e| !e.is_dir && is_image(&e.name))
            .map(|e| e.name)
            .collect();
        files.sort();
        if let Some(name) = files.into_iter().next() {
            return Some(avatars.join(name));
        }
    }
    let fallback = dir.join("assets").join("avatar.png");
    env.exists(&fallback).then_some(fallback)
}

fn manifest_to_skill(
    env: &dyn crate::env::Environment,
    manifest: SkillManifest,
    dir: &Path,
) -> Result<SkillDef> {
    validate_manifest(&manifest)?;

    let id = skill_id_for_manifest(&manifest, dir);
    let provenance = super::provenance::resolve_provenance_for_path(&id, dir);
    let mutable = super::provenance::is_mutable(env, &id, dir);
    // standalone 没有控制面策略文件：`skills/org` 里的企业技能一律默认启用，
    // 员工仍可在 agent 技能开关里显式关掉。平台模式继续只看控制面的 default_on；
    // 残留目录缓存里的平台技能仍按启用策略过滤，不能因为档位误判成默认启用。
    let default_enabled = super::org_sync::is_default_on(&id)
        || (provenance == super::provenance::SkillProvenanceKind::Org
            && crate::deployment_mode::is_standalone()
            && !super::org_sync::platform_skill_ids().contains(&id));
    let requires_env = extract_requires_env(&manifest);
    let primary_env = extract_primary_env(&manifest);
    let disable_model_invocation = manifest.disable_model_invocation;
    let user_invocable = manifest.user_invocable;
    let categories = extract_categories(&manifest);
    Ok(SkillDef {
        id,
        name: manifest.name,
        display_name: manifest.display_name.trim().to_string(),
        description: manifest.description.clone(),
        tags: merge_tags(&manifest.tags, &manifest.metadata),
        categories,
        // Catalog metadata only: body and resource paths load on demand via skill_read.
        system_prompt: String::new(),
        tool_names: manifest.allowed_tools,
        scenario: manifest.description,
        builtin: false,
        // Do not walk the skill tree (scripts/, venv/, cases/ can be huge).
        resource_files: Vec::new(),
        source: Some(dir.to_string_lossy().to_string()),
        provenance: provenance.as_str().to_string(),
        mutable,
        plugin_id: None,
        default_enabled,
        disable_model_invocation,
        user_invocable,
        requires_env,
        primary_env,
        avatar: skill_avatar_path(env, dir).map(|p| p.to_string_lossy().into_owned()),
    })
}

/// Read skill name + markdown body from disk (no registry cache).
/// Used by `skill_read` so edits to `SKILL.md` take effect immediately.
pub fn read_skill_instructions_from_dir(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Result<(String, String)> {
    let manifest_path = match manifest_path_in_dir(env, dir) {
        Some(path) => path,
        None => {
            return Err(anyhow!("未找到 SKILL.md 或 skill.md"));
        }
    };
    let raw = env
        .read_to_string(&manifest_path)
        .with_context(|| format!("无法读取 {}", manifest_path.display()))?;
    let manifest = parse_skill_md(&raw)?;
    validate_manifest(&manifest)?;
    Ok((manifest.name, manifest.body))
}

fn extract_skill_dir<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    base: &Path,
    target: &Path,
    io: &dyn crate::env::Environment,
) -> Result<()> {
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        // zip 9 起 name() 返回 Result<Cow<str>, ZipError>；转成 String 以免
        // 与后面 file.read_to_end 的可变借用冲突
        let Ok(entry_name) = file.name().map(|n| n.into_owned()) else {
            continue;
        };
        let name = entry_name.as_str();
        let Some(rel) = zip_entry_relative_to_base(name, base) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        // Never extract a packaged .venv (absolute paths / wrong OS).
        if super::runtime_dirs::path_starts_with_skill_runtime_dir(&rel) {
            log::info!(
                "skill_import: skip zip runtime entry {}",
                normalize_zip_entry_path(name)
            );
            continue;
        }
        let out_path = safe_join(target, &rel)?;

        // 目录条目按名字尾部的 `/` 判定，不走 `Path::is_dir`（那问的是宿主）。
        if name.ends_with('/') {
            io.create_dir_all(&out_path)?;
        } else {
            if file.size() > MAX_ENTRY_SIZE {
                return Err(anyhow!("zip 条目过大: {}", normalize_zip_entry_path(name)));
            }
            if let Some(parent) = out_path.parent() {
                io.create_dir_all(parent)?;
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            io.write_file(&out_path, &bytes)?;
        }
    }
    Ok(())
}

/// 从 SKILL.md 原文提取插件详情预览所需的 `(id, name, description)`。
///
/// 与 `load_skill_from_dir` 的口径一致：`id` / `name` 都取 frontmatter 的 `name`。
pub(crate) fn skill_summary_from_md(raw: &str) -> Result<(String, String, String)> {
    let manifest = parse_skill_md(raw)?;
    let name = manifest.name.trim().to_string();
    if name.is_empty() {
        return Err(anyhow!("SKILL.md frontmatter 缺少 name"));
    }
    Ok((name.clone(), name, manifest.description.trim().to_string()))
}

fn parse_skill_md(raw: &str) -> Result<SkillManifest> {
    let text = raw.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err(anyhow!("SKILL.md 缺少 YAML frontmatter"));
    }

    let mut yaml = Vec::new();
    let mut body = Vec::new();
    let mut in_body = false;
    for line in lines {
        if !in_body && line.trim() == "---" {
            in_body = true;
            continue;
        }
        if in_body {
            body.push(line);
        } else {
            yaml.push(line);
        }
    }
    if !in_body {
        return Err(anyhow!("SKILL.md frontmatter 未闭合"));
    }

    let yaml_text = yaml.join("\n");

    let mut manifest: SkillManifest = serde_yaml::from_str(&yaml_text)?;
    manifest.body = body.join("\n").trim().to_string();
    Ok(manifest)
}

fn deserialize_allowed_tools<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_yaml::Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(Vec::new());
    };

    match value {
        serde_yaml::Value::String(s) => Ok(s.split_whitespace().map(str::to_string).collect()),
        serde_yaml::Value::Sequence(items) => items
            .into_iter()
            .map(|item| match item {
                serde_yaml::Value::String(s) => Ok(s),
                _ => Err(de::Error::custom("allowed-tools 只能是字符串或字符串数组")),
            })
            .collect(),
        _ => Err(de::Error::custom("allowed-tools 只能是字符串或字符串数组")),
    }
}

/// 技能稳定 id：包内 `slug` 优先，其次安装目录名，最后才退回 `name`。
///
/// 平台技能包按资源 slug 建目录（控制面也按 slug 当键），这样 `SkillDef.id`
/// 与目录名、启用键一致；只有既无 `slug` 又拿不到目录名时才退回 `name`。
fn skill_id_for_manifest(manifest: &SkillManifest, dir: &Path) -> String {
    let slug = manifest.slug.trim();
    if !slug.is_empty() {
        return slug.to_string();
    }
    let dir_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        // 扁平包布局（连接器 `skills/SKILL.md`）里目录名只是容器名 `skills`，
        // 不能当技能 id，否则所有扁平技能都会注册成同一个 `skills`。
        .filter(|name| !name.eq_ignore_ascii_case("skills") && !name.eq_ignore_ascii_case("skill"));
    match dir_name {
        Some(dir_name) => dir_name.to_string(),
        None => manifest.name.trim().to_string(),
    }
}

fn validate_manifest(manifest: &SkillManifest) -> Result<()> {
    validate_skill_id(&manifest.name, "name")?;
    if !manifest.slug.trim().is_empty() {
        validate_skill_id(&manifest.slug, "slug")?;
    }
    if manifest.description.trim().is_empty() {
        return Err(anyhow!("description 不能为空"));
    }
    if manifest.description.chars().count() > 1024 {
        return Err(anyhow!("description 不能超过 1024 个字符"));
    }

    if let Some(compatibility) = &manifest.compatibility {
        let len = compatibility.chars().count();
        if len == 0 || len > 500 {
            return Err(anyhow!("compatibility 长度必须在 1 到 500 个字符之间"));
        }
    }
    if let Some(license) = &manifest.license {
        let len = license.trim().chars().count();
        if len == 0 || len > 200 {
            return Err(anyhow!("license 长度必须在 1 到 200 个字符之间"));
        }
    }
    if manifest
        .allowed_tools
        .iter()
        .any(|tool| tool.trim().is_empty())
    {
        return Err(anyhow!("allowed-tools 不允许包含空项"));
    }
    Ok(())
}

fn metadata_tags(metadata: &serde_json::Value) -> Vec<String> {
    metadata
        .get("tags")
        .and_then(|tags| tags.as_array())
        .map(|tags| {
            tags.iter()
                .filter_map(|tag| tag.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn merge_tags(top_level: &[String], metadata: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = top_level
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    for tag in metadata_tags(metadata) {
        if !out.iter().any(|existing| existing == &tag) {
            out.push(tag);
        }
    }
    out
}

fn validate_skill_id(id: &str, field: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        return Err(anyhow!("{field} 不能为空"));
    }
    if id.chars().count() > 128 {
        return Err(anyhow!("{field} 不能超过 128 个字符"));
    }
    if id.contains('/') || id.contains('\\') {
        return Err(anyhow!("{field} 不能包含路径分隔符"));
    }
    Ok(())
}

pub fn is_skill_package_dir(env: &dyn crate::env::Environment, dir: &Path) -> bool {
    manifest_path_in_dir(env, dir).is_some()
}

pub fn manifest_path_in_dir(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Option<PathBuf> {
    for name in ["SKILL.md", "skill.md"] {
        let path = dir.join(name);
        if path_is_file(env, &path) {
            return Some(path);
        }
    }
    list_child_paths(env, dir).ok().and_then(|entries| {
        entries
            .into_iter()
            .find(|path| path_is_file(env, path) && is_manifest_file(path))
    })
}

/// 会话口径的「路径是否存在 / 是文件 / 是目录 / 列子项」。
///
/// 全部经调用方给的 `env`：不再按线程绑定或部署档位猜，也不回落宿主。
pub(crate) fn path_exists(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.exists(path)
}

pub(crate) fn path_is_dir(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_dir).unwrap_or(false)
}

pub(crate) fn path_is_file(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_file).unwrap_or(false)
}

pub(crate) fn list_child_paths(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = env
        .list_dir(path)?
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    out.sort();
    Ok(out)
}

fn is_manifest_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|file_name| file_name.to_str())
        .is_some_and(is_manifest_basename)
}

fn is_manifest_path(name: &str) -> bool {
    Path::new(name)
        .file_name()
        .and_then(|file_name| file_name.to_str())
        .is_some_and(is_manifest_basename)
}

fn safe_join(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut out = root.to_path_buf();
    for c in rel.components() {
        match c {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(anyhow!("非法路径: {}", rel.display())),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use crate::env::Environment;
    use std::fs;
    use std::path::Path;

    fn parse(raw: &str) -> SkillManifest {
        parse_skill_md(raw).unwrap()
    }

    // ── P0-10：调用开关 / requires.env / primaryEnv ──

    #[test]
    fn manifest_parses_invocation_flags_kebab_case() {
        let m = parse(
            "---\nname: test-skill\ndescription: d\ndisable-model-invocation: true\nuser-invocable: false\nrequires:\n  env:\n    - GITHUB_TOKEN\n    - API_KEY\nprimaryEnv: GITHUB_TOKEN\n---\nbody",
        );
        assert!(m.disable_model_invocation);
        assert!(!m.user_invocable);
        assert_eq!(extract_requires_env(&m), vec!["GITHUB_TOKEN", "API_KEY"]);
        assert_eq!(extract_primary_env(&m).as_deref(), Some("GITHUB_TOKEN"));
    }

    #[test]
    fn manifest_parses_invocation_flags_snake_case_and_defaults() {
        let m = parse(
            "---\nname: test-skill\ndescription: d\ndisable_model_invocation: true\nuser_invocable: false\nrequires:\n  env: [TOKEN]\nprimary_env: TOKEN\n---\nbody",
        );
        assert!(m.disable_model_invocation);
        assert!(!m.user_invocable);
        assert_eq!(extract_requires_env(&m), vec!["TOKEN"]);
        assert_eq!(extract_primary_env(&m).as_deref(), Some("TOKEN"));

        let defaults = parse("---\nname: plain\ndescription: d\n---\nbody");
        assert!(!defaults.disable_model_invocation);
        assert!(defaults.user_invocable);
        assert!(extract_requires_env(&defaults).is_empty());
        assert!(extract_primary_env(&defaults).is_none());
    }

    #[test]
    fn manifest_requires_env_falls_back_to_metadata() {
        let m = parse(
            "---\nname: test-skill\ndescription: d\nmetadata:\n  requires:\n    env: [META_TOKEN]\n  primaryEnv: META_TOKEN\n---\nbody",
        );
        assert_eq!(extract_requires_env(&m), vec!["META_TOKEN"]);
        assert_eq!(extract_primary_env(&m).as_deref(), Some("META_TOKEN"));
    }

    // ── 分类：顶层 category / categories + metadata 兜底 ──

    #[test]
    fn manifest_parses_category_and_categories() {
        // `category` 单值（字符串）
        let single = parse("---\nname: s\ndescription: d\ncategory: productivity\n---\nbody");
        assert_eq!(extract_categories(&single), vec!["productivity"]);

        // `categories` 数组，值保持原文（中文层级 / 英文 id）
        let list = parse(
            "---\nname: s\ndescription: d\ncategories:\n  - 工具>信息查询\n  - investment-finance\n---\nbody",
        );
        assert_eq!(
            extract_categories(&list),
            vec!["工具>信息查询", "investment-finance"]
        );

        // `categories` 写成单字符串也收
        let scalar = parse("---\nname: s\ndescription: d\ncategories: productivity\n---\nbody");
        assert_eq!(extract_categories(&scalar), vec!["productivity"]);

        // metadata 兜底 + 合并去重
        let meta = parse(
            "---\nname: s\ndescription: d\ncategory: productivity\nmetadata:\n  categories: [productivity, 效率]\n---\nbody",
        );
        assert_eq!(extract_categories(&meta), vec!["productivity", "效率"]);

        // 缺省为空
        let plain = parse("---\nname: s\ndescription: d\n---\nbody");
        assert!(extract_categories(&plain).is_empty());
    }

    #[test]
    fn load_skill_from_dir_writes_categories_to_skill_def() {
        let tmp = tempfile::tempdir().unwrap();
        let skill_dir = tmp.path().join("categorized");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: categorized\ndescription: d\ncategories:\n  - 工具>信息查询\n---\nbody\n",
        )
        .unwrap();
        let skill =
            load_skill_from_dir(crate::env::process_io().as_ref(), &skill_dir).expect("load skill");
        assert_eq!(skill.categories, vec!["工具>信息查询"]);
        let json = serde_json::to_string(&skill).unwrap();
        assert!(json.contains("\"categories\":[\"工具>信息查询\"]"), "{json}");

        // 没有分类时不下发该字段（旧 JSON 形状不变）。
        let plain_dir = tmp.path().join("plain");
        fs::create_dir_all(&plain_dir).unwrap();
        fs::write(
            plain_dir.join("SKILL.md"),
            "---\nname: plain\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        let plain = load_skill_from_dir(crate::env::process_io().as_ref(), &plain_dir)
            .expect("load plain skill");
        assert!(plain.categories.is_empty());
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(!plain_json.contains("categories"), "{plain_json}");
    }

    // ── `>` folded block scalar ──

    #[test]
    fn deb_share_skills_dir_constant_matches_packaging() {
        assert_eq!(DEB_SHARE_SKILLS_DIR, "/usr/share/pointer-server/skills");
    }

    #[test]
    fn folded_single_paragraph() {
        let input = "---\nname: test-skill\ndescription: >\n  Analyzes macOS disk storage.\n  Provides cleanup recommendations.\n---\nbody";
        let m = parse(input);
        assert_eq!(
            m.description.trim(),
            "Analyzes macOS disk storage. Provides cleanup recommendations."
        );
    }

    #[test]
    fn folded_multi_paragraph() {
        let input = "---\nname: test-skill\ndescription: >\n  First paragraph line one.\n  First paragraph line two.\n\n  Second paragraph.\n---\nbody";
        let m = parse(input);
        let desc = m.description.trim();
        assert!(desc.starts_with("First paragraph line one. First paragraph line two."));
        assert!(desc.contains("Second paragraph."));
    }

    #[test]
    fn folded_preserves_body() {
        let input = "---\nname: test-skill\ndescription: >\n  Some text.\n---\nline1\nline2";
        let m = parse(input);
        assert_eq!(m.body, "line1\nline2");
    }

    // ── `|` literal block scalar ──

    #[test]
    fn literal_preserves_newlines() {
        let input = "---\nname: test-skill\ndescription: |\n  Line one.\n  Line two.\n  Line three.\n---\nbody";
        let m = parse(input);
        assert_eq!(m.description.trim(), "Line one.\nLine two.\nLine three.");
    }

    #[test]
    fn literal_preserves_body() {
        let input = "---\nname: test-skill\ndescription: |\n  Multi\n  line.\n---\nbody text";
        let m = parse(input);
        assert_eq!(m.body, "body text");
    }

    // ── `<` and `>` in values ──

    #[test]
    fn angle_brackets_in_description_value() {
        let input =
            "---\nname: test-skill\ndescription: Files larger than >500MB are skipped.\n---\nbody";
        let m = parse(input);
        assert_eq!(
            m.description.trim(),
            "Files larger than >500MB are skipped."
        );
    }

    #[test]
    fn angle_brackets_in_name() {
        let input = "---\nname: test-skill<v2>\ndescription: desc.\n---\nbody";
        let m = parse(input);
        assert_eq!(m.name, "test-skill<v2>");
    }

    // ── 端到端: 真实技能 SKILL.md（`>` 折叠描述）──

    #[test]
    fn real_world_skill_with_folded_description() {
        let input = "---\nname: disk-storage-analyzer\ndescription: >\n  Analyzes macOS disk storage usage by category (Documents, Desktop, Pictures,\n  Movies, Downloads, Music). Identifies large chat-app caches (WeChat, WeCom),\n  Docker volumes, and cloud-sync folders. Provides cleanup recommendations with\n  estimated reclaimable space.\n---\n# Disk Storage Analyzer\n\nScan the user's home directory and categorize disk usage.\n\n## Workflow\n\n1. Run `du -sh ~/Documents ~/Desktop ~/Pictures ~/Movies ~/Downloads ~/Music`\n2. Identify top space consumers (>1 GiB)\n3. Suggest cleanup actions";
        let m = parse(input);
        assert_eq!(m.name, "disk-storage-analyzer");
        assert!(m.description.contains("Analyzes macOS disk storage usage"));
        assert!(m.description.contains("Provides cleanup recommendations"));
        // `>` folds newlines into spaces — not literal \n
        assert!(!m.description.contains("\n    Analyzes"));
        // body intact
        assert!(m.body.contains("# Disk Storage Analyzer"));
        assert!(m.body.contains("du -sh"));
    }

    // ── errors still work ──

    #[test]
    fn missing_frontmatter_is_error() {
        assert!(parse_skill_md("no frontmatter").is_err());
    }

    #[test]
    fn external_skill_id_allows_claude_prefix() {
        let m = parse_skill_md(
            "---\nname: claude-api\ndescription: Claude API integration.\n---\nbody",
        )
        .unwrap();
        assert!(validate_manifest(&m).is_ok());
    }

    #[test]
    fn external_skill_id_rejects_path_separator() {
        let m = parse_skill_md("---\nname: bad/name\ndescription: d.\n---\nbody").unwrap();
        assert!(validate_manifest(&m).is_err());
    }

    #[test]
    fn parses_allowed_tools_underscore_alias() {
        let m = parse(
            "---\nname: codex-skill\ndescription: Demo.\nallowed_tools:\n  - Bash\n  - Read\n---\nbody",
        );
        assert_eq!(m.allowed_tools, vec!["Bash", "Read"]);
    }

    #[test]
    fn merges_top_level_and_metadata_tags() {
        let m = parse(
            "---\nname: claude-skill\ndescription: Demo.\ntags:\n  - dev\nmetadata:\n  tags:\n    - api\n---\nbody",
        );
        assert_eq!(merge_tags(&m.tags, &m.metadata), vec!["dev", "api"]);
    }

    #[test]
    fn ignores_dot_prefixed_skill_dirs() {
        use std::ffi::OsStr;
        assert!(is_ignored_skill_dir(Some(OsStr::new(".system"))));
        assert!(is_ignored_skill_dir(Some(OsStr::new(".hidden"))));
        assert!(!is_ignored_skill_dir(Some(OsStr::new("brainstorming"))));
        assert!(is_ignored_skill_dir(Some(OsStr::new("skills-cursor"))));
    }

    #[test]
    fn empty_description_is_error() {
        let m = parse_skill_md("---\nname: my-skill\ndescription: \n---\nbody").unwrap();
        assert!(validate_manifest(&m).is_err());
    }

    #[test]
    fn load_external_skills_reads_the_given_roots() {
        use std::fs;

        // Explicit roots: this test never writes HOME/USERPROFILE, so a
        // concurrent test that rewrites the environment cannot change what it
        // reads (that race used to surface as `os error 22`).
        let tmp = tempfile::tempdir().unwrap();
        let skills_root = agents_skills_dir_under(tmp.path());
        let skill_dir = skills_root.join("agents-demo");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: agents-demo\ndescription: From ~/.agents/skills.\n---\nDemo body\n",
        )
        .unwrap();

        let loaded = load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root)).unwrap();
        let skill = loaded
            .iter()
            .find(|s| s.id == "agents-demo")
            .expect("agents-demo from the injected root");
        assert_eq!(skill.description, "From ~/.agents/skills.");

        // A directory without SKILL.md is skipped, not an error.
        fs::create_dir_all(skills_root.join("not-a-skill")).unwrap();
        let loaded = load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root)).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "agents-demo");

        // Missing roots are skipped, not errors.
        assert!(load_external_skills_from(crate::env::process_io().as_ref(), &[tmp.path().join("nope")])
            .unwrap()
            .is_empty());
    }

    /// 平台技能包同时写了 `displayName` 和 `display_name` 时不能再把整个包丢掉：
    /// `displayName` 只是未知字段，展示名只认 `display_name`；id 取目录名（= slug）。
    #[test]
    fn load_external_skills_ignores_display_name_camel_case() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_root = tmp.path().join("org-skills");
        let skill_dir = skills_root.join("dev-expert");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: dev-expert\ndescription: 编程专家\ndisplayName: dev-expert\ndisplay_name: 编程专家\n---\nbody\n",
        )
        .unwrap();

        let loaded =
            load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root))
                .unwrap();
        let skill = loaded
            .iter()
            .find(|s| s.id == "dev-expert")
            .expect("dev-expert must load even when displayName is also present");
        assert_eq!(skill.name, "dev-expert");
        assert_eq!(skill.display_name, "编程专家");
    }

    /// 只有 `displayName`（没有 `display_name`）时包仍能加载，展示名为空。
    #[test]
    fn load_external_skills_with_only_camel_case_display_name_loads_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_root = tmp.path().join("org-skills");
        let skill_dir = skills_root.join("camel-only");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: camel-only\ndescription: d\ndisplayName: camel-only\n---\nbody\n",
        )
        .unwrap();

        let loaded =
            load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root))
                .unwrap();
        assert_eq!(loaded.len(), 1, "loaded: {loaded:?}");
        assert_eq!(loaded[0].id, "camel-only");
        assert_eq!(loaded[0].display_name, "");
    }

    /// 包内写了 `slug` 时 id 取 `slug`（优先于目录名与 `name`）。
    #[test]
    fn manifest_slug_wins_as_skill_id() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_root = tmp.path().join("org-skills");
        let skill_dir = skills_root.join("install-dir-name");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: 显示名称\nslug: dev-expert\ndescription: 编程专家\ndisplay_name: 编程专家\n---\nbody\n",
        )
        .unwrap();

        let loaded =
            load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root))
                .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "dev-expert", "id 取 manifest.slug");
        assert_eq!(loaded[0].name, "显示名称", "name 仍是 manifest.name");
        assert_eq!(loaded[0].display_name, "编程专家");
    }

    /// 没有 `slug` 时 id 取安装目录名（目录名与 `name` 不同也不影响）。
    #[test]
    fn install_dir_name_is_skill_id_when_slug_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_root = tmp.path().join("org-skills");
        let skill_dir = skills_root.join("beike-assistant");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: 贝壳找房智能助手\ndescription: 贝壳找房\n---\nbody\n",
        )
        .unwrap();

        let loaded =
            load_external_skills_from(crate::env::process_io().as_ref(), std::slice::from_ref(&skills_root))
                .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "beike-assistant", "id 取安装目录名");
        assert_eq!(loaded[0].name, "贝壳找房智能助手");
    }

    /// `slug` 含路径分隔符时整包拒收（id 会当目录名用）。
    #[test]
    fn manifest_slug_rejects_path_separator() {
        let m = parse_skill_md("---\nname: my-skill\nslug: ../escape\ndescription: d\n---\nbody").unwrap();
        assert!(validate_manifest(&m).is_err());
    }

    #[test]
    fn agents_skills_dir_is_home_relative() {
        // The rule behind `home_agents_skills_dir()`, without reading env.
        let home = Path::new("/tmp/pointer-test-home");
        assert_eq!(
            agents_skills_dir_under(home),
            Path::new("/tmp/pointer-test-home/.agents/skills")
        );
    }

    // ── 路径函数只算路径 / 确保版本才建目录 ──

    /// 进程环境里若显式设了 `POINTER_SKILLS_DIR`，路径就不由注入的临时 home 决定，
    /// 「调用前后都不存在」也就无从断言——跳过而不是假绿。
    fn temp_pointer_skills_target(home: &Path) -> Option<PathBuf> {
        let overridden = std::env::var("POINTER_SKILLS_DIR")
            .map(|raw| !raw.trim().is_empty())
            .unwrap_or(false);
        if overridden {
            eprintln!("skip: POINTER_SKILLS_DIR 已在进程环境里设置");
            return None;
        }
        Some(home.join("skills"))
    }

    #[test]
    fn pointer_skills_dir_only_computes_the_path() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(expected) = temp_pointer_skills_target(&home) else {
            return;
        };

        let dir = pointer_skills_dir().expect("pointer_skills_dir");

        assert_eq!(dir, expected);
        assert!(!dir.exists(), "纯路径函数不得创建技能目录");
        assert!(!home.exists(), "纯路径函数不得创建 ~/.pointer");
    }

    #[test]
    fn ensure_pointer_skills_dir_creates_the_directory() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(expected) = temp_pointer_skills_target(&home) else {
            return;
        };
        let env = crate::env::host_env_at(tmp.path());

        let dir = ensure_pointer_skills_dir(env.as_ref()).expect("ensure_pointer_skills_dir");

        // 确保版本返回的是**用户技能库**，不是桶根。
        assert_eq!(dir, expected.join("user"));
        assert!(dir.is_dir(), "确保版本必须把技能目录建出来");
    }

    /// 两条写路径落到同一个桶：宿主侧（桌面 / 测试）与有会话环境的一侧都是
    /// `.../skills/user`，只差 `{home}`。
    #[test]
    fn skills_dir_resolves_to_the_user_bucket_on_both_sides() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(expected) = temp_pointer_skills_target(&home) else {
            return;
        };

        // 宿主侧：指针家目录下的 user 桶。
        let host_dir = skills_dir(crate::env::process_io().as_ref()).expect("host skills dir");
        assert_eq!(host_dir, expected.join("user"));
        assert!(host_dir.is_dir(), "宿主侧必须建出 user 桶");

        // 会话侧：`{home_root}/.pointer/skills/user`。
        let user_home = tmp.path().join("session-home");
        let (_env, _uid) = crate::test_support::bind_user_home("skills-dir-session", &user_home);
        let session = crate::env::require_session().expect("bound session");
        let session_dir = skills_dir(session.environment().as_ref()).expect("session skills dir");
        // 会话环境会规范化 home（macOS `/var` → `/private/var`），只比尾段。
        assert!(
            session_dir.ends_with(".pointer/skills/user"),
            "会话侧技能库必须是 user 桶: {}",
            session_dir.display()
        );
        assert!(session_dir.is_dir(), "会话侧必须建出 user 桶");
    }

    /// 扁平布局（桶根下直接放技能）不再进入发现链：只认三个桶。
    ///
    /// 存量数据不自动迁移（设计稿 §7），所以这里断言的是「回落到桶根」真的删掉了。
    #[test]
    fn skill_roots_ignores_flat_layout() {
        // 会话的 `system` 桶软链到全局 `{app_data}/skills`：并发跑的建桶用例会在
        // 那里写技能，不隔离的话这里会「发现」别人的技能而假红。
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("flat-home");
        let flat = home.join(".pointer").join("skills");
        std::fs::create_dir_all(flat.join("flat-skill")).expect("mkdir flat");
        std::fs::write(
            flat.join("flat-skill").join("SKILL.md"),
            "---\nname: flat-skill\ndescription: flat\n---\nbody\n",
        )
        .expect("write manifest");

        let (_env, _uid) = crate::test_support::bind_user_home("skill-roots-flat", &home);
        let session = crate::env::require_session().expect("bound session");
        let env = session.environment();

        let roots = skill_roots(env.as_ref()).expect("skill roots");
        // 会话环境会建出 `org` / `system` 桶（共享树入口），所以这里断言的是
        // **桶根本身不再作为发现根**，而不是「roots 一定为空」。
        assert!(
            !roots.iter().any(|root| root == &flat),
            "桶根不得进入发现链: {roots:?}"
        );
        assert!(
            load_external_skills(env.as_ref()).expect("scan").is_empty(),
            "扁平技能不应被发现"
        );

        // 放进 user 桶就恢复发现。
        std::fs::create_dir_all(flat.join("user")).expect("mkdir user");
        std::fs::rename(flat.join("flat-skill"), flat.join("user").join("flat-skill"))
            .expect("move into user bucket");
        let roots = skill_roots(env.as_ref()).expect("skill roots");
        assert!(
            roots.iter().any(|root| root.ends_with(".pointer/skills/user")),
            "roots: {roots:?}"
        );
        let found = load_external_skills(env.as_ref()).expect("scan user bucket");
        assert!(found.iter().any(|s| s.id == "flat-skill"), "{found:?}");
    }

    /// 共享桶形态：三端一致——`system` / `org` 都是整目录链接（Windows 上是
    /// junction，其它平台是软链），指向共享树。
    fn assert_shared_bucket_shape(base: &Path, shared_system: &Path, shared_org: &Path) {
        assert!(
            crate::skills::shared_link::is_symlink_to(&base.join("system"), shared_system),
            "system 桶必须链接到共享系统技能树"
        );
        assert!(
            crate::skills::shared_link::is_symlink_to(&base.join("org"), shared_org),
            "org 桶必须链接到企业技能缓存"
        );
    }

    /// 桌面三桶：`user` 实体目录，`system` / `org` 整目录链接；幂等。
    #[test]
    fn ensure_host_skill_buckets_builds_three_buckets_idempotently() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = temp_pointer_skills_target(&home) else {
            return;
        };

        // 共享树里放一个系统技能：软链 / 复制之后必须读得到。
        let shared_system = system_skills_dir().expect("system skills dir");
        std::fs::create_dir_all(shared_system.join("bundled-demo")).expect("mkdir shared");
        std::fs::write(
            shared_system.join("bundled-demo").join("SKILL.md"),
            "---\nname: bundled-demo\ndescription: d\n---\nbody\n",
        )
        .expect("write shared manifest");
        let shared_org = org_skills_cache_dir().expect("org cache dir");

        ensure_host_skill_buckets().expect("buckets");

        let user = base.join("user");
        assert!(user.is_dir(), "user 桶必须是实体目录");
        assert!(
            !std::fs::symlink_metadata(&user)
                .expect("user metadata")
                .file_type()
                .is_symlink(),
            "user 桶不是软链"
        );
        assert_shared_bucket_shape(&base, &shared_system, &shared_org);
        assert!(base
            .join("system")
            .join("bundled-demo")
            .join("SKILL.md")
            .is_file());

        // 幂等：第二次不重建、不报错。
        ensure_host_skill_buckets().expect("idempotent");
        assert!(user.is_dir());
        assert_shared_bucket_shape(&base, &shared_system, &shared_org);
    }

    /// 建链失败时的运行期兜底：降级成实体目录，共享内容按需复制，不覆盖已有技能目录。
    ///
    /// 失败是真实注入的：共享树的父路径是个普通文件，`create_dir_all` 必然失败，
    /// 链接建不出来。
    #[test]
    fn bucket_link_failure_falls_back_to_real_directory() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let blocker = tmp.path().join("blocked");
        std::fs::write(&blocker, "not a directory").expect("write blocker");
        let shared = blocker.join("skills");
        let bucket = tmp.path().join("bucket");

        ensure_host_bucket_link(&bucket, Ok(shared), "system", true).expect("fallback");

        assert!(bucket.is_dir(), "兜底必须建出实体目录");
        assert!(
            !crate::skills::shared_link::is_bucket_link(&bucket),
            "链接失败后不得留下 junction / 软链"
        );
    }

    /// 兜底复制只补缺：共享树里缺的复制进来，桶里已有的技能目录不动。
    #[test]
    fn copy_missing_skill_dirs_copies_missing_and_keeps_existing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shared = tmp.path().join("shared");
        let bucket = tmp.path().join("bucket");
        write_shared_skill(&shared, "fresh");
        write_shared_skill(&shared, "kept");
        std::fs::create_dir_all(bucket.join("kept")).expect("mkdir kept");
        std::fs::write(bucket.join("kept").join("SKILL.md"), "local-edit").expect("write kept");

        copy_missing_skill_dirs(&shared, &bucket);

        assert!(
            bucket.join("fresh").join("SKILL.md").is_file(),
            "缺失的技能目录必须被复制进桶"
        );
        assert_eq!(
            std::fs::read_to_string(bucket.join("kept").join("SKILL.md")).expect("read kept"),
            "local-edit",
            "已存在的技能目录不得被覆盖"
        );
    }

    fn write_shared_skill(shared: &Path, id: &str) {
        let dir = shared.join(id);
        std::fs::create_dir_all(&dir).expect("mkdir shared skill");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {id}\ndescription: d\n---\nbody\n"),
        )
        .expect("write shared manifest");
    }

    /// 提示词把用户技能库写成 `~/.pointer/skills/user/`（三端同一个字符串）。
    #[test]
    fn skill_prompt_points_at_the_user_bucket() {
        let prompt = include_str!("../tools/prompts/skill.md");
        assert!(
            prompt.contains("~/.pointer/skills/user/"),
            "skill.md 必须写 user 桶"
        );
        assert!(
            !prompt.contains("~/.pointer/skills/`"),
            "skill.md 不能再把桶根当用户技能库"
        );
    }

    #[test]
    fn copy_dir_all_preserves_scripts_tree() {
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src-skill");
        let dst = tmp.path().join("dst-skill");
        fs::create_dir_all(src.join("scripts")).unwrap();
        fs::create_dir_all(src.join("references")).unwrap();
        fs::write(src.join("SKILL.md"), "manifest").unwrap();
        fs::write(src.join("scripts/run.sh"), "#!/bin/sh\n").unwrap();
        fs::write(src.join("references/guide.md"), "guide").unwrap();

        copy_dir_all(&src, &dst).expect("copy_dir_all");

        assert!(dst.join("scripts/run.sh").is_file());
        assert!(dst.join("references/guide.md").is_file());
        assert!(dst.join("SKILL.md").is_file());
    }

    /// A throwaway user-library root. Imports take the root explicitly, so these
    /// tests never write `HOME`/`POINTER_HOME` (that race used to break unrelated
    /// readers in the same process).
    fn temp_library() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join(".pointer/skills");
        std::fs::create_dir_all(&root).expect("mkdir library root");
        (tmp, root)
    }

    fn zip_skill_bytes(name: &str, body: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        use zip::write::{SimpleFileOptions, ZipWriter};
        use zip::CompressionMethod;

        let manifest = format!("---\nname: {name}\ndescription: Zip import demo.\n---\n{body}\n");
        let mut zip_bytes = Vec::new();
        {
            let mut zip = ZipWriter::new(Cursor::new(&mut zip_bytes));
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file(format!("{name}/SKILL.md"), options).unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
            for (rel, content) in extra {
                zip.start_file(format!("{name}/{rel}"), options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        zip_bytes
    }

    #[test]
    fn import_skill_zip_extracts_whole_skill_directory() {
        let zip_bytes = zip_skill_bytes(
            "zip-pack",
            "Body",
            &[
                ("scripts/helper.py", b"print('hi')\n"),
                ("assets/icon.svg", b"<svg/>"),
            ],
        );
        let (_tmp, root) = temp_library();
        let result = import_skill_zip_to(crate::env::process_io().as_ref(), &root, &zip_bytes).expect("import zip");
        let target = root.join("zip-pack");
        assert_eq!(result.imported.len(), 1);
        assert_eq!(result.imported[0].id, "zip-pack");
        assert!(target.join("scripts/helper.py").is_file());
        assert!(target.join("assets/icon.svg").is_file());
        let script = fs::read_to_string(target.join("scripts/helper.py")).unwrap();
        assert!(script.contains("print('hi')"));
    }

    /// 容器档位症状：导入「成功」但技能不出现。
    ///
    /// 有会话环境时用户库是 `{home}/.pointer/skills/user`（guest 路径），
    /// 导入必须写进会话环境，且发现链（`skill_roots`）能看到同一份。
    #[test]
    fn import_skill_zip_writes_into_the_session_user_library() {
        let home = tempfile::tempdir().expect("home");
        let (env, user) = crate::test_support::bind_user_home("skill-import-session", home.path());
        let zip_bytes = zip_skill_bytes("session-pack", "Body", &[("note.txt", b"hi")]);

        let result = import_skill_zip(crate::env::require_session().expect("bound session").environment().as_ref(), &zip_bytes).expect("import into session library");
        assert_eq!(result.imported.len(), 1, "{:?}", result.skipped);

        let target = home.path().join(".pointer/skills/user/session-pack");
        assert!(target.join("SKILL.md").is_file(), "{}", target.display());
        assert!(target.join("note.txt").is_file(), "{}", target.display());

        // 发现链读同一份：容器档位下「导入成功但技能不出现」就是这两步不同源。
        let roots = skill_roots(crate::env::require_session().expect("bound session").environment().as_ref()).expect("skill roots");
        assert!(
            roots.iter().any(|root| root.ends_with(".pointer/skills/user")),
            "roots: {roots:?}"
        );
        let found = load_external_skills_from(crate::env::require_session().expect("bound session").environment().as_ref(), &roots).expect("scan session library");
        assert!(
            found.iter().any(|skill| skill.id == "session-pack"),
            "found: {:?}",
            found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>()
        );
        drop(env);
        drop(user);
    }

    #[test]
    fn import_skill_zip_reimport_replaces_and_counts_as_imported() {
        let first = zip_skill_bytes("zip-pack", "v1", &[("note.txt", b"old")]);
        let second = zip_skill_bytes("zip-pack", "v2", &[("note.txt", b"new")]);
        let (_tmp, root) = temp_library();
        let first_result = import_skill_zip_to(crate::env::process_io().as_ref(), &root, &first).expect("first import");
        let second_result = import_skill_zip_to(crate::env::process_io().as_ref(), &root, &second).expect("re-import");
        let note = fs::read_to_string(root.join("zip-pack/note.txt")).expect("replaced file");
        assert_eq!(first_result.imported.len(), 1);
        assert!(first_result.skipped.is_empty());
        assert_eq!(second_result.imported.len(), 1);
        assert_eq!(second_result.imported[0].id, "zip-pack");
        assert!(
            second_result.skipped.is_empty(),
            "re-import must not skip already-on-disk ids (auto_enable reads imported): {:?}",
            second_result.skipped
        );
        assert_eq!(note, "new");
    }

    #[test]
    fn import_skill_dir_already_in_user_library_counts_as_imported() {
        let (_tmp, root) = temp_library();
        let dir = root.join("direct-pack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: direct-pack\ndescription: Already on disk.\n---\nBody\n",
        )
        .unwrap();
        let result = import_skill_path_to(crate::env::process_io().as_ref(), &root, &dir).expect("import existing library dir");
        assert_eq!(result.imported.len(), 1);
        assert_eq!(result.imported[0].id, "direct-pack");
        assert!(
            result.skipped.is_empty(),
            "same-path library dir must count as imported so auto_enable can run: {:?}",
            result.skipped
        );
    }

    #[test]
    fn catalog_load_skips_resource_file_index() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("fat-skill");
        fs::create_dir_all(skill_dir.join("scripts/venv/lib")).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: fat-skill\ndescription: Has many files under scripts.\n---\nBody\n",
        )
        .unwrap();
        for i in 0..200 {
            fs::write(
                skill_dir.join(format!("scripts/venv/lib/mod_{i}.py")),
                "# junk\n",
            )
            .unwrap();
        }
        let skill = load_skill_from_dir(crate::env::process_io().as_ref(), &skill_dir).expect("load fat skill");
        assert_eq!(skill.id, "fat-skill");
        assert!(
            skill.resource_files.is_empty(),
            "catalog must not index skill-tree files"
        );
        assert!(skill.system_prompt.is_empty());
        let json = serde_json::to_string(&skill).unwrap();
        assert!(
            !json.contains("resourceFiles"),
            "empty resourceFiles should be omitted from JSON: {json}"
        );
        assert!(
            !json.contains("systemPrompt"),
            "empty systemPrompt should be omitted from JSON: {json}"
        );
    }

    // ── PYTHONPYCACHEPREFIX：桌面恒等映射与会话环境都写 `{home}/.cache/pycache` ──

    /// 桌面档位（整机恒等映射）也必须把字节码引到 `{home}/.cache/pycache`。
    ///
    /// `local` 去沙箱后技能树没有只读约束：不设这个变量，脚本会在共享技能目录里
    /// 落 `__pycache__`。夹具用 `with_roots` 把 home 指到临时目录，不碰真实家目录。
    #[test]
    fn python_cache_env_set_for_desktop_passthrough_env() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let workspace = tmp.path().join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let env = crate::env::LocalEnv::with_roots(
            &workspace,
            home.join(".pointer").join("skills"),
            &home,
        );
        assert!(
            env.path_map().is_host_passthrough(),
            "夹具必须是整机恒等映射"
        );

        let mut child_env = HashMap::new();
        apply_python_cache_env(&mut child_env, &env);

        let expected = home.join(".cache").join("pycache");
        let expected_str = expected.to_string_lossy().into_owned();
        assert_eq!(
            child_env.get("PYTHONPYCACHEPREFIX"),
            Some(&expected_str),
            "桌面档位也要设 PYTHONPYCACHEPREFIX"
        );
        assert!(expected.is_dir(), "缓存目录必须被建出来");
    }

    /// 会话侧（`LocalEnv::for_user`）保持原样：同一个 `{home}/.cache/pycache`。
    #[test]
    fn python_cache_env_set_for_user_session_env() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces").join("default");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let env = crate::env::LocalEnv::for_user(&home, &data, &workspace);
        assert!(
            !env.path_map().is_host_passthrough(),
            "会话环境不是整机视图"
        );

        let mut child_env = HashMap::new();
        apply_python_cache_env(&mut child_env, &env);

        // `for_user` 会规范化 home（macOS `/var` → `/private/var`），按环境给的根算期望值。
        let expected = env.home_root().join(".cache").join("pycache");
        let expected_str = expected.to_string_lossy().into_owned();
        assert_eq!(child_env.get("PYTHONPYCACHEPREFIX"), Some(&expected_str));
        assert!(expected.is_dir(), "会话侧缓存目录必须被建出来");
    }

    /// standalone 没有控制面下发的 `.org_policy.json`，但 `skills/org` 里的企业
    /// 技能也应默认进入各 agent 的启用列表；用户仍可用开关显式关闭。
    #[test]
    fn standalone_org_skill_defaults_enabled() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _env_lock = crate::test_support::path_env_lock();
        let prev = std::env::var("POINTER_DEPLOYMENT_MODE").ok();
        std::env::set_var("POINTER_DEPLOYMENT_MODE", "standalone");
        crate::deployment_mode::init_from_env();

        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let workspace = tmp.path().join("workspace");
        let skills_root = home.join(".pointer").join("skills");
        let org_dir = skills_root.join("org").join("travel");
        fs::create_dir_all(&org_dir).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::write(
            org_dir.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\nbody\n",
        )
        .unwrap();

        let env = crate::env::LocalEnv::with_roots(&workspace, &skills_root, &home);
        let skill = load_skill_from_dir(&env, &org_dir).expect("load org skill");
        assert_eq!(skill.provenance, "org");
        assert!(skill.default_enabled, "standalone 下企业技能应默认启用");

        match prev {
            Some(v) => std::env::set_var("POINTER_DEPLOYMENT_MODE", v),
            None => std::env::remove_var("POINTER_DEPLOYMENT_MODE"),
        }
        crate::deployment_mode::init_from_env();
    }
}
