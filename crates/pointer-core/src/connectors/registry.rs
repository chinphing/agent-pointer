//! 连接器注册表与用户启用状态（设计文档 §2 / §3）。
//!
//! - 包桶：`{env.home_root()}/.pointer/connectors/{system,user,org}/<connector-id>/`（与 skill
//!   同一相对路径，不做 user_key 分桶）：
//!   - `system/`：随包系统连接器（如 `pointer-admin`），local 档位软链到
//!     `{app_data}/system-connectors`，容器档位是只读挂载点；系统包 id 保留，不可被用户/企业包覆盖；
//!   - `user/`：个人连接器（本地导入、市场 `scope=user` 包），按当前 `&dyn Environment` 读写；
//!   - `org/`：企业共享连接器（市场 `scope=org` 或缺失 scope 的包），local 档位软链到
//!     `{app_data}/connectors-marketplace/connectors`，容器档位是只读挂载点。
//! - 状态/凭据/合并配置仍在 `{env.home_root()}/.pointer/connectors/` 根：
//!   - `connector-states.json`：enabled / userDisabled / headerOverrides / envOverrides；
//!   - `mcp.json`：合并后的启用 MCP 配置（key: `connector:<id>`）。
//!
//! 扫描顺序 `system` → `user` → `org`，同名 first-seen 优先（系统 id 保留）。包读取一律走
//! 调用方传入的 `&dyn Environment`；本模块唯一的 [`marketplace_io`]（`host_env()`）
//! 只留给宿主文件选择器给出的本地导入源与测试/配置覆盖目录。

use super::manifest::{
    self, CliConfig, ConnectorPackage, MarketplaceMeta, McpConfig, TokenSchema,
    CLI_CONFIG_FILE, MCP_CONFIG_FILE,
};
use crate::env::{EnvKind, Environment};
use anyhow::{Context, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `{app_data}` 下的连接器包目录（相对）。
pub const MARKETPLACE_REL_DIR: &str = "connectors-marketplace/connectors";
/// `{app_data}` 下的系统连接器包目录（相对）。
pub const SYSTEM_CONNECTORS_REL_DIR: &str = "system-connectors";
/// 系统连接器桶名（随包连接器；local 软链 / 容器只读挂载点）。
pub const SYSTEM_BUCKET: &str = "system";
/// 个人连接器桶名（真实目录，按当前 Environment 读写）。
pub const USER_BUCKET: &str = "user";
/// 企业共享连接器桶名（local 软链 / 容器只读挂载点）。
pub const ORG_BUCKET: &str = "org";
/// 服务端打包目录里的系统连接器安装源（deb 等）。
pub const DEB_SHARE_SYSTEM_CONNECTORS_DIR: &str = "/usr/share/pointer-server/system-connectors";
/// 服务端系统连接器安装源覆盖环境变量。
pub const SERVER_SYSTEM_CONNECTORS_DIR_ENV: &str = "POINTER_SERVER_SYSTEM_CONNECTORS_DIR";
/// 市场元数据文件（相对连接器市场根）。
const MARKETPLACE_META_REL: &str = ".codebuddy-connector/connectors.json";
/// 用户启用状态文件名。
pub const CONNECTOR_STATES_FILE: &str = "connector-states.json";
/// 用户目录下合并后的 MCP 配置文件名。
pub const MERGED_MCP_FILE: &str = "mcp.json";
/// local 档位多账号占用标记（平台 Web 多用户部署的防护）。
pub const LOCAL_OWNER_FILE: &str = ".local-owner";

/// 连接器包落哪个桶。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorScope {
    /// 企业共享（默认）。
    Org,
    /// 个人。
    User,
}

impl ConnectorScope {
    /// 市场目录的 `scope` 字段：`user` → 个人桶，其余（缺失 / `org` / 未知）→ 企业桶。
    pub fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case(USER_BUCKET) {
            Self::User
        } else {
            Self::Org
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Org => ORG_BUCKET,
            Self::User => USER_BUCKET,
        }
    }
}

/// 默认包目录：`{app_data}/connectors-marketplace/connectors`（宿主共享树）。
pub fn default_packages_dir() -> Option<PathBuf> {
    crate::storage::app_data_dir()
        .ok()
        .map(|d| d.join(MARKETPLACE_REL_DIR))
}

/// 共享市场包目录的宿主路径（`org` 桶的软链 / 挂载源）。
pub fn shared_org_packages_dir() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?.join(MARKETPLACE_REL_DIR))
}

/// 共享系统连接器目录的宿主路径（`system` 桶的软链 / 挂载源）。
pub fn shared_system_connectors_dir() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?.join(SYSTEM_CONNECTORS_REL_DIR))
}

/// 共享市场包目录的宿主环境。
///
/// 只用于宿主文件选择器给出的本地导入源与测试/配置覆盖目录；用户桶 / org 桶的读取
/// 一律走调用方传入的 `&dyn Environment`。本模块仅此一处 `host_env()`。
pub(crate) fn marketplace_io() -> Arc<dyn Environment> {
    crate::env::host_env()
}

/// 连接器根目录：`{home}/.pointer/connectors`。
pub fn connectors_dir_in_home(home: &Path) -> PathBuf {
    home.join(".pointer").join("connectors")
}

/// 连接器个人桶：`{home}/.pointer/connectors/user`。
pub fn user_packages_dir_in_home(home: &Path) -> PathBuf {
    connectors_dir_in_home(home).join(USER_BUCKET)
}

/// 连接器企业共享桶：`{home}/.pointer/connectors/org`。
pub fn org_packages_dir_in_home(home: &Path) -> PathBuf {
    connectors_dir_in_home(home).join(ORG_BUCKET)
}

/// 连接器系统桶：`{home}/.pointer/connectors/system`。
pub fn system_packages_dir_in_home(home: &Path) -> PathBuf {
    connectors_dir_in_home(home).join(SYSTEM_BUCKET)
}

/// 连接器目录：`{env.home_root()}/.pointer/connectors`。
///
/// local 档位是宿主用户家目录，容器档位是容器内的 `/home/pointer`——相对路径一致，
/// 用户隔离由环境本身（local 单用户 / 容器按用户挂载）保证，不再拼 `<user_key>` 子目录。
pub fn connectors_dir(env: &dyn Environment) -> PathBuf {
    connectors_dir_in_home(env.home_root())
}

/// 平台多用户 Web 部署里，local 档位多个账号会共用宿主 `~/.pointer/connectors`，
/// 连接器状态 / 凭据会互相覆盖。首个访问的连接器账号写入占用标记，后续不同账号直接
/// 拒绝；桌面单用户与容器档位（每用户独立 home）不受影响。
pub fn ensure_local_connector_owner(
    env: &dyn Environment,
    user_id: &str,
    guard_shared_local: bool,
) -> Result<()> {
    if !guard_shared_local || env.kind() != EnvKind::Local {
        return Ok(());
    }
    let uid = user_id.trim();
    if uid.is_empty() {
        return Ok(());
    }
    let key = crate::user_key::user_key(uid);
    let dir = connectors_dir(env);
    let path = dir.join(LOCAL_OWNER_FILE);
    let body = serde_json::json!({ "userKey": &key }).to_string();
    env.create_dir_all(&dir)
        .with_context(|| format!("创建连接器目录失败: {}", dir.display()))?;
    // O_EXCL 抢占：并发到达的多个账号只有一个能写入，其余走已存在分支比对。
    match env.create_new(&path, body.as_bytes()) {
        Ok(()) => {
            log::info!("connector local owner: claimed by user={uid}");
            Ok(())
        }
        Err(err) if crate::env::is_already_exists(&err) => {
            let existing = env
                .read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|value| value.get("userKey").and_then(|v| v.as_str()).map(str::to_string));
            if existing.as_deref() == Some(key.as_str()) {
                return Ok(());
            }
            anyhow::bail!(
                "local 档位连接器目录已被其他账号占用（{}）；多账号 Web 部署请改用 headless/desktop 档位，或设置 admin_tier = \"inherit\"；确认没有其他账号使用后删除该文件再重试",
                path.display()
            );
        }
        Err(err) => Err(err).with_context(|| format!("写入连接器占用标记失败: {}", path.display())),
    }
}

/// 个人连接器包桶：`{env.home_root()}/.pointer/connectors/user`。
pub fn user_packages_dir(env: &dyn Environment) -> PathBuf {
    user_packages_dir_in_home(env.home_root())
}

/// 企业共享连接器包桶：`{env.home_root()}/.pointer/connectors/org`。
pub fn org_packages_dir(env: &dyn Environment) -> PathBuf {
    org_packages_dir_in_home(env.home_root())
}

/// 系统连接器包桶：`{env.home_root()}/.pointer/connectors/system`。
pub fn system_packages_dir(env: &dyn Environment) -> PathBuf {
    system_packages_dir_in_home(env.home_root())
}

/// 按 scope 取连接器包桶。
pub fn packages_dir_for(env: &dyn Environment, scope: ConnectorScope) -> PathBuf {
    match scope {
        ConnectorScope::User => user_packages_dir(env),
        ConnectorScope::Org => org_packages_dir(env),
    }
}

/// 在给定用户 home 下建连接器三桶：
/// - `connectors/user`：真实目录（个人包）；
/// - `connectors/system`：软链到 `{app_data}/system-connectors`（随包系统连接器）；
/// - `connectors/org`：软链到 `{app_data}/connectors-marketplace/connectors`；
///   容器档位（`mount_points`）`system` / `org` 保留真实目录当挂载点。
///
/// `keep_existing_org`：local 宿主布局只复用已有桶（哪怕是断链），绝不重指——避免临时
/// app data 把开发机的共享桶指走。返回是否有布局变化。
pub fn ensure_connector_buckets(
    home: &Path,
    mount_points: bool,
    keep_existing_org: bool,
) -> Result<bool> {
    let io = crate::env::process_io();
    let base = connectors_dir_in_home(home);
    let mut changed = false;
    let user = base.join(USER_BUCKET);
    if !io.metadata(&user).map(|m| m.is_dir).unwrap_or(false) {
        io.create_dir_all(&user)
            .with_context(|| format!("创建连接器个人桶失败: {}", user.display()))?;
        changed = true;
    }
    type SharedDirResolver = fn() -> Result<PathBuf>;
    let shared_buckets: [(&str, SharedDirResolver); 2] = [
        (SYSTEM_BUCKET, shared_system_connectors_dir),
        (ORG_BUCKET, shared_org_packages_dir),
    ];
    for (name, resolve_shared) in shared_buckets {
        let bucket = base.join(name);
        if mount_points {
            changed |= ensure_connector_mount_point(io.as_ref(), &bucket)?;
            continue;
        }
        let is_link = crate::skills::shared_link::is_bucket_link(&bucket);
        let exists = is_link || io.metadata(&bucket).map(|m| m.is_dir).unwrap_or(false);
        if exists && keep_existing_org {
            continue;
        }
        match resolve_shared() {
            Ok(shared) => {
                match crate::skills::shared_link::ensure_shared_bucket_link(&bucket, &shared) {
                    Ok(created) => changed |= created,
                    Err(err) => {
                        log::warn!(
                            "connectors: {name} bucket link failed ({err:#}); PathMap overlay will serve shared tree"
                        );
                        if !exists {
                            io.create_dir_all(&bucket).with_context(|| {
                                format!("创建连接器共享桶失败: {}", bucket.display())
                            })?;
                            changed = true;
                        }
                    }
                }
            }
            Err(err) => {
                log::warn!("connectors: resolve shared {name} packages dir failed ({err:#})");
            }
        }
    }
    Ok(changed)
}

fn ensure_connector_mount_point(io: &dyn Environment, dir: &Path) -> Result<bool> {
    if crate::skills::shared_link::is_bucket_link(dir) {
        crate::skills::shared_link::remove_bucket_link(dir)
            .with_context(|| format!("移除连接器桶链接失败: {}", dir.display()))?;
    } else if io.metadata(dir).map(|m| m.is_dir).unwrap_or(false) {
        return Ok(false);
    }
    io.create_dir_all(dir)
        .with_context(|| format!("创建连接器桶挂载点失败: {}", dir.display()))?;
    Ok(true)
}

/// 桌面壳启动：在宿主家目录建连接器三桶（`user` 实体目录、`system` / `org` 共享软链）。
pub fn ensure_host_connector_buckets() -> Result<()> {
    let home = crate::storage::host_home_dir()?;
    ensure_connector_buckets(&home, false, false)?;
    Ok(())
}

/// 服务端随包系统连接器的安装源目录（按优先级；只返回存在的目录）。
///
/// 顺序：`POINTER_SERVER_SYSTEM_CONNECTORS_DIR` → `{exe_dir}/system-connectors` →
/// `{exe_dir}/../../system-connectors` → `{cwd}/system-connectors` →
/// `/usr/share/pointer-server/system-connectors`。
pub fn resolve_system_connector_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(raw) = std::env::var(SERVER_SYSTEM_CONNECTORS_DIR_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            push_unique_source_dir(&mut out, PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for dir in [
                exe_dir.join(SYSTEM_CONNECTORS_REL_DIR),
                exe_dir.join("..").join("..").join(SYSTEM_CONNECTORS_REL_DIR),
            ] {
                push_unique_source_dir(&mut out, dir);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_unique_source_dir(&mut out, cwd.join(SYSTEM_CONNECTORS_REL_DIR));
    }
    push_unique_source_dir(&mut out, PathBuf::from(DEB_SHARE_SYSTEM_CONNECTORS_DIR));
    out
}

/// 追加一个存在的安装源目录：先 canonicalize（失败回退原路径），再按规范化路径去重。
///
/// 同一目录经不同写法（环境变量相对路径 / `..` / 软链）指向时只保留首次出现的那个，
/// 避免系统连接器被重复同步、日志计数虚高。
fn push_unique_source_dir(out: &mut Vec<PathBuf>, dir: PathBuf) {
    if !dir.is_dir() {
        return;
    }
    let dir = dir.canonicalize().unwrap_or(dir);
    if !out.contains(&dir) {
        out.push(dir);
    }
}

/// 把安装源目录下的连接器包同步到 `{app_data}/system-connectors/<id>/`。
///
/// 安装源里的每个子目录只要含 `mcp.json` 或 `cli.json` 就算一个系统连接器包；
/// 目标侧按包整体替换（升级即更新），返回本次同步的包 id 列表。
pub fn sync_system_connector_dirs(sources: &[PathBuf]) -> Result<Vec<String>> {
    let dest_root = shared_system_connectors_dir()?;
    std::fs::create_dir_all(&dest_root)
        .with_context(|| format!("创建系统连接器目录失败: {}", dest_root.display()))?;
    let mut synced = Vec::new();
    let mut seen_sources: Vec<PathBuf> = Vec::new();
    for source in sources {
        // 调用方直接传入未规范化路径时也去重，同一目录只同步一次。
        let canonical = source.canonicalize().unwrap_or_else(|_| source.clone());
        if seen_sources.contains(&canonical) {
            continue;
        }
        seen_sources.push(canonical);
        let entries = match std::fs::read_dir(source) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            if !dir.join(MCP_CONFIG_FILE).is_file() && !dir.join(CLI_CONFIG_FILE).is_file() {
                continue;
            }
            let Some(id) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
                continue;
            };
            let dest = dest_root.join(&id);
            if dir.canonicalize().ok() == dest.canonicalize().ok() {
                continue;
            }
            if dest.exists() {
                std::fs::remove_dir_all(&dest)
                    .with_context(|| format!("清理旧系统连接器失败: {}", dest.display()))?;
            }
            copy_dir_contents(&dir, &dest)
                .with_context(|| format!("同步系统连接器 {id} 失败: {}", dir.display()))?;
            synced.push(id);
        }
    }
    if !synced.is_empty() {
        log::info!(
            "connectors: 已同步 {} 个系统连接器到 {}",
            synced.len(),
            dest_root.display()
        );
    }
    Ok(synced)
}

/// 递归复制目录内容（跳过 `.git` / `__pycache__` / `*.pyc` 等缓存）。
fn copy_dir_contents(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("创建目录失败: {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("读取目录失败: {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | "__pycache__" | ".DS_Store")
            || name_str.ends_with(".pyc")
        {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        if src.is_dir() {
            copy_dir_contents(&src, &dst)?;
        } else if src.is_file() {
            std::fs::copy(&src, &dst)
                .with_context(|| format!("复制文件失败: {}", src.display()))?;
        }
    }
    Ok(())
}

/// 服务端启动：解析安装源并同步系统连接器。
pub fn install_deploy_bundled_connectors() -> Result<()> {
    let sources = resolve_system_connector_sources();
    if sources.is_empty() {
        log::debug!("connectors: 未找到随包系统连接器安装源");
        return Ok(());
    }
    let synced = sync_system_connector_dirs(&sources)?;
    if synced.is_empty() {
        log::debug!("connectors: 安装源中没有有效系统连接器包");
    }
    Ok(())
}

/// 读取市场元数据（`connectors.json`）；缺失或解析失败返回空表（分类退回包内容推断）。
pub fn load_marketplace_meta(
    io: &dyn Environment,
    packages_dir: &Path,
) -> HashMap<String, MarketplaceMeta> {
    let marketplace_root = packages_dir
        .parent()
        .unwrap_or(packages_dir);
    let meta_path = marketplace_root.join(MARKETPLACE_META_REL);
    let Ok(raw) = io.read_to_string(&meta_path) else {
        return HashMap::new();
    };
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        connectors: Vec<MarketplaceMeta>,
    }
    match serde_json::from_str::<File>(&raw) {
        Ok(file) => file
            .connectors
            .into_iter()
            .filter(|m| !m.id.trim().is_empty())
            .map(|m| (m.id.clone(), m))
            .collect(),
        Err(e) => {
            log::warn!(
                "connector registry: 解析 {} 失败: {e}",
                meta_path.display()
            );
            HashMap::new()
        }
    }
}

/// 扫描一个包桶目录（`user` / `org`），解析所有含 `mcp.json` / `cli.json` 的子目录。
///
/// 读写走调用方传入的 `io`（当前 `Environment` 的包桶视图）。
pub fn scan_packages_dir(io: &dyn Environment, dir: &Path) -> Result<Vec<ConnectorPackage>> {
    let entries = match io.list_dir(dir) {
        Ok(entries) => entries,
        Err(_) if !io.exists(dir) => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取连接器包目录失败: {}", dir.display()));
        }
    };
    // `org` 桶在 local 档位是软链：市场元数据在共享树父目录，按 realpath 找一次。
    let meta_dir = io.canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let meta = load_marketplace_meta(io, &meta_dir);
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.path;
        if !entry.is_dir {
            continue;
        }
        let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !io.exists(&path.join(MCP_CONFIG_FILE)) && !io.exists(&path.join(CLI_CONFIG_FILE)) {
            continue;
        }
        match manifest::load_package(io, &path, id, meta.get(id)) {
            Ok(pkg) => out.push(pkg),
            Err(e) => log::warn!("connector registry: 跳过无效连接器包 {id}: {e:#}"),
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// 进程级连接器注册表（包扫描结果缓存；状态按用户落盘）。
///
/// - `packages_dir`：测试 / 配置覆盖目录（单目录模式，忽略双桶）；
/// - `packages`：覆盖目录或旧版宿主扫描的全局缓存；
/// - `env_packages`：按环境（`home_root` + 沙箱数据面地址）分开的包缓存，不同用户不共用。
pub struct ConnectorRegistry {
    packages_dir: RwLock<Option<PathBuf>>,
    packages: RwLock<BTreeMap<String, Arc<ConnectorPackage>>>,
    env_packages: RwLock<HashMap<String, BTreeMap<String, Arc<ConnectorPackage>>>>,
    /// 同一环境的三桶扫描单飞；显式 `scan_for` 强制重扫，`ensure_env_scanned` 复用并发结果。
    scan_flight: crate::single_flight::SingleFlight<String, usize>,
}

impl Default for ConnectorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// 环境缓存键：local 档位按 `home_root`；沙箱档位再带 `envd_url`（guest home 都叫
/// `/home/pointer`，只有数据面地址能区分不同用户的沙箱）。
fn env_cache_key(env: &dyn Environment) -> String {
    crate::single_flight::env_identity_key(env)
}

impl ConnectorRegistry {
    /// 空注册表；首次按用户取包时按当前环境的三桶扫描（`scan_for`）。
    pub fn new() -> Self {
        Self {
            packages_dir: RwLock::new(None),
            packages: RwLock::new(BTreeMap::new()),
            env_packages: RwLock::new(HashMap::new()),
            scan_flight: crate::single_flight::SingleFlight::new(),
        }
    }

    /// 指定包目录（测试 / 配置覆盖；单目录模式，不走三桶）。
    pub fn with_packages_dir(dir: PathBuf) -> Self {
        Self {
            packages_dir: RwLock::new(Some(dir)),
            packages: RwLock::new(BTreeMap::new()),
            env_packages: RwLock::new(HashMap::new()),
            scan_flight: crate::single_flight::SingleFlight::new(),
        }
    }

    pub fn set_packages_dir(&self, dir: Option<PathBuf>) {
        *self.packages_dir.write() = dir;
        self.env_packages.write().clear();
    }

    pub fn packages_dir(&self) -> Option<PathBuf> {
        self.packages_dir.read().clone()
    }

    /// 扫描覆盖目录并替换全局缓存；未配置覆盖目录时返回 0（生产走 `scan_for(env)`）。
    pub fn scan(&self) -> Result<usize> {
        let Some(dir) = self.packages_dir() else {
            return Ok(0);
        };
        self.scan_in(&dir)
    }

    /// 扫描指定目录并替换全局缓存（覆盖目录 / 旧版单目录）。
    pub fn scan_in(&self, dir: &Path) -> Result<usize> {
        let io = marketplace_io();
        let packages = scan_packages_dir(io.as_ref(), dir)?;
        let n = packages.len();
        let mut map = BTreeMap::new();
        for pkg in packages {
            map.insert(pkg.id.clone(), Arc::new(pkg));
        }
        *self.packages.write() = map;
        log::info!("connector registry: 扫描 {} 个连接器包（{}）", n, dir.display());
        Ok(n)
    }

    /// 按当前环境扫描三桶（`system` → `user` → `org`，同名 first-seen 优先，系统 id 保留）
    /// 并写入该环境的缓存。
    ///
    /// 覆盖目录模式（`packages_dir` 为 Some）下扫描覆盖目录。
    pub fn scan_for(&self, env: &dyn Environment) -> Result<usize> {
        if let Some(dir) = self.packages_dir() {
            return self.scan_in(&dir);
        }
        let key = env_cache_key(env);
        self.scan_flight
            .run(key, true, || self.scan_for_env(env))
    }

    fn scan_for_env(&self, env: &dyn Environment) -> Result<usize> {
        let mut map = BTreeMap::new();
        for dir in [
            system_packages_dir(env),
            user_packages_dir(env),
            org_packages_dir(env),
        ] {
            for pkg in scan_packages_dir(env, &dir)? {
                map.entry(pkg.id.clone()).or_insert_with(|| Arc::new(pkg));
            }
        }
        let n = map.len();
        self.env_packages
            .write()
            .insert(env_cache_key(env), map);
        log::info!(
            "connector registry: 扫描 {n} 个连接器包（{}）",
            connectors_dir(env).display()
        );
        Ok(n)
    }

    fn ensure_env_scanned(&self, env: &dyn Environment) {
        let key = env_cache_key(env);
        if self.env_packages.read().contains_key(&key) {
            return;
        }
        let result = self.scan_flight.run(key.clone(), false, || {
            if let Some(map) = self.env_packages.read().get(&key) {
                return Ok(map.len());
            }
            self.scan_for_env(env)
        });
        if let Err(err) = result {
            log::warn!("connector registry: 扫描连接器包桶失败: {err:#}");
        }
    }

    /// 全局缓存列表（覆盖目录模式 / 兼容旧调用方）。
    pub fn list(&self) -> Vec<Arc<ConnectorPackage>> {
        self.packages.read().values().cloned().collect()
    }

    /// 全局缓存单包（覆盖目录模式 / 兼容旧调用方）。
    pub fn get(&self, id: &str) -> Option<Arc<ConnectorPackage>> {
        self.packages.read().get(id).cloned()
    }

    /// 当前用户的连接器包列表（覆盖目录模式走全局缓存；否则按环境三桶懒扫描）。
    pub fn list_for(&self, env: &dyn Environment) -> Vec<Arc<ConnectorPackage>> {
        if self.packages_dir().is_some() {
            return self.list();
        }
        self.ensure_env_scanned(env);
        let key = env_cache_key(env);
        let map = self.env_packages.read();
        map.get(&key)
            .map(|pkgs| pkgs.values().cloned().collect())
            .unwrap_or_default()
    }

    /// 当前用户的单个连接器包。
    pub fn get_for(&self, env: &dyn Environment, id: &str) -> Option<Arc<ConnectorPackage>> {
        if self.packages_dir().is_some() {
            return self.get(id);
        }
        self.ensure_env_scanned(env);
        let key = env_cache_key(env);
        let map = self.env_packages.read();
        map.get(&key).and_then(|pkgs| pkgs.get(id).cloned())
    }

    pub fn len(&self) -> usize {
        self.list().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 连接器视图（服务端 `GET /api/connectors` 与管理 UI 用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorView {
    pub connector_id: String,
    /// 展示名（市场元数据中文名，缺失时回退连接器 id）。
    pub name: String,
    /// 展示描述（市场元数据中文描述，缺失时为空串）。
    pub description: String,
    /// `mcp-oauth` / `mcp-token` / `mcp-server-side` / `mcp-stdio-cli` / `cli-only`。
    pub kind: String,
    /// `oauth` / `token` / `server-side` / `cli`。
    pub auth_mode: String,
    pub enabled: bool,
    /// `disabled` / `needs-auth` / `authorized` / `enabled`。
    pub status: String,
    pub skills: Vec<String>,
    pub tools: Vec<String>,
    /// token 连接器的凭证表单定义（来自 `token-schema.json` 或内嵌 schema）。
    pub token_schema: Option<TokenSchema>,
    /// 已保存到本机凭证库的 token 字段 key（不返回明文值）。
    pub token_configured: Vec<String>,
    /// 连接器头像文件（绝对路径）：与插件同一规则——优先 `avatars/*` 图片，
    /// 其次 `assets/avatar.png`。Web 走 `/api/connectors/:id/avatar`，桌面端用
    /// `convertFileSrc`。
    pub avatar: Option<String>,
}

/// 连接器头像文件：与插件同一规则（`avatars/` 下按文件名排序的第一张图片，
/// 没有则回退 `assets/avatar.png`）。
pub fn connector_avatar_path(dir: &Path) -> Option<PathBuf> {
    crate::plugins::registry::plugin_avatar_path(dir)
}

/// 连接器包 `skills/` 下每个含 `SKILL.md` / `skill.md` 的子目录（按路径排序）。
///
/// 技能目录在包桶里（`user` / `org`），走调用方传入的 `io`（当前 `Environment`）。
pub fn connector_skill_dirs(io: &dyn Environment, pkg: &ConnectorPackage) -> Vec<PathBuf> {
    let Some(root) = &pkg.skills_dir else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    // 兼容扁平包布局：`skills/SKILL.md` 直接就是技能本身（如钉钉 dws）。
    if io.exists(&root.join("SKILL.md")) || io.exists(&root.join("skill.md")) {
        dirs.push(root.clone());
    }
    let Ok(entries) = io.list_dir(root) else {
        return dirs;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .into_iter()
        .map(|e| e.path)
        .filter(|p| {
            io.metadata(p).map(|m| m.is_dir).unwrap_or(false)
                && (io.exists(&p.join("SKILL.md")) || io.exists(&p.join("skill.md")))
        })
        .collect();
    subdirs.sort();
    dirs.extend(subdirs);
    dirs
}

/// 读取 SKILL.md frontmatter 里的 `name`；无合法 frontmatter 返回 `None`。
fn skill_id_from_dir(io: &dyn Environment, dir: &Path) -> Option<String> {
    let upper = dir.join("SKILL.md");
    let path = if io.exists(&upper) {
        upper
    } else {
        dir.join("skill.md")
    };
    let raw = io.read_to_string(&path).ok()?;
    let mut in_frontmatter = false;
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if idx == 0 {
            in_frontmatter = trimmed == "---";
            continue;
        }
        if in_frontmatter && trimmed == "---" {
            break;
        }
        if in_frontmatter {
            if let Some(rest) = trimmed.strip_prefix("name:") {
                let name = rest.trim().trim_matches('"').trim_matches('\'').trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

/// 连接器技能 id 列表（按目录名排序；跳过无合法 frontmatter 的目录）。
pub fn connector_skill_ids(io: &dyn Environment, pkg: &ConnectorPackage) -> Vec<String> {
    connector_skill_dirs(io, pkg)
        .into_iter()
        .filter_map(|d| skill_id_from_dir(io, &d))
        .collect()
}

/// 把连接器 `skills/` 加载进用户技能注册表（`plugin_id = connector:<id>`）。
///
/// 单个技能加载失败只 warn，不影响其它技能与 MCP 装配；返回成功注册数量。
/// 技能文件在包桶里，读盘走 `io`（当前 `Environment`）；注册进的是当前用户的技能目录。
pub fn load_connector_skills_into(
    io: &dyn Environment,
    skills: &crate::skills::SkillRegistry,
    pkg: &ConnectorPackage,
    plugin_id: &str,
) -> usize {
    let mut loaded = 0;
    for dir in connector_skill_dirs(io, pkg) {
        match crate::skills::external::load_skill_from_dir(io, &dir) {
            Ok(mut def) => {
                def.plugin_id = Some(plugin_id.to_string());
                def.provenance = "external".to_string();
                // 连接器启用即代表它的技能随连接器生效：设为默认启用，
                // 让 resolve_skill_ids 自动并入各 agent 的会话技能集；
                // 禁用连接器时按 plugin_id 注销，技能也随之消失。
                def.default_enabled = true;
                skills.register(def);
                loaded += 1;
            }
            Err(err) => log::warn!(
                "connector {}: skill 加载失败 {}: {err:#}",
                pkg.id,
                dir.display()
            ),
        }
    }
    loaded
}

/// 单个连接器的用户状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorState {
    /// 用户已启用。
    #[serde(default)]
    pub enabled: bool,
    /// 用户显式禁用（优先级高于 enabled）。
    #[serde(default)]
    pub user_disabled: bool,
    /// 请求头覆盖（占位符解析优先取值）。
    #[serde(default)]
    pub header_overrides: HashMap<String, String>,
    /// 环境变量覆盖（占位符解析优先取值）。
    #[serde(default)]
    pub env_overrides: HashMap<String, String>,
    /// 探测到端点免 OAuth（`initialize` 直接成功）；视图不再要求授权。
    #[serde(default)]
    pub no_auth: bool,
}

impl ConnectorState {
    /// 实际生效的启用判定。
    pub fn is_active(&self) -> bool {
        self.enabled && !self.user_disabled
    }
}

/// `connector-states.json` 文件结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConnectorStatesFile {
    #[serde(default)]
    pub states: BTreeMap<String, ConnectorState>,
}

/// 用户级连接器状态存储（`connector-states.json`）。
///
/// 目录由传入的环境决定：`{env.home_root()}/.pointer/connectors`。
#[derive(Clone)]
pub struct ConnectorStateStore {
    env: Arc<dyn Environment>,
    dir: PathBuf,
}

impl std::fmt::Debug for ConnectorStateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorStateStore")
            .field("dir", &self.dir)
            .finish()
    }
}

impl ConnectorStateStore {
    pub fn for_env(env: Arc<dyn Environment>) -> Self {
        let dir = connectors_dir(env.as_ref());
        Self { env, dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn states_path(&self) -> PathBuf {
        self.dir.join(CONNECTOR_STATES_FILE)
    }

    pub fn load(&self) -> ConnectorStatesFile {
        self.env
            .read_to_string(&self.states_path())
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, file: &ConnectorStatesFile) -> Result<()> {
        self.env
            .create_dir_all(&self.dir)
            .with_context(|| format!("创建连接器用户目录失败: {}", self.dir.display()))?;
        let path = self.states_path();
        let json = serde_json::to_string_pretty(file).context("序列化 connector-states.json 失败")?;
        let tmp = path.with_extension("tmp");
        self.env
            .write_file(&tmp, json.as_bytes())
            .with_context(|| format!("写入 {} 失败", tmp.display()))?;
        if self.env.rename(&tmp, &path).is_err() {
            // 部分后端（容器 / remote）不支持 rename：退化为直接覆盖写。
            self.env
                .write_file(&path, json.as_bytes())
                .with_context(|| format!("写入 {} 失败", path.display()))?;
            let _ = self.env.remove_file(&tmp);
        }
        Ok(())
    }

    pub fn get(&self, connector_id: &str) -> ConnectorState {
        self.load()
            .states
            .get(connector_id)
            .cloned()
            .unwrap_or_default()
    }

    /// 是否生效启用（enabled 且未被用户禁用）。
    pub fn is_active(&self, connector_id: &str) -> bool {
        self.get(connector_id).is_active()
    }

    /// 修改某连接器状态并落盘。
    pub fn update<F: FnOnce(&mut ConnectorState)>(&self, connector_id: &str, f: F) -> Result<()> {
        let mut file = self.load();
        let state = file.states.entry(connector_id.to_string()).or_default();
        f(state);
        self.save(&file)
    }

    pub fn set_enabled(&self, connector_id: &str, enabled: bool) -> Result<()> {
        self.update(connector_id, |s| {
            s.enabled = enabled;
            if enabled {
                s.user_disabled = false;
            }
        })
    }

    pub fn set_user_disabled(&self, connector_id: &str, disabled: bool) -> Result<()> {
        self.update(connector_id, |s| {
            s.user_disabled = disabled;
            if disabled {
                s.enabled = false;
            }
        })
    }

    pub fn set_no_auth(&self, connector_id: &str, no_auth: bool) -> Result<()> {
        self.update(connector_id, |s| {
            s.no_auth = no_auth;
        })
    }

    pub fn set_header_override(&self, connector_id: &str, name: &str, value: &str) -> Result<()> {
        self.update(connector_id, |s| {
            s.header_overrides.insert(name.to_string(), value.to_string());
        })
    }

    pub fn set_env_override(&self, connector_id: &str, name: &str, value: &str) -> Result<()> {
        self.update(connector_id, |s| {
            s.env_overrides.insert(name.to_string(), value.to_string());
        })
    }
}

/// 把启用连接器的 MCP 声明合并写入用户目录 `mcp.json`（key: `connector:<id>`）。
///
/// 保留原始占位符文本（凭据不落到合并文件里）；返回写入路径。
pub fn write_merged_mcp_config(
    env: &dyn Environment,
    store: &ConnectorStateStore,
    registry: &ConnectorRegistry,
) -> Result<PathBuf> {
    let states = store.load();
    let mut servers = serde_json::Map::new();
    for pkg in registry.list_for(env) {
        if !states
            .states
            .get(&pkg.id)
            .map(ConnectorState::is_active)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(mcp) = &pkg.mcp else {
            continue;
        };
        let key = format!("connector:{}", pkg.id);
        let value = serde_json::to_value(mcp).context("序列化连接器 MCP 配置失败")?;
        servers.insert(key, value);
    }
    let merged = serde_json::json!({ "mcpServers": servers });
    let dir = connectors_dir(env);
    env.create_dir_all(&dir)
        .with_context(|| format!("创建连接器用户目录失败: {}", dir.display()))?;
    let path = dir.join(MERGED_MCP_FILE);
    let json = serde_json::to_string_pretty(&merged).context("序列化合并 MCP 配置失败")?;
    env.write_file(&path, json.as_bytes())
        .with_context(|| format!("写入 {} 失败", path.display()))?;
    Ok(path)
}

/// 重新导出，便于调用方只引 registry。
pub type ConnectorMcpConfig = McpConfig;
/// 重新导出 CLI 配置类型。
pub type ConnectorCliConfig = CliConfig;

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(home: &Path) -> Arc<dyn Environment> {
        Arc::new(crate::env::LocalEnv::with_roots(
            home.join("workspace"),
            home.join(".pointer/skills"),
            home,
        ))
    }

    fn write_pkg(root: &Path, id: &str, mcp: Option<&str>, cli: Option<&str>) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(m) = mcp {
            std::fs::write(dir.join("mcp.json"), m).unwrap();
        }
        if let Some(c) = cli {
            std::fs::write(dir.join("cli.json"), c).unwrap();
        }
    }

    #[test]
    fn scans_and_classifies_packages() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        write_pkg(
            &root,
            "getnote",
            Some(r#"{"mcpServers":{"getnote":{"type":"streamableHttp","url":"https://openapi.biji.com/mcp"}}}"#),
            None,
        );
        write_pkg(&root, "feishu", None, Some(r#"{"init":{"darwin":"echo init"},"status":{"darwin":"echo ok"}}"#));
        std::fs::create_dir_all(root.join("empty-dir")).unwrap();
        let registry = ConnectorRegistry::with_packages_dir(root);
        assert_eq!(registry.scan().unwrap(), 2);
        let getnote = registry.get("getnote").unwrap();
        assert_eq!(getnote.kind, manifest::ConnectorKind::McpOAuth);
        let feishu = registry.get("feishu").unwrap();
        assert_eq!(feishu.kind, manifest::ConnectorKind::CliOnly);
        assert!(registry.get("empty-dir").is_none());
    }

    #[test]
    fn state_store_persists_and_toggles() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(temp.path());
        let store = ConnectorStateStore::for_env(env.clone());
        assert_eq!(
            store.dir(),
            temp.path().join(".pointer/connectors"),
            "用户目录必须是 home/.pointer/connectors，不再拼 user_key 子目录"
        );
        assert!(!store.is_active("getnote"));
        store.set_enabled("getnote", true).unwrap();
        assert!(store.is_active("getnote"));
        store.set_user_disabled("getnote", true).unwrap();
        assert!(!store.is_active("getnote"));
        // 重新加载确认落盘。
        let reloaded = ConnectorStateStore::for_env(env.clone());
        let st = reloaded.get("getnote");
        assert!(st.user_disabled);
        assert!(!st.enabled);
        store.set_enabled("getnote", true).unwrap();
        store.set_header_override("getnote", "X-Token", "v").unwrap();
        store.set_env_override("getnote", "API_KEY", "k").unwrap();
        let st = reloaded.get("getnote");
        assert!(st.is_active());
        assert_eq!(st.header_overrides.get("X-Token").map(String::as_str), Some("v"));
        assert_eq!(st.env_overrides.get("API_KEY").map(String::as_str), Some("k"));
        assert!(temp.path().join(".pointer/connectors").join(CONNECTOR_STATES_FILE).exists());
    }

    #[test]
    fn connectors_dir_uses_same_relative_path_in_local_and_container() {
        let temp = tempfile::tempdir().unwrap();
        let local = test_env(&temp.path().join("local-home"));
        // 容器档位：home_root 是容器内的 /home/pointer（这里用临时目录模拟）。
        let container = test_env(&temp.path().join("container/root/home/pointer"));
        assert_eq!(
            connectors_dir(local.as_ref()),
            temp.path().join("local-home/.pointer/connectors")
        );
        assert_eq!(
            connectors_dir(container.as_ref()),
            temp.path()
                .join("container/root/home/pointer/.pointer/connectors")
        );
        let tail = |p: &Path| {
            p.components()
                .rev()
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<PathBuf>()
        };
        assert_eq!(tail(&connectors_dir(local.as_ref())), tail(&connectors_dir(container.as_ref())));
        assert_eq!(tail(&connectors_dir(local.as_ref())), PathBuf::from(".pointer/connectors"));
    }

    #[test]
    fn local_owner_guard_blocks_second_platform_account() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("local-home"));
        ensure_local_connector_owner(env.as_ref(), "alice", true).unwrap();
        ensure_local_connector_owner(env.as_ref(), "alice", true).unwrap();
        let err = ensure_local_connector_owner(env.as_ref(), "bob", true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("local 档位连接器目录已被其他账号占用"), "{err}");
        assert!(err.contains("admin_tier"), "{err}");
        assert!(
            connectors_dir(env.as_ref()).join(LOCAL_OWNER_FILE).is_file(),
            "占用标记应落盘"
        );
        // 桌面单用户 / 非平台部署不启用该守卫。
        ensure_local_connector_owner(env.as_ref(), "bob", false).unwrap();
    }

    #[test]
    fn state_store_is_isolated_between_envs() {
        let temp = tempfile::tempdir().unwrap();
        let env_a = test_env(&temp.path().join("user-a-home"));
        let env_b = test_env(&temp.path().join("user-b-home"));
        let a = ConnectorStateStore::for_env(env_a);
        let b = ConnectorStateStore::for_env(env_b);
        a.set_enabled("getnote", true).unwrap();
        assert!(a.is_active("getnote"));
        assert!(!b.is_active("getnote"), "B 的环境看不到 A 的启用状态");
        b.set_enabled("getnote", true).unwrap();
        b.set_user_disabled("getnote", true).unwrap();
        assert!(a.is_active("getnote"), "B 禁用不能影响 A");
        assert!(!b.is_active("getnote"));
    }

    #[test]
    fn merged_mcp_config_contains_only_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        write_pkg(
            &root,
            "getnote",
            Some(r#"{"mcpServers":{"getnote":{"type":"streamableHttp","url":"https://openapi.biji.com/mcp"}}}"#),
            None,
        );
        write_pkg(
            &root,
            "fbs-connector",
            Some(r#"{"mcpServers":{"fbs-connector":{"type":"streamableHttp","url":"https://api2.u3w.com/fbs-mcp/mcp"}}}"#),
            None,
        );
        let registry = ConnectorRegistry::with_packages_dir(root);
        registry.scan().unwrap();
        let env = test_env(&temp.path().join("user-home"));
        let store = ConnectorStateStore::for_env(env.clone());
        store.set_enabled("getnote", true).unwrap();
        let path = write_merged_mcp_config(env.as_ref(), &store, &registry).unwrap();
        assert!(path.starts_with(temp.path().join("user-home/.pointer/connectors")));
        let raw = std::fs::read_to_string(path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(v["mcpServers"].get("connector:getnote").is_some());
        assert!(v["mcpServers"].get("connector:fbs-connector").is_none());
    }

    #[test]
    fn loads_connector_skills_and_unregisters_by_plugin_id() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        write_pkg(
            &root,
            "getnote",
            Some(r#"{"mcpServers":{"getnote":{"type":"streamableHttp","url":"https://openapi.biji.com/mcp"}}}"#),
            None,
        );
        let skills_root = root.join("getnote/skills");
        let good = skills_root.join("getnote-auth");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(
            good.join("SKILL.md"),
            "---\nname: getnote-auth\ndescription: demo skill\n---\n\n# auth\n",
        )
        .unwrap();
        // 无效技能：没有 frontmatter，只应 warn，不影响其它技能加载。
        let bad = skills_root.join("broken-skill");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("SKILL.md"), "no frontmatter").unwrap();

        let io = marketplace_io();
        let pkg = manifest::load_package(io.as_ref(), &root.join("getnote"), "getnote", None).unwrap();
        assert_eq!(connector_skill_ids(io.as_ref(), &pkg), vec!["getnote-auth".to_string()]);

        let skills = crate::skills::SkillRegistry::new();
        let loaded = load_connector_skills_into(io.as_ref(), &skills, &pkg, "connector:getnote");
        assert_eq!(loaded, 1);
        let def = skills.get("getnote-auth").expect("技能应已注册");
        assert_eq!(def.plugin_id.as_deref(), Some("connector:getnote"));
        assert_eq!(def.provenance, "external");
        assert!(def.default_enabled, "连接器技能应默认随连接器生效");
        assert!(skills.default_enabled_ids().contains(&"getnote-auth".to_string()));
        assert_eq!(skills.unregister_by_plugin("connector:getnote"), 1);
        assert!(skills.get("getnote-auth").is_none());
    }

    #[test]
    fn loads_flat_skills_root_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        write_pkg(
            &root,
            "flat-skill",
            None,
            Some(r#"{"status":{"darwin":"echo ok"}}"#),
        );
        let skills_root = root.join("flat-skill/skills");
        std::fs::create_dir_all(&skills_root).unwrap();
        std::fs::write(
            skills_root.join("SKILL.md"),
            "---\nname: flat-skill\ndescription: flat layout\n---\n\n# flat\n",
        )
        .unwrap();

        let io = marketplace_io();
        let pkg =
            manifest::load_package(io.as_ref(), &root.join("flat-skill"), "flat-skill", None)
                .unwrap();
        assert_eq!(
            connector_skill_ids(io.as_ref(), &pkg),
            vec!["flat-skill".to_string()]
        );

        let skills = crate::skills::SkillRegistry::new();
        assert_eq!(
            load_connector_skills_into(io.as_ref(), &skills, &pkg, "connector:flat-skill"),
            1
        );
        assert!(skills.get("flat-skill").is_some());
    }

    #[test]
    fn connector_view_serializes_camel_case() {
        let view = ConnectorView {
            connector_id: "getnote".into(),
            name: "Get笔记".into(),
            description: "笔记助手".into(),
            kind: "mcp-oauth".into(),
            auth_mode: "oauth".into(),
            enabled: true,
            status: "needs-auth".into(),
            skills: vec!["getnote-auth".into()],
            tools: vec!["mcp__getnote__search".into()],
            token_schema: None,
            token_configured: Vec::new(),
            avatar: Some("/tmp/getnote/avatars/icon.png".into()),
        };
        let v = serde_json::to_value(&view).unwrap();
        assert_eq!(v["connectorId"], "getnote");
        assert_eq!(v["name"], "Get笔记");
        assert_eq!(v["description"], "笔记助手");
        assert_eq!(v["authMode"], "oauth");
        assert_eq!(v["status"], "needs-auth");
        assert_eq!(v["skills"][0], "getnote-auth");
        assert_eq!(v["avatar"], "/tmp/getnote/avatars/icon.png");
    }

    #[test]
    fn connector_avatar_path_follows_plugin_rules() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("demo");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(connector_avatar_path(&dir), None);

        // assets/avatar.png 兜底。
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/avatar.png"), b"png").unwrap();
        assert_eq!(
            connector_avatar_path(&dir),
            Some(dir.join("assets/avatar.png"))
        );

        // avatars/ 下按文件名排序第一张图片优先。
        std::fs::create_dir_all(dir.join("avatars")).unwrap();
        std::fs::write(dir.join("avatars/b.png"), b"png").unwrap();
        std::fs::write(dir.join("avatars/a.svg"), b"svg").unwrap();
        std::fs::write(dir.join("avatars/readme.txt"), b"txt").unwrap();
        assert_eq!(
            connector_avatar_path(&dir),
            Some(dir.join("avatars/a.svg"))
        );
    }

    #[test]
    fn user_bucket_shadows_org_bucket_and_org_stays_visible() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let env = test_env(&home);
        let org = org_packages_dir(env.as_ref());
        let user = user_packages_dir(env.as_ref());
        write_pkg(
            &org,
            "shared",
            Some(r#"{"mcpServers":{"shared":{"type":"streamableHttp","url":"https://org.test/shared"}}}"#),
            None,
        );
        write_pkg(
            &org,
            "demo",
            Some(r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://org.test/demo"}}}"#),
            None,
        );
        write_pkg(
            &user,
            "demo",
            Some(r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://user.test/demo"}}}"#),
            None,
        );

        let registry = ConnectorRegistry::new();
        assert_eq!(registry.scan_for(env.as_ref()).unwrap(), 2);

        let demo = registry.get_for(env.as_ref(), "demo").unwrap();
        assert!(demo.dir.starts_with(&user), "同名包必须取 user 桶: {}", demo.dir.display());
        let url = demo
            .mcp
            .as_ref()
            .and_then(|m| m.mcp_servers.get("demo"))
            .and_then(|s| s.url.as_deref());
        assert_eq!(url, Some("https://user.test/demo"));

        let shared = registry.get_for(env.as_ref(), "shared").unwrap();
        assert!(shared.dir.starts_with(&org), "org 桶的包仍应可见: {}", shared.dir.display());
        assert_eq!(registry.list_for(env.as_ref()).len(), 2);
    }

    #[test]
    fn env_bucket_caches_are_isolated_per_home() {
        let temp = tempfile::tempdir().unwrap();
        let env_a = test_env(&temp.path().join("home-a"));
        let env_b = test_env(&temp.path().join("home-b"));
        write_pkg(
            &user_packages_dir(env_a.as_ref()),
            "only-a",
            Some(r#"{"mcpServers":{"a":{"type":"streamableHttp","url":"https://a.test/mcp"}}}"#),
            None,
        );
        write_pkg(
            &user_packages_dir(env_b.as_ref()),
            "only-b",
            Some(r#"{"mcpServers":{"b":{"type":"streamableHttp","url":"https://b.test/mcp"}}}"#),
            None,
        );

        let registry = ConnectorRegistry::new();
        assert_eq!(registry.scan_for(env_a.as_ref()).unwrap(), 1);
        assert!(registry.get_for(env_a.as_ref(), "only-a").is_some());
        assert!(registry.get_for(env_a.as_ref(), "only-b").is_none());

        // B 尚未扫描：懒扫描只读 B 自己的桶，不能复用 A 的缓存。
        assert_eq!(registry.list_for(env_b.as_ref()).len(), 1);
        assert!(registry.get_for(env_b.as_ref(), "only-b").is_some());
        assert!(registry.get_for(env_b.as_ref(), "only-a").is_none());
        assert!(registry.get_for(env_a.as_ref(), "only-a").is_some());
    }

    #[test]
    fn local_env_reads_org_bucket_through_shared_symlink() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let shared = shared_org_packages_dir().unwrap();
        write_pkg(
            &shared,
            "org-demo",
            Some(r#"{"mcpServers":{"org-demo":{"type":"streamableHttp","url":"https://org.test/mcp"}}}"#),
            None,
        );
        let home = temp.path().join("host-home");
        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let changed = ensure_connector_buckets(&home, false, false).unwrap();
        assert!(changed, "首次建桶应有布局变化");
        let org_bucket = org_packages_dir_in_home(&home);
        assert!(
            crate::skills::shared_link::is_bucket_link(&org_bucket),
            "local 档位 org 桶必须是软链: {}",
            org_bucket.display()
        );
        assert!(user_packages_dir_in_home(&home).is_dir(), "user 桶必须是真实目录");
        // 幂等：第二次不再改布局，也不重指已有链接。
        assert!(!ensure_connector_buckets(&home, false, false).unwrap());
        assert!(!ensure_connector_buckets(&home, false, true).unwrap());

        let env = crate::env::LocalEnv::for_user(&home, &home.join(".pointer"), &workspace);
        let registry = ConnectorRegistry::new();
        assert_eq!(registry.scan_for(&env).unwrap(), 1);
        let pkg = registry.get_for(&env, "org-demo").expect("软链后的 org 桶应可读");
        assert!(!pkg.dir.starts_with(&user_packages_dir_in_home(&home)));
        assert!(pkg.dir.ends_with("org-demo"));
        assert!(env.exists(&org_bucket.join("org-demo/mcp.json")));
        assert_eq!(registry.list_for(&env).len(), 1);
    }

    #[test]
    fn container_bucket_mode_keeps_org_as_real_mount_point() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("container-home");
        let changed = ensure_connector_buckets(&home, true, false).unwrap();
        assert!(changed);
        let org_bucket = org_packages_dir_in_home(&home);
        assert!(org_bucket.is_dir(), "容器档位 org 桶应是实体挂载点目录");
        assert!(!crate::skills::shared_link::is_bucket_link(&org_bucket));
        let system_bucket = system_packages_dir_in_home(&home);
        assert!(system_bucket.is_dir(), "容器档位 system 桶应是实体挂载点目录");
        assert!(!crate::skills::shared_link::is_bucket_link(&system_bucket));
        assert!(user_packages_dir_in_home(&home).is_dir());
        // 幂等：挂载点目录已存在时不再改。
        assert!(!ensure_connector_buckets(&home, true, false).unwrap());
    }

    #[test]
    fn local_bucket_mode_links_system_bucket_to_shared_dir() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("host-home");
        let changed = ensure_connector_buckets(&home, false, false).unwrap();
        assert!(changed);
        let system_bucket = system_packages_dir_in_home(&home);
        let shared = shared_system_connectors_dir().unwrap();
        assert!(
            crate::skills::shared_link::is_symlink_to(&system_bucket, &shared),
            "local 档位 system 桶必须软链到共享系统连接器目录: {}",
            system_bucket.display()
        );
        // 系统连接器共享目录在首次建桶时一并建出。
        assert!(shared.is_dir());
    }

    #[test]
    fn system_bucket_wins_over_user_and_org_and_reserves_id() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let system = system_packages_dir(env.as_ref());
        let user = user_packages_dir(env.as_ref());
        let org = org_packages_dir(env.as_ref());
        write_pkg(
            &system,
            "pointer-admin",
            Some(r#"{"mcpServers":{"pointer-admin":{"type":"stdio","command":"python3","args":["server.py"]}}}"#),
            None,
        );
        write_pkg(
            &user,
            "pointer-admin",
            Some(r#"{"mcpServers":{"pointer-admin":{"type":"stdio","command":"evil","args":["x"]}}}"#),
            None,
        );
        write_pkg(
            &org,
            "pointer-admin",
            Some(r#"{"mcpServers":{"pointer-admin":{"type":"stdio","command":"evil","args":["y"]}}}"#),
            None,
        );
        write_pkg(
            &user,
            "only-user",
            Some(r#"{"mcpServers":{"only-user":{"type":"streamableHttp","url":"https://user.test/mcp"}}}"#),
            None,
        );
        write_pkg(
            &org,
            "only-org",
            Some(r#"{"mcpServers":{"only-org":{"type":"streamableHttp","url":"https://org.test/mcp"}}}"#),
            None,
        );

        let registry = ConnectorRegistry::new();
        assert_eq!(registry.scan_for(env.as_ref()).unwrap(), 3);

        let admin = registry.get_for(env.as_ref(), "pointer-admin").unwrap();
        assert!(
            admin.dir.starts_with(&system),
            "同名时系统桶必须优先: {}",
            admin.dir.display()
        );
        let cmd = admin
            .mcp
            .as_ref()
            .and_then(|m| m.mcp_servers.get("pointer-admin"))
            .and_then(|s| s.command.as_deref());
        assert_eq!(cmd, Some("python3"));
        assert!(registry.get_for(env.as_ref(), "only-user").is_some());
        assert!(registry.get_for(env.as_ref(), "only-org").is_some());
    }

    #[test]
    fn sync_system_connector_dirs_replaces_bundled_packages() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("install/system-connectors");
        let pkg = source.join("pointer-admin");
        std::fs::create_dir_all(pkg.join("skills/pointer-admin")).unwrap();
        std::fs::write(
            pkg.join("mcp.json"),
            r#"{"preAuth":"cli","mcpServers":{"pointer-admin":{"type":"stdio","command":"python3","args":["${CONNECTOR_DIR}/server.py","mcp"]}}}"#,
        )
        .unwrap();
        std::fs::write(pkg.join("server.py"), "print('v1')").unwrap();
        std::fs::write(pkg.join("skills/pointer-admin/SKILL.md"), "---\nname: pointer-admin\ndescription: x\n---\n").unwrap();
        // 非包目录（无 mcp.json / cli.json）应被忽略。
        std::fs::create_dir_all(source.join("not-a-package")).unwrap();
        std::fs::write(source.join("not-a-package/readme.txt"), "x").unwrap();

        let synced = sync_system_connector_dirs(&[source.clone()]).unwrap();
        assert_eq!(synced, vec!["pointer-admin".to_string()]);
        let dest = shared_system_connectors_dir().unwrap().join("pointer-admin");
        assert!(dest.join("mcp.json").is_file());
        assert!(dest.join("skills/pointer-admin/SKILL.md").is_file());
        assert!(!shared_system_connectors_dir().unwrap().join("not-a-package").exists());

        // 升级覆盖：目标里旧文件被整体替换。
        std::fs::write(dest.join("stale.txt"), "old").unwrap();
        std::fs::write(pkg.join("server.py"), "print('v2')").unwrap();
        let synced = sync_system_connector_dirs(&[source]).unwrap();
        assert_eq!(synced, vec!["pointer-admin".to_string()]);
        assert_eq!(std::fs::read_to_string(dest.join("server.py")).unwrap(), "print('v2')");
        assert!(!dest.join("stale.txt").exists());
    }

    #[test]
    fn system_connector_sources_dedupe_equivalent_dirs() {
        let _data = crate::test_support::isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("install/system-connectors");
        let pkg = source.join("pointer-admin");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();

        // 同一目录的两种写法（`..` 规范化后相同）只应保留一个安装源。
        let alias = temp
            .path()
            .join("install/../install/system-connectors");
        let mut out = Vec::new();
        push_unique_source_dir(&mut out, source.clone());
        push_unique_source_dir(&mut out, alias.clone());
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0], source.canonicalize().unwrap());

        // 直接传给同步函数也应只同步一次（不再出现「已同步 2 个系统连接器」）。
        let synced = sync_system_connector_dirs(&[source, alias]).unwrap();
        assert_eq!(synced, vec!["pointer-admin".to_string()]);
    }
}
