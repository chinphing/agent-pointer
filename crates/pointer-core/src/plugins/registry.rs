//! PluginRegistry：发现 / 解析 / 授权 / 状态机（设计稿 §4.5）。
//!
//! 状态机：
//! ```text
//! discovered → parsed → validated → (用户授权) → enabled
//!                                       ↓ 校验失败
//!                                    rejected（UI 显示原因）
//! enabled → disabled（用户关闭 / 版本不兼容）
//! 任意状态 → uninstalled
//! ```
//!
//! 安全铁律：发现 ≠ 执行（扫描只读 manifest，不启动进程）；授权留痕
//! （首次启用记录 manifest + 文件清单哈希，任何哈希变化需重新授权）；
//! 插件工具与内置工具同一审批链路（由 [`crate::plugins::tool_provider`] 与
//! `ToolRegistry` 保证）。

use crate::plugins::manifest::{self, PluginManifest};
use crate::plugins::{
    discover_plugin_dirs, fingerprint_plugin_files, load_manifest, sha256_hex, PluginScope,
};
use anyhow::{anyhow, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 插件状态机状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    /// 已发现、已解析、已校验，但用户尚未授权。
    Discovered,
    /// 解析/校验失败（UI 显示原因）。
    Rejected(String),
    /// 已授权且启用。
    Enabled,
    /// 已授权但用户关闭。
    Disabled,
    /// manifest 或文件清单哈希变化，需重新授权（防投毒）。
    NeedsReauth,
}

/// 单个插件的完整运行时记录（内存态，由 `scan` 刷新）。
#[derive(Debug, Clone)]
pub struct PluginRecord {
    pub id: String,
    /// 插件根目录（含 `pointer-plugin.toml`）。
    pub dir: PathBuf,
    /// 作用域：`User` = `{home}/.pointer/plugins/{user,org,system}`；
    /// `Workspace` = `<workspace>/.pointer/plugins`；
    /// `Server` = `{app_data}/server-plugins`（只读，不进用户树）。
    pub scope: PluginScope,
    pub manifest: PluginManifest,
    pub status: PluginStatus,
    /// `pointer-plugin.toml` 内容哈希。
    pub manifest_hash: String,
    /// 能力单元文件清单哈希（相对路径 → sha256）。
    pub fingerprint: HashMap<String, String>,
    pub authorized: bool,
    pub enabled: bool,
}

impl PluginRecord {
    /// `true` = 用户级 `~/.pointer/plugins`；`false` = 工作区级 / 服务端级。
    ///
    /// 兼容视图：前端与 Tauri 命令仍读这个布尔，真相来源是 [`Self::scope`]。
    pub fn is_user_level(&self) -> bool {
        self.scope.is_user_level()
    }
}

/// 持久化授权记录（该用户 home 下的 `.pointer/plugin-auth.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct AuthEntry {
    pub(crate) dir: String,
    pub(crate) manifest_hash: String,
    pub(crate) fingerprint: HashMap<String, String>,
    pub(crate) enabled: bool,
    pub(crate) enabled_at_ms: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct AuthStore {
    #[serde(default)]
    pub(crate) plugins: HashMap<String, AuthEntry>,
}

#[derive(Default)]
pub struct PluginRegistry {
    /// 范围 id → 插件 id → 记录。扫描只替换当前用户这一桶。
    inner: RwLock<HashMap<String, HashMap<String, PluginRecord>>>,
    /// 服务端作用域插件（进程级，不属于任何用户）。只读：不授权、不启停。
    server: RwLock<HashMap<String, PluginRecord>>,
    /// 服务端插件目录覆盖（测试用；默认 `[plugins] server_dir` 或 `{app_data}/server-plugins`）。
    server_dir_override: Option<PathBuf>,
    /// 服务端插件是否已扫过（进程内一次即可，除非显式重扫）。
    server_scanned: AtomicBool,
    /// 授权状态文件路径覆盖（测试用；默认是当前用户 home 下的那份）。
    auth_path_override: Option<PathBuf>,
    /// 每个范围上次扫描见过的插件 id。
    seen_ids: RwLock<HashMap<String, HashSet<String>>>,
    /// 每个范围最近一次扫描中消失的插件 id。
    disappeared: RwLock<HashMap<String, Vec<String>>>,
}

fn current_plugin_scope() -> Option<String> {
    crate::env::current_session().map(|session| session.scope().id.clone())
}

fn require_plugin_scope() -> Result<String> {
    current_plugin_scope().ok_or_else(|| anyhow!("插件注册表缺少当前用户的执行环境"))
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 测试辅助：将授权状态文件指向自定义路径，避免污染真实用户目录。
    pub fn with_auth_path(path: PathBuf) -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
            server: RwLock::new(HashMap::new()),
            server_dir_override: None,
            server_scanned: AtomicBool::new(false),
            auth_path_override: Some(path),
            seen_ids: RwLock::new(HashMap::new()),
            disappeared: RwLock::new(HashMap::new()),
        }
    }

    /// 测试辅助：把服务端作用域插件根指向临时目录（不碰真实 `{app_data}`）。
    pub fn with_server_dir(mut self, dir: PathBuf) -> Self {
        self.server_dir_override = Some(dir);
        self
    }

    // 宿主访问例外：授权状态文件在用户 Home 的 `.pointer` 状态目录（`host::user_home`）；卸载删的是 `record.dir`，用户树 `host::plugins_root()` 或 `host::app_data()/server-plugins`（阶段 1 只加门禁；阶段 3 迁移时删除）。
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    /// 授权状态文件路径（用户 Home 状态目录，不在插件代码树内）。
    fn auth_path(&self, env: &dyn crate::env::Environment) -> Result<PathBuf> {
        match &self.auth_path_override {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                Ok(p.clone())
            }
            None => {
                if env.path_map().is_host_passthrough() {
                    anyhow::bail!("plugin auth requires the current user environment");
                }
                let path = env.home_root().join(".pointer").join("plugin-auth.json");
                if let Some(parent) = path.parent() {
                    env.create_dir_all(parent)?;
                }
                Ok(path)
            }
        }
    }

    pub(crate) fn load_auth(&self, env: &dyn crate::env::Environment) -> AuthStore {
        let path = match self.auth_path(env) {
            Ok(p) => p,
            Err(error) => {
                log::warn!("plugin auth: path unavailable: {error:#}");
                return AuthStore::default();
            }
        };
        let mut store: AuthStore = env
            .read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        // 兼容旧版：授权记录 key 曾是插件 id；现改为插件目录（dir）做 key，
        // 使工作区级/用户级同名插件授权互不覆盖。旧记录迁移到 dir key。
        let entries: Vec<(String, AuthEntry)> = store.plugins.drain().collect();
        for (key, mut entry) in entries {
            if entry.dir.trim().is_empty() {
                entry.dir = key.clone();
            }
            store.plugins.insert(entry.dir.clone(), entry);
        }
        store
    }

    fn save_auth(
        &self,
        env: &dyn crate::env::Environment,
        store: &AuthStore,
    ) -> Result<()> {
        let path = self.auth_path(env)?;
        let json = serde_json::to_string_pretty(store)?;
        env.write_file(&path, json.as_bytes())?;
        Ok(())
    }

    /// 扫描当前用户的插件目录。没有会话环境时不写入任何记录。
    ///
    /// 服务端作用域插件与用户无关，顺带做一次（进程内只做一次）。
    pub fn scan(&self, ctx: &crate::session_ctx::SessionCtx) -> Result<usize> {
        if let Err(err) = self.ensure_server_scanned() {
            log::warn!("plugins: server scope scan failed: {err:#}");
        }
        let roots = discover_plugin_dirs(ctx)?;
        let scope = require_plugin_scope()?;
        self.scan_roots_in(ctx.io(), &scope, &roots)
    }

    /// 回合外入口（启动 / 后台同步 / 命令层）用：按当前绑定的会话显式构造 ctx，
    /// 没有绑定就跳过（返回 0），不按部署档位回落宿主。
    pub fn scan_bound(&self) -> Result<usize> {
        let Some(session) = crate::env::current_session() else {
            log::info!("plugins: skip scan before a user environment is bound");
            return Ok(0);
        };
        let scope = session.scope().id.clone();
        let ctx = crate::session_ctx::SessionCtx::new(
            session.environment(),
            crate::session_user_env::current_session_user_id().unwrap_or_default(),
            "",
            session.workspace_root(),
        );
        let _ = scope;
        self.scan(&ctx)
    }

    /// 扫描给定插件根列表（`(dir, scope)`）。测试可用临时目录注入。
    pub fn scan_roots(&self, roots: &[(PathBuf, PluginScope)]) -> Result<usize> {
        let scope = require_plugin_scope()?;
        let env = crate::env::process_io();
        self.scan_roots_in(env.as_ref(), &scope, roots)
    }

    /// 服务端作用域插件扫描（进程内一次）。目录 = `[plugins] server_dir` 或默认。
    pub fn ensure_server_scanned(&self) -> Result<usize> {
        if self.server_scanned.load(Ordering::Relaxed) {
            return Ok(self.server.read().len());
        }
        self.scan_server_plugins()
    }

    /// 强制重扫服务端作用域插件（运维改了目录内容后用）。
    pub fn scan_server_plugins(&self) -> Result<usize> {
        let dir = match &self.server_dir_override {
            Some(p) => p.clone(),
            None => crate::plugins::server_plugins_dir()?,
        };
        let count = self.scan_server_plugins_in(&dir)?;
        self.server_scanned.store(true, Ordering::Relaxed);
        Ok(count)
    }

    /// 从指定目录扫描服务端作用域插件（测试可注入临时目录）。
    pub fn scan_server_plugins_in(&self, server_dir: &Path) -> Result<usize> {
        let dirs = crate::plugins::discover_server_plugin_dirs(server_dir)?;
        let mut records: HashMap<String, PluginRecord> = HashMap::new();
        for dir in dirs {
            let host = crate::env::process_io();
            let mut rec =
                build_record(host.as_ref(), &dir, PluginScope::Server, &AuthStore::default());
            // 服务端插件由运维投放：没有「用户授权」这一步，能解析即视为启用；
            // 解析失败保留 Rejected 原因，管理员在列表里能看到。
            if !matches!(rec.status, PluginStatus::Rejected(_)) {
                rec.status = PluginStatus::Enabled;
                rec.authorized = true;
                rec.enabled = true;
            } else if let PluginStatus::Rejected(reason) = &rec.status {
                log::warn!(
                    "plugin: server-scope {} rejected: {reason}",
                    rec.dir.display()
                );
            }
            records.insert(rec.id.clone(), rec);
        }
        let count = records.len();
        log::info!(
            "plugins: scanned server scope count={count} dir={}",
            server_dir.display()
        );
        *self.server.write() = records;
        Ok(count)
    }

    /// 服务端作用域插件（管理员只读视图）。
    pub fn list_server(&self) -> Vec<PluginRecord> {
        let mut v: Vec<PluginRecord> = self.server.read().values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    fn scan_roots_in(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        roots: &[(PathBuf, PluginScope)],
    ) -> Result<usize> {
        let auth = self.load_auth(env);
        let mut records = HashMap::new();
        let mut count = 0usize;

        for (dir, plugin_scope) in roots {
            let id = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let record = build_record(env, dir, *plugin_scope, &auth);
            if matches!(record.status, PluginStatus::Rejected(_)) {
                log::warn!(
                    "plugin: {} rejected: {:?}",
                    id,
                    match &record.status {
                        PluginStatus::Rejected(reason) => reason.clone(),
                        _ => String::new(),
                    }
                );
            }
            records.insert(id.clone(), record);
            count += 1;
        }

        // 检测本次扫描「上次见过、本次消失」的插件（目录被外部删除 / 工作区清理），
        // 供上层注销其残留能力（skills/tools/agents/extensions）。
        let new_ids: HashSet<String> = records.keys().cloned().collect();
        let previous = self.seen_ids.read().get(scope).cloned().unwrap_or_default();
        let mut gone: Vec<String> = previous
            .iter()
            .filter(|id| !new_ids.contains(*id))
            .cloned()
            .collect();
        gone.sort();
        self.seen_ids.write().insert(scope.to_string(), new_ids);
        self.disappeared.write().insert(scope.to_string(), gone);
        log::info!(
            "plugins: scanned scope={scope} count={count} roots={}",
            roots.len()
        );
        self.inner.write().insert(scope.to_string(), records);
        Ok(count)
    }

    /// 取出最近一次扫描中消失的插件 id（消费制；调用方负责注销残留能力）。
    pub fn take_disappeared(&self) -> Vec<String> {
        let Some(scope) = current_plugin_scope() else {
            return Vec::new();
        };
        self.disappeared.write().remove(&scope).unwrap_or_default()
    }

    pub fn list(&self) -> Vec<PluginRecord> {
        let Some(scope) = current_plugin_scope() else {
            log::warn!("plugins: list skipped, no user environment");
            return Vec::new();
        };
        let g = self.inner.read();
        let Some(bucket) = g.get(&scope) else {
            return Vec::new();
        };
        let mut v: Vec<PluginRecord> = bucket.values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// Scan once per settings/session scope; no-op when that bucket already exists.
    pub fn ensure_scanned(&self, ctx: &crate::session_ctx::SessionCtx) -> Result<usize> {
        let scope = require_plugin_scope()?;
        if self.inner.read().contains_key(&scope) {
            let n = self.inner.read().get(&scope).map(|b| b.len()).unwrap_or(0);
            return Ok(n);
        }
        self.scan(ctx)
    }

    pub fn get(&self, id: &str) -> Option<PluginRecord> {
        let scope = current_plugin_scope()?;
        self.inner
            .read()
            .get(&scope)
            .and_then(|bucket| bucket.get(id))
            .cloned()
    }

    /// 授权当前哈希（首次启用或重新授权）。哈希变化后调用方应提示用户确认。
    pub fn authorize(&self, env: &dyn crate::env::Environment, id: &str) -> Result<()> {
        let (dir, manifest_hash, fingerprint) = {
            let rec = self.record(id)?;
            if matches!(rec.status, PluginStatus::Rejected(_)) {
                return Err(anyhow!("插件 {id} 校验失败，不能授权"));
            }
            (
                rec.dir.clone(),
                rec.manifest_hash.clone(),
                rec.fingerprint.clone(),
            )
        };
        let mut auth = self.load_auth(env);
        let dir_key = dir.to_string_lossy().to_string();
        let entry = AuthEntry {
            dir: dir_key.clone(),
            manifest_hash,
            fingerprint,
            enabled: false,
            enabled_at_ms: None,
        };
        // key 用插件目录而非 id：用户级与各工作区级同名插件授权记录互不覆盖。
        auth.plugins.insert(dir_key, entry);
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, id);
        Ok(())
    }

    /// 启用插件（须先 `authorize`；哈希不匹配时报错要求重新授权）。
    pub fn enable(&self, env: &dyn crate::env::Environment, id: &str) -> Result<()> {
        self.reject_server_scope(id)?;
        let dir_key = self.auth_key_for(id)?;
        let mut auth = self.load_auth(env);
        let Some(entry) = auth.plugins.get_mut(&dir_key) else {
            return Err(anyhow!("插件 {id} 未授权，请先授权"));
        };
        let now_ms = crate::plugins::now_ms();
        entry.enabled = true;
        entry.enabled_at_ms = Some(now_ms);
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, id);
        Ok(())
    }

    /// 禁用插件。
    pub fn disable(&self, env: &dyn crate::env::Environment, id: &str) -> Result<()> {
        self.reject_server_scope(id)?;
        let dir_key = self.auth_key_for(id)?;
        let mut auth = self.load_auth(env);
        if let Some(entry) = auth.plugins.get_mut(&dir_key) {
            entry.enabled = false;
        }
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, id);
        Ok(())
    }

    /// 卸载：删除插件目录 + 清除授权记录。
    ///
    /// 删目录走**当前用户环境**：容器档位下 `record.dir` 是 guest 路径，宿主 `std::fs`
    /// 既删不掉，也绝不该碰。
    pub fn uninstall(&self, env: &dyn crate::env::Environment, id: &str) -> Result<()> {
        self.reject_server_scope(id)?;
        let scope = require_plugin_scope()?;
        let (dir, auth_key) = {
            let rec = self.record(id)?;
            (
                crate::plugins::env_view_path(env, &rec.dir),
                rec.dir.to_string_lossy().to_string(),
            )
        };
        if env.exists(&dir) {
            env.remove_dir_all(&dir)
                .map_err(|e| anyhow!("删除插件目录 {dir:?} 失败: {e}"))?;
        }
        let mut auth = self.load_auth(env);
        auth.plugins.remove(&auth_key);
        self.save_auth(env, &auth)?;
        self.inner
            .write()
            .get_mut(&scope)
            .map(|bucket| bucket.remove(id));
        if let Some(seen) = self.seen_ids.write().get_mut(&scope) {
            seen.remove(id);
        }
        Ok(())
    }

    fn record(&self, id: &str) -> Result<PluginRecord> {
        let scope = require_plugin_scope()?;
        self.inner
            .read()
            .get(&scope)
            .and_then(|bucket| bucket.get(id))
            .cloned()
            .ok_or_else(|| anyhow!("插件不存在: {id}"))
    }

    /// 服务端作用域插件是运维投放的只读能力：授权 / 启停 / 卸载一律拒绝。
    fn reject_server_scope(&self, id: &str) -> Result<()> {
        if self.server.read().contains_key(id) {
            return Err(anyhow!(
                "插件 {id} 属于服务端作用域（只读）：请在 [plugins] server_dir 目录内维护"
            ));
        }
        Ok(())
    }

    /// 查询插件授权记录 key（= 插件目录字符串）。
    fn auth_key_for(&self, id: &str) -> Result<String> {
        Ok(self.record(id)?.dir.to_string_lossy().to_string())
    }

    fn refresh_record_status(&self, env: &dyn crate::env::Environment, id: &str) {
        let Ok(scope) = require_plugin_scope() else {
            log::warn!("plugins: refresh skipped, no user environment");
            return;
        };
        let auth = self.load_auth(env);
        let mut g = self.inner.write();
        if let Some(rec) = g.get_mut(&scope).and_then(|bucket| bucket.get_mut(id)) {
            let dir_key = rec.dir.to_string_lossy().to_string();
            rec.status = resolve_status(rec, &auth);
            rec.authorized = auth.plugins.contains_key(&dir_key);
            rec.enabled = auth.plugins.get(&dir_key).is_some_and(|e| e.enabled);
        }
    }
}

/// 插件列表视图（供 server / Tauri / 前端共用，避免双端重复定义与状态映射漂移）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginView {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// 作用域：`user` / `workspace` / `server`。
    pub scope: String,
    /// 兼容视图（= `scope == "user"`）。前端旧字段，保留到前端全部迁到 `scope`。
    pub is_user_level: bool,
    pub status: String,
    pub status_reason: Option<String>,
    pub is_authorized: bool,
    pub is_enabled: bool,
    /// 能力单元清单（如 `skills`、`agents`、`rules`、`hooks`、`mcp_servers`、`tools(2)`）。
    pub capabilities: Vec<String>,
}

impl PluginView {
    pub fn from_record(record: &PluginRecord) -> Self {
        let (status, status_reason) = match &record.status {
            PluginStatus::Discovered => ("discovered".to_string(), None),
            PluginStatus::Rejected(reason) => ("rejected".to_string(), Some(reason.clone())),
            PluginStatus::Enabled => ("enabled".to_string(), None),
            PluginStatus::Disabled => ("disabled".to_string(), None),
            PluginStatus::NeedsReauth => ("needs_reauth".to_string(), None),
        };
        Self {
            plugin_id: record.id.clone(),
            name: record.manifest.plugin.name.clone(),
            version: record.manifest.plugin.version.clone(),
            description: record.manifest.plugin.description.clone(),
            scope: record.scope.as_str().to_string(),
            is_user_level: record.scope.is_user_level(),
            status,
            status_reason,
            is_authorized: record.authorized,
            is_enabled: record.enabled,
            capabilities: capability_summary(&record.manifest),
        }
    }
}

/// 汇总 manifest 声明的能力单元（供 UI 展示「插件提供什么」）。
fn capability_summary(manifest: &PluginManifest) -> Vec<String> {
    let mut out = Vec::new();
    if manifest.skills.is_some() {
        out.push("skills".to_string());
    }
    if manifest.agents.is_some() {
        out.push("agents".to_string());
    }
    if manifest.rules.is_some() {
        out.push("rules".to_string());
    }
    if manifest.hooks.is_some() {
        out.push("hooks".to_string());
    }
    if !manifest.mcp_servers.server.is_empty() {
        out.push(format!(
            "mcp_servers({})",
            manifest.mcp_servers.server.len()
        ));
    }
    if !manifest.tools.tool.is_empty() {
        out.push(format!("tools({})", manifest.tools.tool.len()));
    }
    out
}

/// 解析并校验单个插件目录，结合授权记录得到状态。
fn build_record(
    env: &dyn crate::env::Environment,
    dir: &Path,
    scope: PluginScope,
    auth: &AuthStore,
) -> PluginRecord {
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    let (manifest, raw) = match load_manifest(env, dir) {
        Ok(v) => v,
        Err(e) => {
            return PluginRecord {
                id,
                dir: dir.to_path_buf(),
                scope,
                manifest: dummy_manifest(),
                manifest_hash: String::new(),
                fingerprint: HashMap::new(),
                status: PluginStatus::Rejected(format!("{e:#}")),
                authorized: false,
                enabled: false,
            };
        }
    };
    let manifest_hash = sha256_hex(raw.as_bytes());
    let fingerprint = fingerprint_plugin_files(env, dir).unwrap_or_default();
    let record = PluginRecord {
        id,
        dir: dir.to_path_buf(),
        scope,
        manifest,
        manifest_hash,
        fingerprint,
        status: PluginStatus::Discovered,
        authorized: false,
        enabled: false,
    };
    let status = resolve_status(&record, auth);
    let dir_key = record.dir.to_string_lossy().to_string();
    PluginRecord {
        status,
        authorized: auth.plugins.contains_key(&dir_key),
        enabled: auth.plugins.get(&dir_key).is_some_and(|e| e.enabled),
        ..record
    }
}

fn resolve_status(record: &PluginRecord, auth: &AuthStore) -> PluginStatus {
    if matches!(record.status, PluginStatus::Rejected(_)) {
        return record.status.clone();
    }
    let dir_key = record.dir.to_string_lossy().to_string();
    let Some(entry) = auth.plugins.get(&dir_key) else {
        return PluginStatus::Discovered;
    };
    // 哈希留痕：manifest 或任何能力单元文件变化都触发重新授权。
    if entry.manifest_hash != record.manifest_hash || entry.fingerprint != record.fingerprint {
        return PluginStatus::NeedsReauth;
    }
    if entry.enabled {
        PluginStatus::Enabled
    } else {
        PluginStatus::Disabled
    }
}

fn dummy_manifest() -> PluginManifest {
    // Rejected 记录的占位 manifest（不会被使用）。
    let raw = "[plugin]\nid = \"local.rejected\"\nname = \"rejected\"\nversion = \"0\"\n";
    manifest::parse(raw).expect("dummy manifest must parse")
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    const VALID: &str = r#"
[plugin]
id = "com.example.demo"
name = "Demo"
version = "1.0.0"
api_version = "v1"

[skills]
path = "skills/"

[[tools.tool]]
name = "demo_hello"
risk_level = "low"
requires_approval = false
exec = { command = "bin/demo-tool", transport = "sidecar" }
"#;

    /// 在临时目录搭一个用户级插件根（monkey-patch 目录不可行，因此用环境变量
    /// 覆盖 `~/.pointer` 不可行；测试改为直接扫描临时目录并断言 build_record）。
    fn bind_scope(root: &Path) -> crate::env::EnvironmentGuard {
        crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("plugin-test", root, root, root).expect("session"),
        )
    }

    /// 临时目录的**规范化**路径。
    ///
    /// `SessionEnv` 的挂载表在构造时就 canonicalize 过（macOS 上 `/var` →
    /// `/private/var`），而 `PathMap::to_host` 只对**已存在**的路径做 canonicalize。
    /// 授权文件是新建的，所以夹具必须自己给规范路径，否则会被判成「不在用户树内」。
    fn canonical_tmp(tmp: &tempfile::TempDir) -> PathBuf {
        tmp.path().canonicalize().expect("canonical temp dir")
    }

    fn write_plugin(root: &Path, manifest_text: &str) -> PathBuf {
        let dir = root.join("com.example.demo");
        fs::create_dir_all(dir.join("skills")).unwrap();
        fs::write(dir.join("pointer-plugin.toml"), manifest_text).unwrap();
        fs::write(dir.join("skills/hello.md"), "# Hello\n").unwrap();
        dir
    }

    /// 两个根目录下同名目录会互相覆盖：记录以「目录名」为键，
    /// 后扫到的把先扫到的顶掉，列表里就少一个插件。
    #[test]
    fn same_dir_name_in_two_roots_shadows_one() {
        let user_root = tempfile::tempdir().unwrap();
        let ws_root = tempfile::tempdir().unwrap();
        let user_dir = user_root.path().join("local.superpowers");
        let ws_dir = ws_root.path().join("local.superpowers");
        for dir in [&user_dir, &ws_dir] {
            fs::create_dir_all(dir.join("skills")).unwrap();
            fs::write(dir.join("pointer-plugin.toml"), VALID).unwrap();
            fs::write(dir.join("skills/hello.md"), "# Hello\n").unwrap();
        }

        let auth = user_root.path().join(".auth.json");
        let _scope = bind_scope(user_root.path());
        let reg = PluginRegistry::with_auth_path(auth);
        let scanned = reg
            .scan_roots(&[(user_dir.clone(), PluginScope::User), (ws_dir.clone(), PluginScope::Workspace)])
            .unwrap();

        assert_eq!(scanned, 2, "两个目录都被扫到了");
        assert_eq!(
            reg.list().len(),
            1,
            "但记录以目录名为键，同名时只剩一个——这就是「插件从列表里消失」"
        );
    }

    #[test]
    fn build_record_rejected_on_bad_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("com.example.bad");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pointer-plugin.toml"), "not toml").unwrap();
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        assert!(matches!(record.status, PluginStatus::Rejected(_)));
    }

    #[test]
    fn build_record_discovered_without_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        assert_eq!(record.id, "com.example.demo");
        assert_eq!(record.status, PluginStatus::Discovered);
        assert!(!record.authorized);
        assert!(!record.enabled);
        assert_eq!(record.manifest.plugin.name, "Demo");
        assert!(!record.manifest_hash.is_empty());
        assert!(record.fingerprint.contains_key("skills/hello.md"));
    }

    #[test]
    fn auth_matching_enabled_resolves_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            record.dir.to_string_lossy().to_string(),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );
        let status = resolve_status(&record, &auth);
        assert_eq!(status, PluginStatus::Enabled);
    }

    #[test]
    fn manifest_change_requires_reauth() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            record.dir.to_string_lossy().to_string(),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );
        // 修改能力单元文件 → fingerprint 变化 → NeedsReauth
        fs::write(dir.join("skills/hello.md"), "# Changed\n").unwrap();
        let changed = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &auth);
        assert_eq!(changed.status, PluginStatus::NeedsReauth);
    }

    #[test]
    fn auth_enabled_false_resolves_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            record.dir.to_string_lossy().to_string(),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: false,
                enabled_at_ms: None,
            },
        );
        assert_eq!(resolve_status(&record, &auth), PluginStatus::Disabled);
    }

    #[test]
    fn registry_full_lifecycle_with_temp_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonical_tmp(&tmp);
        let root = root.join("plugins");
        let dir = write_plugin(&root, VALID);
        let auth_file = canonical_tmp(&tmp).join("auth.json");
        let _scope = bind_scope(&canonical_tmp(&tmp));
        let reg = PluginRegistry::with_auth_path(auth_file);

        // 初始扫描：未授权 → Discovered
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        let rec = reg.get("com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Discovered);
        assert!(!rec.authorized);

        // authorize：记录哈希（enabled=false）
        reg.authorize(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        let rec = reg.get("com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Disabled);
        assert!(rec.authorized);

        // enable → Enabled
        reg.enable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get("com.example.demo").unwrap().status,
            PluginStatus::Enabled
        );

        // 修改能力单元文件 → 哈希变化 → NeedsReauth
        fs::write(dir.join("skills/hello.md"), "# Hello changed\n").unwrap();
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get("com.example.demo").unwrap().status,
            PluginStatus::NeedsReauth
        );

        // 重新授权后再次启用
        reg.authorize(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get("com.example.demo").unwrap().status,
            PluginStatus::Enabled
        );

        // disable → Disabled
        reg.disable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get("com.example.demo").unwrap().status,
            PluginStatus::Disabled
        );

        // uninstall → 目录删除 + 记录清除
        reg.uninstall(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        assert!(!dir.exists());
        assert!(reg.get("com.example.demo").is_none());
    }

    #[test]
    fn uninstall_missing_id_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        assert!(reg.uninstall(crate::env::process_io().as_ref(), "nope").is_err());
    }

    #[test]
    fn enable_before_authorize_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        // 未扫描/未授权时 enable 报错
        assert!(reg.enable(crate::env::process_io().as_ref(), "com.example.demo").is_err());
    }

    #[test]
    fn scan_detects_externally_removed_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        let _scope = bind_scope(root);
        let dir = write_plugin(root, VALID);
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        assert!(reg.get("com.example.demo").is_some());
        assert!(reg.take_disappeared().is_empty());

        // 外部删除目录后，下一次扫描报告该插件「消失」。
        fs::remove_dir_all(&dir).unwrap();
        reg.scan_roots(&[]).unwrap();
        assert_eq!(reg.take_disappeared(), vec!["com.example.demo".to_string()]);

        // 消费制：再次取为空。
        assert!(reg.take_disappeared().is_empty());
    }

    #[test]
    fn uninstall_does_not_count_as_disappeared() {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonical_tmp(&tmp);
        let root = root.as_path();
        let reg = PluginRegistry::with_auth_path(root.join("auth.json"));
        let _scope = bind_scope(root);
        let dir = write_plugin(root, VALID);
        reg.scan_roots(&[(dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.uninstall(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        // 卸载后扫描：seen 已移除，不会误判为「外部消失」。
        reg.scan_roots(&[]).unwrap();
        assert!(reg.take_disappeared().is_empty());
    }

    #[test]
    fn same_id_different_dirs_keep_isolated_auth() {
        // 用户级与工作区级（或两个工作区）同名插件 id：授权记录按目录隔离，
        // 一个目录的授权/启用不会写入另一个目录的 key。
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let root_a = base.join("user-level");
        let root_b = base.join("workspace-level");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();
        let dir_a = write_plugin(&root_a, VALID);
        let dir_b = write_plugin(&root_b, VALID);
        let dir_a_key = dir_a.to_string_lossy().to_string();
        let dir_b_key = dir_b.to_string_lossy().to_string();

        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let _scope = bind_scope(&base);
        // 仅 a 在场：授权 + 启用 → 记录 key 是 dir_a
        reg.scan_roots(&[(dir_a.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        let auth = reg.load_auth(crate::env::process_io().as_ref());
        assert!(auth.plugins.contains_key(&dir_a_key));
        assert!(!auth.plugins.contains_key(&dir_b_key));

        // 仅 b 在场：同名插件仍是未授权（dir_a 的记录不串到 dir_b）
        reg.scan_roots(&[(dir_b.clone(), PluginScope::Workspace)]).unwrap();
        let rec = reg.get("com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Discovered);
        assert!(!rec.authorized);

        // b 单独授权 → 两条记录并存（互不覆盖）
        reg.authorize(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), "com.example.demo").unwrap();
        let auth = reg.load_auth(crate::env::process_io().as_ref());
        assert!(auth.plugins.contains_key(&dir_a_key));
        assert!(auth.plugins.contains_key(&dir_b_key));
        assert_eq!(auth.plugins.len(), 2);
        assert!(auth.plugins.get(&dir_b_key).unwrap().enabled);
    }

    #[test]
    fn scan_buckets_do_not_cross_users() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        let dir = write_plugin(tmp.path(), VALID);
        let first = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("plugin-a", tmp.path(), tmp.path(), tmp.path())
                .expect("session a"),
        );
        reg.scan_roots(&[(dir, PluginScope::User)]).unwrap();
        assert!(reg.get("com.example.demo").is_some());
        drop(first);
        let _second = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("plugin-b", tmp.path(), tmp.path(), tmp.path())
                .expect("session b"),
        );
        assert!(reg.get("com.example.demo").is_none());
        assert!(reg.list().is_empty());
    }
}
