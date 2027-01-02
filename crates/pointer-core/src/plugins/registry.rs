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
    discover_plugin_dirs, load_manifest, sha256_hex, PluginScope,
    USER_PLUGINS_DIR_NAME,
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

    /// 是否为专家插件（manifest metadata 带非空 `expertType`）。
    pub fn is_expert(&self) -> bool {
        is_expert_manifest(&self.manifest)
    }
}

/// 持久化授权记录（该用户 home 下的 `.pointer/plugin-auth.json`）。
///
/// [`AuthStore::plugins`] 的 key 是 [`auth_key`]（`{scope}:{插件 id}`），**与插件目录的
/// 路径视图无关**：设置页用宿主视图扫描、回合内用容器 guest 视图扫描，目录字符串不同，
/// 但插件身份相同，必须落在同一条记录上。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct AuthEntry {
    /// 记录时的插件目录——**仅供排障展示**，不参与 key，也不再作为身份。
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
    /// 同一范围/环境的扫描单飞（含服务端作用域），并发请求复用一次扫盘结果。
    scan_flight: crate::single_flight::SingleFlight<String, usize>,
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
            scan_flight: crate::single_flight::SingleFlight::new(),
        }
    }

    /// 测试辅助：把服务端作用域插件根指向临时目录（不碰真实 `{app_data}`）。
    pub fn with_server_dir(mut self, dir: PathBuf) -> Self {
        self.server_dir_override = Some(dir);
        self
    }

    /// 授权状态文件路径（用户 Home 状态目录，不在插件代码树内）。
    fn auth_path(&self, env: &dyn crate::env::Environment) -> Result<PathBuf> {
        match &self.auth_path_override {
            // 覆盖路径是测试注入的宿主路径（`with_auth_path`），没有对应的会话视图，
            // 按宿主环境建目录。
            Some(p) => {
                if let Some(parent) = p.parent() {
                    crate::env::process_io().create_dir_all(parent)?;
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
        // 旧格式记录（key = 插件目录路径；更早是插件 id）在这里只补 `dir` 字段，**不改 key**：
        // 真正的迁移发生在扫描时（[`migrate_legacy_auth`]），因为只有那时才知道「这个插件
        // 在本次视图下的目录 + 作用域 + manifest id」。
        let entries: Vec<(String, AuthEntry)> = store.plugins.drain().collect();
        for (key, mut entry) in entries {
            if entry.dir.trim().is_empty() {
                entry.dir = key.clone();
            }
            store.plugins.insert(key, entry);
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
    ///
    /// `scope` 由入口显式给出（见 [`Self::scan_bound`]）：注册表本身不再读线程绑定。
    pub fn scan(&self, ctx: &crate::session_ctx::SessionCtx, scope: &str) -> Result<usize> {
        let key = format!(
            "scan:{scope}:{}",
            crate::single_flight::env_identity_key(ctx.io())
        );
        self.scan_flight.run(key, false, || {
            if let Err(err) = self.ensure_server_scanned() {
                log::warn!("plugins: server scope scan failed: {err:#}");
            }
            let roots = discover_plugin_dirs(ctx)?;
            self.scan_roots_in(ctx.io(), scope, &roots)
        })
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
        self.scan(&ctx, &scope)
    }

    /// 扫描给定插件根列表（`(dir, scope)`）。测试可用临时目录注入。
    pub fn scan_roots(&self, scope: &str, roots: &[(PathBuf, PluginScope)]) -> Result<usize> {
        let env = crate::env::process_io();
        self.scan_roots_in(env.as_ref(), scope, roots)
    }

    /// 服务端作用域插件扫描（进程内一次）。目录 = `[plugins] server_dir` 或默认。
    pub fn ensure_server_scanned(&self) -> Result<usize> {
        if self.server_scanned.load(Ordering::Acquire) {
            return Ok(self.server.read().len());
        }
        self.scan_flight.run("server".to_string(), false, || {
            if self.server_scanned.load(Ordering::Acquire) {
                return Ok(self.server.read().len());
            }
            self.scan_server_plugins_at()
        })
    }

    /// 强制重扫服务端作用域插件（运维改了目录内容后用）。
    pub fn scan_server_plugins(&self) -> Result<usize> {
        self.scan_flight
            .run("server".to_string(), true, || self.scan_server_plugins_at())
    }

    fn scan_server_plugins_at(&self) -> Result<usize> {
        let dir = match &self.server_dir_override {
            Some(p) => p.clone(),
            None => crate::plugins::server_plugins_dir()?,
        };
        let count = self.scan_server_plugins_in(&dir)?;
        self.server_scanned.store(true, Ordering::Release);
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
        let mut auth = self.load_auth(env);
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

        // 旧格式授权（key = 目录路径 / 插件 id）迁到 `{scope}:{id}`：同一个插件在宿主
        // 视图与 guest 视图下都命中同一条记录。幂等——新 key 已存在就跳过。
        if migrate_legacy_auth(&mut auth, records.values_mut()) {
            for record in records.values_mut() {
                apply_flags(record, &auth);
            }
            if let Err(error) = self.save_auth(env, &auth) {
                log::warn!("plugin auth: 旧格式迁移回写失败: {error:#}");
            }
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
    pub fn take_disappeared(&self, scope: &str) -> Vec<String> {
        self.disappeared
            .write()
            .remove(scope)
            .unwrap_or_default()
    }

    pub fn list(&self, scope: &str) -> Vec<PluginRecord> {
        let g = self.inner.read();
        let Some(bucket) = g.get(scope) else {
            return Vec::new();
        };
        let mut v: Vec<PluginRecord> = bucket.values().cloned().collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// 该插件是否在**任意** scope（含服务端作用域表）处于 `Enabled`。
    ///
    /// 用于跨线程判断「这个插件的运行时是否由全局启用拥有」：server 请求线程可能
    /// 没有绑定 scope，`get(&current_scope, id)` 会返回 `None`，不能据此断定未启用。
    pub fn is_enabled_any_scope(&self, id: &str) -> bool {
        let pid = id.trim();
        if pid.is_empty() {
            return false;
        }
        if self
            .inner
            .read()
            .values()
            .any(|bucket| bucket.get(pid).is_some_and(|r| r.status == PluginStatus::Enabled))
        {
            return true;
        }
        self.server
            .read()
            .get(pid)
            .is_some_and(|r| r.status == PluginStatus::Enabled)
    }

    /// Scan once per settings/session scope; no-op when that bucket already exists.
    pub fn ensure_scanned(
        &self,
        ctx: &crate::session_ctx::SessionCtx,
        scope: &str,
    ) -> Result<usize> {
        if self.inner.read().contains_key(scope) {
            let n = self.inner.read().get(scope).map(|b| b.len()).unwrap_or(0);
            return Ok(n);
        }
        self.scan(ctx, scope)
    }

    pub fn get(&self, scope: &str, id: &str) -> Option<PluginRecord> {
        self.inner
            .read()
            .get(scope)
            .and_then(|bucket| bucket.get(id))
            .cloned()
    }

    /// 授权当前哈希（首次启用或重新授权）。哈希变化后调用方应提示用户确认。
    pub fn authorize(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        id: &str,
    ) -> Result<()> {
        let (auth_key, dir, manifest_hash, fingerprint) = {
            let rec = self.record(scope, id)?;
            if matches!(rec.status, PluginStatus::Rejected(_)) {
                return Err(anyhow!("插件 {id} 校验失败，不能授权"));
            }
            (
                auth_key_for_record(&rec),
                rec.dir.clone(),
                rec.manifest_hash.clone(),
                rec.fingerprint.clone(),
            )
        };
        let mut auth = self.load_auth(env);
        let entry = AuthEntry {
            dir: dir.to_string_lossy().to_string(),
            manifest_hash,
            fingerprint,
            enabled: false,
            enabled_at_ms: None,
        };
        // key = `{scope}:{插件 id}`：与目录的路径视图无关，作用域前缀保证同名插件
        // （用户级 / 工作区级 / 服务端）互不覆盖。
        auth.plugins.insert(auth_key, entry);
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, scope, id);
        Ok(())
    }

    /// 启用插件（须先 `authorize`；哈希不匹配时报错要求重新授权）。
    pub fn enable(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        id: &str,
    ) -> Result<()> {
        self.reject_server_scope(id)?;
        let key = auth_key_for_record(&self.record(scope, id)?);
        let mut auth = self.load_auth(env);
        let Some(entry) = auth.plugins.get_mut(&key) else {
            return Err(anyhow!("插件 {id} 未授权，请先授权"));
        };
        let now_ms = crate::plugins::now_ms();
        entry.enabled = true;
        entry.enabled_at_ms = Some(now_ms);
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, scope, id);
        Ok(())
    }

    /// 禁用插件。
    pub fn disable(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        id: &str,
    ) -> Result<()> {
        self.reject_server_scope(id)?;
        let key = auth_key_for_record(&self.record(scope, id)?);
        let mut auth = self.load_auth(env);
        if let Some(entry) = auth.plugins.get_mut(&key) {
            entry.enabled = false;
        }
        self.save_auth(env, &auth)?;
        self.refresh_record_status(env, scope, id);
        Ok(())
    }

    /// 卸载：删除插件目录 + 清除授权记录。
    ///
    /// 删目录走**当前用户环境**：容器档位下 `record.dir` 是 guest 路径，宿主 `std::fs`
    /// 既删不掉，也绝不该碰。
    pub fn uninstall(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        id: &str,
    ) -> Result<()> {
        self.reject_server_scope(id)?;
        let rec = self.record(scope, id)?;
        let dir = crate::plugins::env_view_path(env, &rec.dir);
        if env.exists(&dir) {
            env.remove_dir_all(&dir)
                .map_err(|e| anyhow!("删除插件目录 {dir:?} 失败: {e}"))?;
        }
        let mut auth = self.load_auth(env);
        auth.plugins.remove(&auth_key_for_record(&rec));
        // 旧格式残留（迁移回写失败等）也一并清掉，否则重装时会被迁移回来。
        while let Some(legacy) = find_legacy_key(&auth, &rec) {
            auth.plugins.remove(&legacy);
        }
        self.save_auth(env, &auth)?;
        self.inner
            .write()
            .get_mut(scope)
            .map(|bucket| bucket.remove(id));
        if let Some(seen) = self.seen_ids.write().get_mut(scope) {
            seen.remove(id);
        }
        Ok(())
    }

    fn record(&self, scope: &str, id: &str) -> Result<PluginRecord> {
        self.inner
            .read()
            .get(scope)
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

    fn refresh_record_status(
        &self,
        env: &dyn crate::env::Environment,
        scope: &str,
        id: &str,
    ) {
        let auth = self.load_auth(env);
        let mut g = self.inner.write();
        if let Some(rec) = g.get_mut(scope).and_then(|bucket| bucket.get_mut(id)) {
            apply_flags(rec, &auth);
        }
    }
}

/// 专家领域标签（manifest metadata.tags，中英双版本）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTagView {
    pub zh: String,
    pub en: String,
}

/// 插件自带技能摘要（只读，供专家详情展示；技能正文仍由会话 overlay 按需加载）。
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginSkillView {
    pub id: String,
    pub name: String,
    pub description: String,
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
    /// 是否为专家插件（manifest metadata 带非空 `expertType`）。
    pub is_expert: bool,
    /// 插件头像文件（绝对路径）：优先 `avatars/*.png`，其次 `assets/avatar.png`。
    /// Web 端走 `/api/plugins/:id/avatar`，桌面端用 `convertFileSrc`。
    pub avatar: Option<String>,
    /// 专家领域标签（manifest metadata.tags），最多 3 个。
    pub tags: Vec<PluginTagView>,
    /// 插件分类 id（manifest `metadata.categoryId`，值保持原文）；空串当缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category_id: Option<String>,
    /// 专家示例问题（metadata.quickPrompts），最多 6 条。
    pub quick_prompts: Vec<PluginTagView>,
    /// 专家召唤时默认填入输入框的示例（metadata.defaultInitPrompt）。
    pub default_init_prompt: Option<PluginTagView>,
    /// 专家自带技能摘要（按名称排序；不进入常规技能注册表）。
    pub skills: Vec<PluginSkillView>,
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
            is_expert: is_expert_manifest(&record.manifest),
            avatar: plugin_avatar_path(&record.dir)
                .map(|p| p.to_string_lossy().into_owned()),
            tags: plugin_tags(&record.manifest),
            category_id: plugin_category_id(&record.manifest),
            quick_prompts: plugin_prompt_list(&record.manifest, "quickPrompts", 6),
            default_init_prompt: plugin_prompt_list(&record.manifest, "defaultInitPrompt", 1)
                .into_iter()
                .next(),
            skills: Vec::new(),
        }
    }

    /// 记录视图 + 专家自带技能摘要（由调用方用已绑定的环境读取）。
    pub fn from_record_with_skills(
        record: &PluginRecord,
        degraded: bool,
        skills: Vec<PluginSkillView>,
    ) -> Self {
        let mut view = Self::from_record_with_degraded(record, degraded);
        view.skills = skills;
        view
    }

    /// 记录视图 + MCP degraded 叠加。
    ///
    /// server 与 Tauri 命令层共用这一份，避免两端各写一遍状态叠加而漂移。
    /// `degraded` 为 false 时与 [`Self::from_record`] 完全等价。
    pub fn from_record_with_degraded(record: &PluginRecord, degraded: bool) -> Self {
        let mut view = Self::from_record(record);
        if degraded {
            view.status = "degraded".to_string();
        }
        view
    }
}

/// 读取专家插件自带技能摘要（只读）。普通插件返回空，避免改变既有全局技能语义。
///
/// 路径按 `env` 翻到当前环境一侧；读不到目录 / 单个 SKILL.md 时跳过并记日志，
/// 不阻塞插件列表与详情打开。
pub fn plugin_skill_views(
    record: &PluginRecord,
    env: &dyn crate::env::Environment,
) -> Vec<PluginSkillView> {
    if !record.is_expert() {
        return Vec::new();
    }
    let Some(dir_ref) = &record.manifest.skills else {
        return Vec::new();
    };
    let root = crate::plugins::plugin_dir_in_env(env, record, &dir_ref.path);
    if !env.exists(&root) {
        log::warn!(
            "plugin {}: skills 目录不存在: {}",
            record.id,
            root.display()
        );
        return Vec::new();
    }
    let entries = match env.list_dir(&root) {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!(
                "plugin {}: 读取 skills 目录失败 {}: {err:#}",
                record.id,
                root.display()
            );
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        if !entry.is_dir {
            continue;
        }
        match crate::skills::external::load_skill_from_dir(env, &entry.path) {
            Ok(def) => {
                // 展示名与 id 分开：有 `display_name` 就用它，否则回退 `name`。
                let display = def.display_name.trim();
                let name = if display.is_empty() {
                    def.name.clone()
                } else {
                    display.to_string()
                };
                out.push(PluginSkillView {
                    id: def.id,
                    name,
                    description: def.description,
                })
            }
            Err(err) => log::warn!(
                "plugin {}: skill 摘要加载失败 {}: {err:#}",
                record.id,
                entry.path.display()
            ),
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out
}

/// 插件头像文件：`avatars/` 下按文件名排序的第一张图片；没有则回退
/// `assets/avatar.png`（部分专家包把头像放在 assets 下）。
pub fn plugin_avatar_path(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let is_image = |p: &std::path::Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg"))
            .unwrap_or(false)
    };
    let io = crate::env::process_io();
    let avatars = dir.join("avatars");
    if let Ok(entries) = io.list_dir(&avatars) {
        let mut files: Vec<_> = entries
            .into_iter()
            .filter(|e| !e.is_dir && is_image(std::path::Path::new(&e.name)))
            .map(|e| e.path)
            .collect();
        files.sort();
        if let Some(first) = files.into_iter().next() {
            return Some(first);
        }
    }
    let fallback = dir.join("assets").join("avatar.png");
    io.exists(&fallback).then_some(fallback)
}

/// 判断插件是否为专家插件：metadata 带非空 `expertType`。
/// 解析专家包的领域标签：`metadata.tags` 可能是 JSON 字符串（TOML 转义）或数组，
/// 元素可能是 `{zh, en}` 或纯字符串。只取前 3 个用于卡片展示。
pub(crate) fn plugin_tags(manifest: &PluginManifest) -> Vec<PluginTagView> {
    plugin_prompt_list(manifest, "tags", 3)
}

/// 插件分类 id：manifest `metadata.categoryId`。
///
/// TOML 里可能是普通字符串，也可能是 JSON 转义过的字符串（`"\"工具\""`），两种都认；
/// 空串 / 非字符串当缺省。
pub(crate) fn plugin_category_id(manifest: &PluginManifest) -> Option<String> {
    let raw = manifest.metadata.as_ref()?.get("categoryId")?;
    let text = match raw {
        serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(s) {
            Ok(serde_json::Value::String(inner)) => inner,
            _ => s.clone(),
        },
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub(crate) fn metadata_value(manifest: &PluginManifest, key: &str) -> Option<serde_json::Value> {
    let raw = manifest.metadata.as_ref()?.get(key)?;
    Some(match raw {
        serde_json::Value::String(s) => {
            serde_json::from_str(s).unwrap_or(serde_json::Value::Null)
        }
        other => other.clone(),
    })
}

/// 解析 metadata 中的本地化文本列表（`{zh, en}` 对象或纯字符串），最多 `limit` 条。
pub(crate) fn plugin_prompt_list(
    manifest: &PluginManifest,
    key: &str,
    limit: usize,
) -> Vec<PluginTagView> {
    let Some(parsed) = metadata_value(manifest, key) else {
        return Vec::new();
    };
    let items: Vec<&serde_json::Value> = match &parsed {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(_) => vec![&parsed],
        _ => return Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(PluginTagView {
                zh: s.trim().to_string(),
                en: s.trim().to_string(),
            }),
            serde_json::Value::Object(map) => {
                let zh = map
                    .get("zh")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let en = map
                    .get("en")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if zh.is_empty() && en.is_empty() {
                    None
                } else {
                    Some(PluginTagView {
                        zh: if zh.is_empty() { en.clone() } else { zh.clone() },
                        en: if en.is_empty() { zh.clone() } else { en },
                    })
                }
            }
            _ => None,
        })
        .take(limit)
        .collect()
}

pub(crate) fn is_expert_manifest(manifest: &PluginManifest) -> bool {
    let Some(serde_json::Value::Object(meta)) = manifest.metadata.as_ref() else {
        return false;
    };
    meta.get("expertType")
        .and_then(|v| v.as_str())
        .is_some_and(|t| !t.trim().is_empty())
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
    // 插件升级/文件变化不再要求重新授权：列表扫描不做全量文件指纹。
    let fingerprint = HashMap::new();
    let mut record = PluginRecord {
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
    apply_flags(&mut record, auth);
    record
}

/// 授权记录 key：`{scope}:{插件 id}`。
///
/// 身份取自 manifest 的 `[plugin].id`，**不是**目录路径：同一个插件在设置页（宿主视图）
/// 与回合内（容器 guest 视图）扫描出来的目录字符串不同，用路径做 key 会让两侧授权状态
/// 对不上。作用域前缀保证 user / workspace / server 同名插件互不覆盖。
fn auth_key(scope: PluginScope, plugin_id: &str) -> String {
    format!("{}:{}", scope.as_str(), plugin_id.trim())
}

/// 某条记录的授权 key。manifest 缺 `[plugin].id`（正常解析不会发生）时退回旧格式
/// （目录路径字符串）并 warn，不 panic——跨视图一致性在该退化路径上不保证。
fn auth_key_for_record(record: &PluginRecord) -> String {
    let plugin_id = record.manifest.plugin.id.trim();
    if plugin_id.is_empty() {
        log::warn!(
            "plugins: {} 缺少 [plugin].id，授权 key 退回目录路径（跨视图不保证一致）",
            record.dir.display()
        );
        return record.dir.to_string_lossy().to_string();
    }
    auth_key(record.scope, plugin_id)
}

/// key 是否已是 `{scope}:{id}` 新格式（旧格式是目录路径或裸插件 id）。
///
/// POSIX 路径不含 `:`；Windows 盘符前缀是单个字母，不会撞上作用域名。
fn is_namespaced_key(key: &str) -> bool {
    matches!(
        key.split_once(':').map(|(prefix, _)| prefix),
        Some("user" | "workspace" | "server")
    )
}

/// 目录路径里「插件根之后」的相对段：`…/.pointer/plugins/user/<id>` → `[plugins, user, <id>]`。
///
/// 旧格式授权 key 是路径字符串，宿主视图与 guest 视图只有前缀不同；比较相对段就能认出
/// 「同一个插件」，而不需要知道它来自哪一侧。
fn plugin_path_tail(path: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();
    let idx = parts
        .iter()
        .rposition(|part| part == USER_PLUGINS_DIR_NAME)?;
    Some(parts[idx..].to_vec())
}

/// 旧格式记录与某个插件目录的匹配强度（越高越可信）；`None` = 不是这个插件。
fn legacy_match_score(entry_dir: &str, record: &PluginRecord) -> Option<u8> {
    let dir = record.dir.to_string_lossy();
    if entry_dir == dir {
        return Some(3);
    }
    if let (Some(a), Some(b)) = (plugin_path_tail(entry_dir), plugin_path_tail(&dir)) {
        if a == b {
            return Some(2);
        }
    }
    // 更早的格式直接拿插件 id 当 key / dir。
    let bare = !entry_dir.contains('/') && !entry_dir.contains('\\');
    if bare && (entry_dir == record.id || entry_dir == record.manifest.plugin.id) {
        return Some(1);
    }
    None
}

/// 找这条记录对应的旧格式授权 key（多条候选取匹配度最高的，同分按 key 排序保证确定性）。
fn find_legacy_key(auth: &AuthStore, record: &PluginRecord) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for (key, entry) in &auth.plugins {
        if is_namespaced_key(key) {
            continue;
        }
        let Some(score) = legacy_match_score(&entry.dir, record) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some((best_score, best_key)) => {
                score > *best_score || (score == *best_score && key < best_key)
            }
        };
        if better {
            best = Some((score, key.clone()));
        }
    }
    best.map(|(_, key)| key)
}

/// 把旧格式授权记录迁到 [`auth_key`]（幂等：新 key 已存在就跳过，绝不覆盖已有授权）。
///
/// 返回是否发生了迁移——调用方需要回写文件并重算记录状态。
fn migrate_legacy_auth<'a>(
    auth: &mut AuthStore,
    records: impl Iterator<Item = &'a mut PluginRecord>,
) -> bool {
    let mut migrated = false;
    for record in records {
        if matches!(record.status, PluginStatus::Rejected(_)) {
            continue;
        }
        let key = auth_key_for_record(record);
        if auth.plugins.contains_key(&key) {
            continue;
        }
        let Some(legacy_key) = find_legacy_key(auth, record) else {
            continue;
        };
        let Some(entry) = auth.plugins.remove(&legacy_key) else {
            continue;
        };
        log::info!(
            "plugin auth: migrate {} → {} (plugin {})",
            legacy_key,
            key,
            record.manifest.plugin.id
        );
        auth.plugins.insert(key, entry);
        migrated = true;
    }
    migrated
}

/// 由授权记录推导（状态, 已授权, 已启用）。
fn resolve_flags(record: &PluginRecord, auth: &AuthStore) -> (PluginStatus, bool, bool) {
    if matches!(record.status, PluginStatus::Rejected(_)) {
        return (record.status.clone(), false, false);
    }
    let key = auth_key_for_record(record);
    let Some(entry) = auth.plugins.get(&key) else {
        return (PluginStatus::Discovered, false, false);
    };
    // 已授权插件按启用状态展示；文件/版本变化不触发重新授权，正常升级即可。
    let status = if entry.enabled {
        PluginStatus::Enabled
    } else {
        PluginStatus::Disabled
    };
    (status, true, entry.enabled)
}

fn apply_flags(record: &mut PluginRecord, auth: &AuthStore) {
    let (status, authorized, enabled) = resolve_flags(record, auth);
    record.status = status;
    record.authorized = authorized;
    record.enabled = enabled;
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

    /// 注册表要显式作用域：测试从当前线程绑定里取（与原 `current_plugin_scope` 同源）。
    /// 没有绑定就返回空串——等同旧实现「空桶 → 空列表 / 插件不存在」，不 panic。
    fn scope() -> String {
        crate::env::current_session()
            .map(|session| session.scope().id.clone())
            .unwrap_or_default()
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
            .scan_roots(
                &scope(),
                &[
                    (user_dir.clone(), PluginScope::User),
                    (ws_dir.clone(), PluginScope::Workspace),
                ],
            )
            .unwrap();

        assert_eq!(scanned, 2, "两个目录都被扫到了");
        assert_eq!(
            reg.list(&scope()).len(),
            1,
            "但记录以目录名为键，同名时只剩一个——这就是「插件从列表里消失」"
        );
    }

    #[test]
    fn plugin_skill_views_reads_expert_skill_summaries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("com.example.expert");
        fs::create_dir_all(dir.join("skills/demo-skill")).unwrap();
        fs::write(
            dir.join("pointer-plugin.toml"),
            r#"[plugin]
id = "com.example.expert"
name = "Expert"
version = "1.0.0"
api_version = "v1"

[skills]
path = "skills/"

[metadata]
expertType = "agent"
"#,
        )
        .unwrap();
        fs::write(
            dir.join("skills/demo-skill/SKILL.md"),
            "---\nname: demo-skill\ndescription: 专家技能描述\n---\n\n正文\n",
        )
        .unwrap();
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let skills = plugin_skill_views(&record, crate::env::process_io().as_ref());
        assert_eq!(
            skills,
            vec![PluginSkillView {
                id: "demo-skill".to_string(),
                name: "demo-skill".to_string(),
                description: "专家技能描述".to_string(),
            }]
        );
        let view = PluginView::from_record_with_skills(&record, false, skills);
        assert_eq!(view.skills.len(), 1);
        assert_eq!(view.skills[0].id, "demo-skill");
    }

    /// 专家技能摘要的展示名与 id 分开：有 `display_name` 用展示名，
    /// id 仍是稳定 slug（目录名）。
    #[test]
    fn plugin_skill_views_prefers_display_name_over_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("com.example.expert-display");
        fs::create_dir_all(dir.join("skills/pretty-skill")).unwrap();
        fs::write(
            dir.join("pointer-plugin.toml"),
            r#"[plugin]
id = "com.example.expert-display"
name = "Expert"
version = "1.0.0"
api_version = "v1"

[skills]
path = "skills/"

[metadata]
expertType = "agent"
"#,
        )
        .unwrap();
        fs::write(
            dir.join("skills/pretty-skill/SKILL.md"),
            "---\nname: Pretty Skill\ndescription: 展示名技能\ndisplay_name: 漂亮技能\n---\n\n正文\n",
        )
        .unwrap();
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let skills = plugin_skill_views(&record, crate::env::process_io().as_ref());
        assert_eq!(
            skills,
            vec![PluginSkillView {
                id: "pretty-skill".to_string(),
                name: "漂亮技能".to_string(),
                description: "展示名技能".to_string(),
            }]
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
        assert!(record.fingerprint.is_empty());
    }

    /// degraded 叠加只改 `status`，其余字段与 `from_record` 一致；未 degraded 时
    /// 两者完全等价（桌面端行为不能因为抽到 core 而变）。
    #[test]
    fn plugin_view_overlays_degraded_status() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let plain = PluginView::from_record(&record);
        assert_eq!(plain.status, "discovered");

        let degraded = PluginView::from_record_with_degraded(&record, true);
        assert_eq!(degraded.status, "degraded");
        assert_eq!(degraded.plugin_id, plain.plugin_id);
        assert_eq!(degraded.name, plain.name);
        assert_eq!(degraded.scope, plain.scope);
        assert_eq!(degraded.is_enabled, plain.is_enabled);
        assert_eq!(degraded.capabilities, plain.capabilities);

        let not_degraded = PluginView::from_record_with_degraded(&record, false);
        assert_eq!(not_degraded.status, plain.status);
    }

    #[test]
    fn plugin_view_marks_expert_from_manifest_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let expert = format!("{VALID}\n[metadata]\nexpertType = \"agent\"\n");
        let dir = write_plugin(tmp.path(), &expert);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        assert!(PluginView::from_record(&record).is_expert);

        let plain = write_plugin(tmp.path(), VALID);
        let plain_record = build_record(
            crate::env::process_io().as_ref(),
            &plain,
            PluginScope::User,
            &AuthStore::default(),
        );
        assert!(!PluginView::from_record(&plain_record).is_expert);
    }

    #[test]
    fn plugin_view_reads_category_id_from_manifest_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        // 普通字符串
        let plain = format!("{VALID}\n[metadata]\ncategoryId = \"investment-finance\"\n");
        let dir = write_plugin(tmp.path(), &plain);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let view = PluginView::from_record(&record);
        assert_eq!(view.category_id.as_deref(), Some("investment-finance"));
        let json = serde_json::to_string(&view).expect("serialize view");
        assert!(json.contains("\"categoryId\":\"investment-finance\""), "{json}");

        // TOML 里 JSON 转义过的字符串也认
        let escaped = format!("{VALID}\n[metadata]\ncategoryId = \"\\\"工具>信息查询\\\"\"\n");
        let dir = write_plugin(tmp.path(), &escaped);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        assert_eq!(
            PluginView::from_record(&record).category_id.as_deref(),
            Some("工具>信息查询")
        );

        // 空串 / 缺省：None，且不下发该字段
        let empty = format!("{VALID}\n[metadata]\ncategoryId = \"  \"\n");
        let dir = write_plugin(tmp.path(), &empty);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let view = PluginView::from_record(&record);
        assert_eq!(view.category_id, None);
        let json = serde_json::to_string(&view).expect("serialize view");
        assert!(!json.contains("categoryId"), "{json}");
    }

    #[test]
    fn auth_matching_enabled_resolves_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            auth_key_for_record(&record),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );
        let status = resolve_flags(&record, &auth).0;
        assert_eq!(status, PluginStatus::Enabled);
    }

    #[test]
    fn manifest_change_keeps_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            auth_key_for_record(&record),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );
        // 修改能力单元文件后仍保持启用，不要求重新授权
        fs::write(dir.join("skills/hello.md"), "# Changed\n").unwrap();
        let changed = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &auth);
        assert_eq!(changed.status, PluginStatus::Enabled);
    }

    #[test]
    fn auth_enabled_false_resolves_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_plugin(tmp.path(), VALID);
        let record = build_record(crate::env::process_io().as_ref(), &dir, PluginScope::User, &AuthStore::default());
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            auth_key_for_record(&record),
            AuthEntry {
                dir: dir.to_string_lossy().to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: false,
                enabled_at_ms: None,
            },
        );
        assert_eq!(
            resolve_flags(&record, &auth).0,
            PluginStatus::Disabled
        );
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
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        let rec = reg.get(&scope(), "com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Discovered);
        assert!(!rec.authorized);

        // authorize：记录哈希（enabled=false）
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        let rec = reg.get(&scope(), "com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Disabled);
        assert!(rec.authorized);

        // enable → Enabled
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get(&scope(), "com.example.demo").unwrap().status,
            PluginStatus::Enabled
        );

        // 修改能力单元文件后仍保持启用（正常升级，不要求重新授权）
        fs::write(dir.join("skills/hello.md"), "# Hello changed\n").unwrap();
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get(&scope(), "com.example.demo").unwrap().status,
            PluginStatus::Enabled
        );

        // 重新授权后再次启用
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get(&scope(), "com.example.demo").unwrap().status,
            PluginStatus::Enabled
        );

        // disable → Disabled
        reg.disable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get(&scope(), "com.example.demo").unwrap().status,
            PluginStatus::Disabled
        );

        // uninstall → 目录删除 + 记录清除
        reg.uninstall(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        assert!(!dir.exists());
        assert!(reg.get(&scope(), "com.example.demo").is_none());
    }

    #[test]
    fn uninstall_missing_id_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        assert!(reg.uninstall(crate::env::process_io().as_ref(), &scope(), "nope").is_err());
    }

    #[test]
    fn enable_before_authorize_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        // 未扫描/未授权时 enable 报错
        assert!(reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").is_err());
    }

    #[test]
    fn scan_detects_externally_removed_plugin() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let reg = PluginRegistry::with_auth_path(tmp.path().join("auth.json"));
        let _scope = bind_scope(root);
        let dir = write_plugin(root, VALID);
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert!(reg.get(&scope(), "com.example.demo").is_some());
        assert!(reg.take_disappeared(&scope()).is_empty());

        // 外部删除目录后，下一次扫描报告该插件「消失」。
        fs::remove_dir_all(&dir).unwrap();
        reg.scan_roots(&scope(), &[]).unwrap();
        assert_eq!(reg.take_disappeared(&scope()), vec!["com.example.demo".to_string()]);

        // 消费制：再次取为空。
        assert!(reg.take_disappeared(&scope()).is_empty());
    }

    #[test]
    fn uninstall_does_not_count_as_disappeared() {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonical_tmp(&tmp);
        let root = root.as_path();
        let reg = PluginRegistry::with_auth_path(root.join("auth.json"));
        let _scope = bind_scope(root);
        let dir = write_plugin(root, VALID);
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.uninstall(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        // 卸载后扫描：seen 已移除，不会误判为「外部消失」。
        reg.scan_roots(&scope(), &[]).unwrap();
        assert!(reg.take_disappeared(&scope()).is_empty());
    }

    #[test]
    fn same_id_different_dirs_keep_isolated_auth() {
        // 用户级与工作区级同名插件 id：授权 key 带作用域前缀（`{scope}:{id}`），
        // 一侧的授权/启用不会串到另一侧。
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let root_a = base.join("user-level");
        let root_b = base.join("workspace-level");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();
        let dir_a = write_plugin(&root_a, VALID);
        let dir_b = write_plugin(&root_b, VALID);
        let dir_a_key = auth_key(PluginScope::User, "com.example.demo");
        let dir_b_key = auth_key(PluginScope::Workspace, "com.example.demo");

        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let _scope = bind_scope(&base);
        // 仅 a 在场：授权 + 启用 → 记录 key 是 dir_a
        reg.scan_roots(&scope(), &[(dir_a.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        let auth = reg.load_auth(crate::env::process_io().as_ref());
        assert!(auth.plugins.contains_key(&dir_a_key));
        assert!(!auth.plugins.contains_key(&dir_b_key));

        // 仅 b 在场：同名插件仍是未授权（dir_a 的记录不串到 dir_b）
        reg.scan_roots(&scope(), &[(dir_b.clone(), PluginScope::Workspace)]).unwrap();
        let rec = reg.get(&scope(), "com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Discovered);
        assert!(!rec.authorized);

        // b 单独授权 → 两条记录并存（互不覆盖）
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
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
        reg.scan_roots(&scope(), &[(dir, PluginScope::User)]).unwrap();
        assert!(reg.get(&scope(), "com.example.demo").is_some());
        drop(first);
        let _second = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("plugin-b", tmp.path(), tmp.path(), tmp.path())
                .expect("session b"),
        );
        assert!(reg.get(&scope(), "com.example.demo").is_none());
        assert!(reg.list(&scope()).is_empty());
    }

    /// 授权 key 与路径视图无关：同一个插件在宿主视图（设置页扫描
    /// `{app_data}/users/<key>/home/.pointer/plugins/user/<id>`）与 guest 视图
    /// （容器回合内 `/home/pointer/.pointer/plugins/user/<id>`）下目录字符串不同，
    /// 但 key 必须一致，一条授权记录要能驱动两侧状态。
    #[test]
    fn auth_key_is_independent_of_path_view() {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let host_root = base.join("users/userkey/home/.pointer/plugins/user");
        let guest_root = base.join("guest-home/.pointer/plugins/user");
        fs::create_dir_all(&host_root).unwrap();
        fs::create_dir_all(&guest_root).unwrap();
        let host_dir = write_plugin(&host_root, VALID);
        let guest_dir = write_plugin(&guest_root, VALID);

        let host_record = build_record(
            crate::env::process_io().as_ref(),
            &host_dir,
            PluginScope::User,
            &AuthStore::default(),
        );
        let guest_record = build_record(
            crate::env::process_io().as_ref(),
            &guest_dir,
            PluginScope::User,
            &AuthStore::default(),
        );

        assert_ne!(
            host_record.dir, guest_record.dir,
            "两种视图下的目录字符串本来就不同"
        );
        assert_eq!(auth_key_for_record(&host_record), "user:com.example.demo");
        assert_eq!(
            auth_key_for_record(&guest_record),
            auth_key_for_record(&host_record),
            "同一插件必须产生同一个授权 key"
        );

        let mut auth = AuthStore::default();
        auth.plugins.insert(
            auth_key_for_record(&host_record),
            AuthEntry {
                dir: host_dir.to_string_lossy().to_string(),
                manifest_hash: host_record.manifest_hash.clone(),
                fingerprint: host_record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );
        assert_eq!(resolve_flags(&host_record, &auth).0, PluginStatus::Enabled);
        assert_eq!(resolve_flags(&guest_record, &auth).0, PluginStatus::Enabled);

        // 内容变化不再要求重新授权，跨视图仍保持启用。
        fs::write(guest_dir.join("skills/hello.md"), "# Changed\n").unwrap();
        let guest_changed = build_record(
            crate::env::process_io().as_ref(),
            &guest_dir,
            PluginScope::User,
            &auth,
        );
        assert_eq!(guest_changed.status, PluginStatus::Enabled);
    }

    /// 旧格式授权（key = 目录路径，宿主视图）必须继续生效：扫描 guest 视图时按
    /// 相对段认出同一插件，迁到新 key，并保持 enabled；迁移幂等。
    #[test]
    fn legacy_path_key_is_migrated_on_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let guest_root = base.join("guest-home/.pointer/plugins/user");
        fs::create_dir_all(&guest_root).unwrap();
        let dir = write_plugin(&guest_root, VALID);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );

        // 旧格式：key / dir 都是宿主视图路径；与 guest 目录只有前缀不同。
        let legacy_dir = format!(
            "{}/users/userkey/home/.pointer/plugins/user/com.example.demo",
            base.display()
        );
        let mut auth = AuthStore::default();
        auth.plugins.insert(
            legacy_dir.clone(),
            AuthEntry {
                dir: legacy_dir.clone(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: true,
                enabled_at_ms: Some(1),
            },
        );

        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let _scope = bind_scope(&base);
        reg.save_auth(crate::env::process_io().as_ref(), &auth).unwrap();

        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        assert_eq!(
            reg.get(&scope(), "com.example.demo").unwrap().status,
            PluginStatus::Enabled,
            "旧授权升级后必须继续生效"
        );

        let migrated = reg.load_auth(crate::env::process_io().as_ref());
        assert!(migrated.plugins.contains_key("user:com.example.demo"));
        assert!(
            !migrated.plugins.contains_key(&legacy_dir),
            "旧 key 迁移后必须清掉，否则每次扫描都会重迁"
        );
        assert!(migrated.plugins.get("user:com.example.demo").unwrap().enabled);

        // 幂等：再扫一次不新增记录，enabled 不丢。
        reg.scan_roots(&scope(), &[(dir, PluginScope::User)]).unwrap();
        let again = reg.load_auth(crate::env::process_io().as_ref());
        assert_eq!(again.plugins.len(), 1);
        assert!(again.plugins.get("user:com.example.demo").unwrap().enabled);
    }

    /// 更早的格式（key = 裸插件 id）同样迁移，不丢授权。
    #[test]
    fn legacy_id_key_is_migrated_on_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let root = base.join("plugins");
        let dir = write_plugin(&root, VALID);
        let record = build_record(
            crate::env::process_io().as_ref(),
            &dir,
            PluginScope::User,
            &AuthStore::default(),
        );

        let mut auth = AuthStore::default();
        auth.plugins.insert(
            "com.example.demo".to_string(),
            AuthEntry {
                dir: "com.example.demo".to_string(),
                manifest_hash: record.manifest_hash.clone(),
                fingerprint: record.fingerprint.clone(),
                enabled: false,
                enabled_at_ms: None,
            },
        );

        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let _scope = bind_scope(&base);
        reg.save_auth(crate::env::process_io().as_ref(), &auth).unwrap();

        reg.scan_roots(&scope(), &[(dir, PluginScope::User)]).unwrap();
        let rec = reg.get(&scope(), "com.example.demo").unwrap();
        assert_eq!(rec.status, PluginStatus::Disabled);
        assert!(rec.authorized);

        let migrated = reg.load_auth(crate::env::process_io().as_ref());
        assert_eq!(migrated.plugins.len(), 1);
        assert!(migrated.plugins.contains_key("user:com.example.demo"));
    }

    #[test]
    fn is_enabled_any_scope_reads_across_scopes_and_server_table() {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonical_tmp(&tmp);
        let dir = write_plugin(&base, VALID);
        let _scope = bind_scope(&base);
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let io = crate::env::process_io();
        let current_scope = scope();
        reg.scan_roots(&current_scope, &[(dir.clone(), PluginScope::User)])
            .unwrap();

        // 未启用 / 未知 id / 空 id → false
        assert!(!reg.is_enabled_any_scope("com.example.demo"));
        assert!(!reg.is_enabled_any_scope("com.example.unknown"));
        assert!(!reg.is_enabled_any_scope("   "));

        // 启用后：即使查询方 scope 没有任何记录（如 server 请求线程），仍返回 true。
        reg.authorize(io.as_ref(), &current_scope, "com.example.demo")
            .unwrap();
        reg.enable(io.as_ref(), &current_scope, "com.example.demo")
            .unwrap();
        reg.scan_roots(&current_scope, &[(dir.clone(), PluginScope::User)])
            .unwrap();
        assert!(reg.is_enabled_any_scope("com.example.demo"));
        assert!(
            reg.get("some-other-scope", "com.example.demo").is_none(),
            "前提：另一个 scope 查不到记录"
        );
        assert!(reg.get("", "com.example.demo").is_none());

        // 禁用后 → false
        reg.disable(io.as_ref(), &current_scope, "com.example.demo")
            .unwrap();
        assert!(!reg.is_enabled_any_scope("com.example.demo"));

        // server 表中的 Enabled 插件也算全局启用。
        let server_root = base.join("server-plugins");
        let server_dir = server_root.join("com.example.srv");
        fs::create_dir_all(server_dir.join("skills")).unwrap();
        fs::write(
            server_dir.join("pointer-plugin.toml"),
            VALID.replace("com.example.demo", "com.example.srv"),
        )
        .unwrap();
        reg.scan_server_plugins_in(&server_root).unwrap();
        assert!(reg.is_enabled_any_scope("com.example.srv"));
    }
}
