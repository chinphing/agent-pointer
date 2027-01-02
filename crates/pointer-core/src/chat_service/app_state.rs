use anyhow::Context;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Mutex as TokioMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

use crate::extensions::ExtensionRegistry;
use crate::models::{DebugSessionSettings, EffectiveSettingsView, PlatformSettings, UserSettings};
use crate::platform_auth::{PlatformLoginCredentials, SharedPlatformAuth};
use crate::platform_config::{
    apply_login_llm_credentials, apply_login_llm_provider_api_keys, apply_login_media_oss,
    apply_login_platform_providers, finalize_merged_settings, PlatformConfigManager,
    SharedPlatformConfig,
};
use crate::skills::SkillRegistry;
use crate::storage;
use crate::tools::ToolRegistry;
use crate::web_request_auth::WebSessionAuth;

const TERMINAL_SCOPE_SEP: &str = "\u{1f}ptr_tool_scope\u{1f}";

/// 等待 UI 回话的 oneshot，按「会话作用域 → 工具调用 id」两层存放。
///
/// 会话是**容器**的一部分，不是 value 里的一个字段：取消一次运行就是摘掉自己那
/// 一格，别的会话的 waiter 在类型上就不可能被顺手释放。扁平 `HashMap<tool_call_id,
/// Sender>` 只能整表 `drain()`，那就是「停 A 会话把 B 会话的卡片判成已取消」的来源。
pub type ScopedWaiters<T> = HashMap<String, HashMap<String, oneshot::Sender<T>>>;

/// 归一化到 IM base 会话：桌面插入传 conv、IM 取消传 base，归一化后同一个 key。
pub fn wait_scope(conversation_id: &str) -> String {
    crate::channel_outbound::im_base_conversation_id(conversation_id).to_string()
}

/// 登记一个 waiter。
pub fn insert_scoped_waiter<T>(
    waiters: &mut ScopedWaiters<T>,
    conversation_id: &str,
    tool_call_id: &str,
    tx: oneshot::Sender<T>,
) {
    waiters
        .entry(wait_scope(conversation_id))
        .or_default()
        .insert(tool_call_id.to_string(), tx);
}

/// 取走一个 waiter（用户提交 / 审批）。只在本会话那格里找。
pub fn take_scoped_waiter<T>(
    waiters: &mut ScopedWaiters<T>,
    conversation_id: &str,
    tool_call_id: &str,
) -> Option<oneshot::Sender<T>> {
    let scope = wait_scope(conversation_id);
    let bucket = waiters.get_mut(&scope)?;
    let tx = bucket.remove(tool_call_id);
    if bucket.is_empty() {
        waiters.remove(&scope);
    }
    tx
}

/// 取消一次运行：摘掉整个作用域，不做键扫描。
pub fn take_scope_waiters<T>(
    waiters: &mut ScopedWaiters<T>,
    conversation_id: &str,
) -> Vec<oneshot::Sender<T>> {
    waiters
        .remove(&wait_scope(conversation_id))
        .map(|bucket| bucket.into_values().collect())
        .unwrap_or_default()
}

/// 某个 agent 的最终技能启用结果（UI 与运行时同源）。
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSkillIds {
    /// 实际解析的 agent id（请求的 agent 不存在时回落到默认 agent）。
    pub agent_id: String,
    /// 最终启用列表，已排序去重。
    pub ids: Vec<String>,
    /// 启用列表里注册表没有的 id：包没下载或被企业策略隐藏。
    pub missing: Vec<String>,
    /// 注册表里企业 `activation = default_on` 的技能 id。
    pub default_enabled: Vec<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ToolExecutionScope {
    pub conversation_id: String,
    pub agent_instance_id: Option<String>,
    pub tool_call_id: String,
}

impl ToolExecutionScope {
    pub fn new(
        conversation_id: impl Into<String>,
        agent_instance_id: Option<&str>,
        tool_call_id: impl Into<String>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            agent_instance_id: agent_instance_id.map(str::to_string),
            tool_call_id: tool_call_id.into(),
        }
    }

    /// Prefer sub-agent / self-fork instance, then lead; `None` keeps legacy keys.
    pub fn from_agent_contexts(
        conversation_id: impl Into<String>,
        lead_instance_id: Option<&str>,
        sub_instance_id: Option<&str>,
        tool_call_id: impl Into<String>,
    ) -> Self {
        Self::new(
            conversation_id,
            sub_instance_id.or(lead_instance_id),
            tool_call_id,
        )
    }

    fn instance_key(&self) -> &str {
        self.agent_instance_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("legacy")
    }

    pub fn abort_key(&self) -> String {
        format!(
            "{}{TERMINAL_SCOPE_SEP}{}{TERMINAL_SCOPE_SEP}{}",
            self.conversation_id,
            self.instance_key(),
            self.tool_call_id
        )
    }

    pub fn output_trace_key(&self) -> String {
        self.abort_key()
    }

    pub fn pending_input_key(&self, request_id: &str) -> String {
        format!(
            "{}{TERMINAL_SCOPE_SEP}{}",
            self.abort_key(),
            request_id.trim()
        )
    }

    pub fn log_fields(&self) -> String {
        format!(
            "conversation_id={} agent_instance_id={} tool_call_id={}",
            self.conversation_id,
            self.instance_key(),
            self.tool_call_id
        )
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TerminalPendingInputKey {
    scope: ToolExecutionScope,
    request_id: String,
}

#[derive(Default)]
pub struct FileWriteLockManager {
    locks: TokioMutex<HashMap<PathBuf, Arc<TokioMutex<()>>>>,
}

impl FileWriteLockManager {
    fn normalize_existing_or_future_path(
        ctx: &crate::session_ctx::SessionCtx,
        path: &Path,
    ) -> anyhow::Result<PathBuf> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(stored) = stored_user_path_target(ctx, path) {
            // 同一文件有两种写法：存库形态 `data:workspaces/...` 与环境内绝对路径。
            // 锁键必须先归一到环境命名空间，否则并发写同一个文件会拿到两把锁。
            stored
        } else {
            let root = crate::tools::file::resolve_tool_workspace_root(ctx)
                .map_err(|error| anyhow::anyhow!("无法解析文件锁工作目录: {error}"))?;
            root.join(path)
        };
        // Callers (file_write/file_edit) must pass already-resolved paths.
        // Strip `.` and reject `..` before walking parents so missing targets
        // cannot absorb ParentDir into an existing ancestor and escape the key.
        let mut cleaned = PathBuf::new();
        for component in absolute.components() {
            match component {
                Component::Prefix(_) | Component::RootDir => {
                    cleaned.push(component.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    return Err(anyhow::anyhow!("文件锁路径含非法组件"));
                }
                Component::Normal(part) => cleaned.push(part),
            }
        }
        let mut probe = cleaned.clone();
        let mut missing_suffix = PathBuf::new();
        // 存在性与规范化都问分发点给出的环境：容器档位下锁的是 `~/.pointer/...`，
        // 宿主文件系统上看不到这些路径。
        let env = ctx.io();
        let canonical_base = loop {
            if env.exists(&probe) {
                break env.canonicalize(&probe).map_err(|error| {
                    anyhow::anyhow!("无法规范化文件锁路径: {error}")
                })?;
            }
            let Some(name) = probe.file_name().map(PathBuf::from) else {
                return Err(anyhow::anyhow!(
                    "无法为不存在的目标找到可规范化父目录: {}",
                    absolute.display()
                ));
            };
            let mut next_suffix = name;
            next_suffix.push(&missing_suffix);
            missing_suffix = next_suffix;
            if !probe.pop() {
                return Err(anyhow::anyhow!(
                    "无法为不存在的目标找到可规范化父目录: {}",
                    absolute.display()
                ));
            }
        };
        for component in missing_suffix.components() {
            if !matches!(component, Component::Normal(_)) {
                return Err(anyhow::anyhow!("文件锁路径含非法组件"));
            }
        }
        let normalized = if missing_suffix.as_os_str().is_empty() {
            canonical_base
        } else {
            canonical_base.join(missing_suffix)
        };
        #[cfg(windows)]
        {
            Ok(PathBuf::from(normalized.to_string_lossy().to_lowercase()))
        }
        #[cfg(not(windows))]
        {
            Ok(normalized)
        }
    }

    pub async fn lock_path(
        &self,
        ctx: &crate::session_ctx::SessionCtx,
        path: &Path,
    ) -> anyhow::Result<(OwnedMutexGuard<()>, Duration, PathBuf)> {
        let normalized = Self::normalize_existing_or_future_path(ctx, path)?;
        let lock = {
            let mut locks = self.locks.lock().await;
            locks
                .entry(normalized.clone())
                .or_insert_with(|| Arc::new(TokioMutex::new(())))
                .clone()
        };
        let wait_started = Instant::now();
        let guard = lock.lock_owned().await;
        Ok((guard, wait_started.elapsed(), normalized))
    }
}

/// 存库形态的用户路径（`data:...` / `home:...`）→ 环境命名空间里的绝对路径。
///
/// 文件锁键只认环境路径：同一个文件既可能以存库形态 `data:workspaces/x/a.txt`
/// 出现，也可能以环境内绝对路径 `~/.pointer/workspaces/x/a.txt` 出现，两种写法必须落到
/// 同一把锁，否则并发写同一个文件时不互斥。
///
/// 不是存库形态（普通相对路径 / 宿主绝对路径）返回 `None`，由调用方按工作区解析。
fn stored_user_path_target(
    ctx: &crate::session_ctx::SessionCtx,
    path: &Path,
) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    let stored = crate::user_data_paths::UserRelPath::decode(&text).ok()?;
    let root = match stored.root {
        crate::user_data_paths::UserRootKind::Home => ctx.home_root(),
        crate::user_data_paths::UserRootKind::Data => ctx.data_root(),
    };
    if root.as_os_str().is_empty() {
        return None;
    }
    Some(root.join(&stored.rel))
}

fn remove_terminal_input_by_request_id(
    pending: &mut HashMap<
        TerminalPendingInputKey,
        std::sync::mpsc::Sender<crate::tools::terminal::TerminalInputResolution>,
    >,
    request_id: &str,
) -> Option<std::sync::mpsc::Sender<crate::tools::terminal::TerminalInputResolution>> {
    let matches: Vec<_> = pending
        .keys()
        .filter(|key| key.request_id == request_id)
        .cloned()
        .collect();
    match matches.as_slice() {
        [] => None,
        [key] => pending.remove(key),
        _ => {
            log::warn!(
                "terminal: ambiguous pending input request_id={} matching_scopes={}",
                request_id,
                matches.len()
            );
            None
        }
    }
}

/// 当前线程绑定的插件作用域 id；没有绑定就返回空串。
///
/// 注册表不再自己查线程绑定：入口读一次这里再显式下传。空串与旧实现
/// 「没有作用域 → 空桶 → 空列表 / 插件不存在」等价，不 panic。
fn bound_plugin_scope() -> String {
    crate::env::current_session()
        .map(|session| session.scope().id.clone())
        .unwrap_or_default()
}

/// 按 PluginRegistry 当前状态装配/注销插件能力（幂等）。
/// - `Enabled` 插件 → [`crate::plugins::activation::activate_plugin`] 注册其工具/skill/agent/rule；
/// - 其余（Discovered/Disabled/NeedsReauth/Rejected）→ 先按 plugin_id 注销（防止上次残留）。
// 参数是「5 个注册表 + 注册表 + 作用域 + 环境」，都是装配必需的显式输入；收成结构体
// 只是把同一份东西换个名字，反而让调用点更难读。
#[allow(clippy::too_many_arguments)]
fn apply_plugins(
    tools: &crate::tools::ToolRegistry,
    skills: &crate::skills::SkillRegistry,
    agents: &crate::agents::AgentRegistry,
    extensions: &crate::extensions::ExtensionRegistry,
    hooks: &crate::dispatcher::HookRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    scope: &str,
    env: Option<&std::sync::Arc<dyn crate::env::Environment>>,
) {
    // 目录被外部删除的插件已从 registry 消失（遍历不到），先注销其残留能力。
    for id in plugins.take_disappeared(scope) {
        crate::plugins::activation::deactivate_plugin(
            tools, skills, agents, extensions, hooks, &id,
        );
    }
    for record in plugins.list(scope) {
        if record.status == crate::plugins::registry::PluginStatus::Enabled {
            // 装配要读插件目录：没有用户环境就没法判定路径属于哪一侧，跳过而不是按宿主读。
            let Some(env) = env else {
                log::warn!(
                    "plugin {}: 跳过装配（当前线程没有用户执行环境）",
                    record.id
                );
                continue;
            };
            if let Err(err) = crate::plugins::activation::activate_plugin(
                tools, skills, agents, extensions, hooks, &record, env,
            ) {
                log::warn!("plugin {}: 装配失败: {err:#}", record.id);
            }
        } else {
            crate::plugins::activation::deactivate_plugin(
                tools, skills, agents, extensions, hooks, &record.id,
            );
        }
    }
}

/// 按 PluginRegistry 当前状态对齐 MCP 会话：`Enabled` 插件建立会话并注册其工具
/// （已有会话则跳过，避免重复启动子进程）；其余状态关闭会话（工具由
/// `deactivate_plugin` 注销）。
///
/// `keep`：即使插件未全局启用也要保留 MCP 会话的插件 id（当前被会话召唤的专家）。
fn sync_mcp_sessions(
    tools: &crate::tools::ToolRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    sessions: &crate::plugins::mcp::McpSessionManager,
    scope: &str,
    keep: &HashSet<String>,
) {
    for record in plugins.list(scope) {
        if record.status == crate::plugins::registry::PluginStatus::Enabled {
            if sessions.has_session(&record.id) {
                continue;
            }
            match crate::plugins::mcp::activate_mcp_servers(tools, &record) {
                Ok(clients) => sessions.register(&record.id, clients),
                Err(e) => log::warn!("plugin {}: MCP 装配失败: {e:#}", record.id),
            }
        } else if keep.contains(&record.id) {
            // 未全局启用但正被会话召唤：保留运行时（召唤会话自己负责装配）。
            continue;
        } else {
            let n = sessions.shutdown_plugin(&record.id);
            if n > 0 {
                log::info!("plugin {}: 关闭 {} 个 MCP 会话", record.id, n);
            }
        }
    }
}

/// P2b：按全局 MCP 配置对齐会话（不绑定插件状态）：有声明且无会话 → 启动 +
/// 注册工具（命名 `mcp.<server>.<tool>`）；无声明 → 关闭并清理。
fn sync_global_mcp_sessions(
    tools: &crate::tools::ToolRegistry,
    global_mcp: &RwLock<GlobalMcpConfig>,
    sessions: &crate::plugins::mcp::McpSessionManager,
) {
    // 写锁贯穿整个 检查→装配→注册 序列：watchdog 与 reload 必须互斥，
    // 否则并发一方会在另一方装配途中注销工具/关闭会话（竞态丢工具）。
    let cfg = global_mcp.write();
    sync_global_mcp_sessions_locked(tools, &cfg, sessions);
}

/// 调用方必须已持有 `global_mcp` 写锁（见 [`sync_global_mcp_sessions`]）。
fn sync_global_mcp_sessions_locked(
    tools: &crate::tools::ToolRegistry,
    cfg: &GlobalMcpConfig,
    sessions: &crate::plugins::mcp::McpSessionManager,
) {
    use crate::plugins::mcp::GLOBAL_MCP_KEY;
    if cfg.decls.is_empty() {
        let n = sessions.shutdown_plugin(GLOBAL_MCP_KEY);
        if n > 0 {
            log::info!("全局 MCP: 关闭 {n} 个会话（配置已清空）");
        }
        return;
    }
    if sessions.has_session(GLOBAL_MCP_KEY) {
        return;
    }
    match crate::plugins::mcp::activate_global_mcp_servers(tools, &cfg.decls, &cfg.base_dir) {
        Ok(clients) => sessions.register(GLOBAL_MCP_KEY, clients),
        Err(e) => {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            sessions.mark_failure(GLOBAL_MCP_KEY, &format!("{e:#}"), now_ms);
            log::warn!("全局 MCP: 装配失败: {e:#}");
        }
    }
}

/// MCP watchdog 轮询间隔（毫秒）。
const MCP_WATCHDOG_INTERVAL_MS: u64 = 2_000;

/// MCP watchdog 单轮，分两段（设计稿 §3D）：
///
/// 1. **插件段**——插件声明的 MCP server 是用户树资源，按用户逐个绑定环境后重启；
/// 2. **全局段**——`__global__` 是进程级配置，不需要身份，保持原样。
///
/// pub(crate)：供 e2e 测试手动驱动一轮。
pub(crate) fn mcp_watchdog_cycle(
    tools: &crate::tools::ToolRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    sessions: &crate::plugins::mcp::McpSessionManager,
    global_mcp: &RwLock<GlobalMcpConfig>,
) {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    restart_plugin_mcp_sessions(tools, plugins, sessions, now_ms);
    restart_global_mcp_session(tools, sessions, global_mcp, now_ms);
}

/// 插件段：对每个已知用户绑定其执行环境，再跑一次「已启用插件的 MCP 会话」检查。
///
/// 用户来源见 [`crate::user_ctx::known_users_including_bound`]（磁盘已知用户 +
/// 当前线程已绑定的用户）。单个用户环境建不出来（容器档位下沙箱没起）时只记日志
/// 并跳过该用户——不能让整个循环 panic 或中断，也不能回落到宿主环境。
fn restart_plugin_mcp_sessions(
    tools: &crate::tools::ToolRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    sessions: &crate::plugins::mcp::McpSessionManager,
    now_ms: u64,
) {
    for uid in crate::user_ctx::known_users_including_bound() {
        // 已绑定的同一用户沿用它（设置页 / 回合内 / 测试驱动），不再建第二份环境。
        let bound = crate::env::current_session()
            .filter(|session| crate::env::session_env::session_env_matches_user(session, &uid));
        let session = match bound {
            Some(session) => session,
            None => match crate::user_ctx::get_or_create(&uid) {
                Ok(user) => match crate::env::SessionEnv::wrap(&uid, "", user.io_arc()) {
                    Ok(session) => session,
                    Err(error) => {
                        log::warn!("mcp watchdog: 用户 {uid} 的环境不可绑定: {error:#}");
                        continue;
                    }
                },
                // 每 2 秒一轮，失败用户（容器档位没有运行中的沙箱）只记 debug，避免刷屏。
                Err(error) => {
                    log::debug!("mcp watchdog: 跳过用户 {uid}（没有可用的执行环境）: {error:#}");
                    continue;
                }
            },
        };
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.clone());
        let _env = crate::env::EnvironmentGuard::enter(session);
        restart_plugin_mcp_sessions_for_current_user(tools, plugins, sessions, now_ms);
    }
}

/// 对**当前绑定用户**的已启用插件做一轮 MCP 会话检查。
///
/// 会话不存在或全部进程已退出时（受指数退避约束）重建：关旧进程 → 注销 MCP 工具
/// （保留 sidecar 工具）→ 重新启动 + 注册。连续失败达上限进入 degraded。
fn restart_plugin_mcp_sessions_for_current_user(
    tools: &crate::tools::ToolRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    sessions: &crate::plugins::mcp::McpSessionManager,
    now_ms: u64,
) {
    use crate::plugins::registry::PluginStatus;
    let scope = bound_plugin_scope();
    for record in plugins.list(&scope) {
        if record.status != PluginStatus::Enabled {
            continue;
        }
        if record.manifest.mcp_servers.server.is_empty() {
            continue;
        }
        let alive = sessions.has_session(&record.id) && sessions.any_alive(&record.id);
        if alive {
            continue;
        }
        let st = sessions.status(&record.id).unwrap_or_default();
        if st.degraded {
            continue;
        }
        if now_ms < st.next_attempt_ms {
            continue;
        }
        // 重建：shutdown 幂等（无会话也安全）
        sessions.shutdown_plugin(&record.id);
        tools.unregister_mcp_by_plugin(&record.id);
        match crate::plugins::mcp::activate_mcp_servers(tools, &record) {
            Ok(clients) => {
                sessions.register(&record.id, clients);
                log::info!("plugin {}: MCP 会话已（重新）建立", record.id);
            }
            Err(e) => {
                sessions.mark_failure(&record.id, &format!("{e:#}"), now_ms);
                log::warn!(
                    "plugin {}: MCP 会话建立失败（第 {} 次）: {e:#}",
                    record.id,
                    st.restart_count + 1
                );
            }
        }
    }
}

/// 全局段（进程级，不需要身份）：`__global__` 会话的检查与重建。
///
/// 写锁贯穿 检查→重建→注册 全程，与 `reload_global_mcp` 互斥；否则并发 reload
/// 会在本循环装配途中（或反之）注销工具/关闭会话，造成工具短暂丢失的竞态。
fn restart_global_mcp_session(
    tools: &crate::tools::ToolRegistry,
    sessions: &crate::plugins::mcp::McpSessionManager,
    global_mcp: &RwLock<GlobalMcpConfig>,
    now_ms: u64,
) {
    use crate::plugins::mcp::GLOBAL_MCP_KEY;
    let cfg = global_mcp.write();
    if cfg.decls.is_empty() {
        return;
    }
    let alive = sessions.has_session(GLOBAL_MCP_KEY) && sessions.any_alive(GLOBAL_MCP_KEY);
    if alive {
        return;
    }
    let st = sessions.status(GLOBAL_MCP_KEY).unwrap_or_default();
    if st.degraded {
        return;
    }
    if now_ms < st.next_attempt_ms {
        return;
    }
    sessions.shutdown_plugin(GLOBAL_MCP_KEY);
    tools.unregister_mcp_by_plugin(GLOBAL_MCP_KEY);
    match crate::plugins::mcp::activate_global_mcp_servers(tools, &cfg.decls, &cfg.base_dir) {
        Ok(clients) => {
            sessions.register(GLOBAL_MCP_KEY, clients);
            log::info!("全局 MCP: 会话已（重新）建立");
        }
        Err(e) => {
            sessions.mark_failure(GLOBAL_MCP_KEY, &format!("{e:#}"), now_ms);
            log::warn!(
                "全局 MCP: 会话建立失败（第 {} 次）: {e:#}",
                st.restart_count + 1
            );
        }
    }
}

/// 把当前 Enabled 的**普通插件**技能幂等合并进 general 的 agentSkillState（落盘）。
/// 专家自带技能只在会话召唤时加载，不参与这里的自动启用。
/// 独立自由函数：`AppState::new` 阶段实例尚未构造完成，可直接基于 registry 调用。
fn reconcile_enabled_plugin_skills(
    skills: &crate::skills::SkillRegistry,
    plugins: &crate::plugins::registry::PluginRegistry,
    scope: &str,
) -> anyhow::Result<()> {
    let enabled_ids: Vec<String> = plugins
        .list(scope)
        .iter()
        // 专家技能只在召唤会话的 overlay 里加载，不自动并入 general。
        .filter(|r| {
            r.status == crate::plugins::registry::PluginStatus::Enabled && !r.is_expert()
        })
        .map(|r| r.id.clone())
        .collect();
    if enabled_ids.is_empty() {
        return Ok(());
    }
    let mut user = crate::storage::load_user_settings().unwrap_or_default();
    let mut changed = false;
    for plugin_id in &enabled_ids {
        let skill_ids: Vec<String> = skills
            .list()
            .iter()
            .filter(|s| s.plugin_id.as_deref() == Some(plugin_id.as_str()))
            .map(|s| s.id.clone())
            .collect();
        let toggles = user
            .agent_skill_state
            .entry("general".to_string())
            .or_default();
        for id in &skill_ids {
            if toggles.get(id) != Some(&crate::models::SkillToggle::On) {
                toggles.insert(id.clone(), crate::models::SkillToggle::On);
                changed = true;
            }
        }
    }
    if changed {
        crate::storage::save_user_settings(&user)?;
    }
    Ok(())
}

/// P2b：全局（非插件）MCP 配置——来自 `pointer-server.toml` 的
/// `[[mcp_servers.server]]` 声明 + 配置文件所在目录（相对 command 解析基准）。
#[derive(Debug, Clone, Default)]
pub struct GlobalMcpConfig {
    pub decls: Vec<crate::plugins::manifest::McpServerDecl>,
    pub base_dir: PathBuf,
}

impl GlobalMcpConfig {
    /// 读取全局 MCP 配置：**界面配置（user_settings）优先**；为空时回退
    /// `pointer-server.toml`（兼容旧配置）。桌面/测试未走 `load_server_config`
    /// 时轻量重解析（只读文件，无 env/部署模式副作用）。
    pub fn from_server_config() -> Self {
        let user = crate::storage::load_user_settings().unwrap_or_default();
        if !user.global_mcp_servers.is_empty() {
            return Self {
                decls: user.global_mcp_servers,
                base_dir: PathBuf::from("."),
            };
        }
        if let Some((decls, base_dir)) = crate::server_config::mcp_servers_from_config() {
            return Self { decls, base_dir };
        }
        match crate::server_config::reload_mcp_servers_config() {
            Ok(Some((decls, base_dir))) => Self { decls, base_dir },
            _ => Self::default(),
        }
    }
}

/// P2b：全局 MCP server 视图（管理 API / UI 展示）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalMcpServerView {
    pub name: String,
    pub command: String,
    pub transport: String,
    /// healthy | crashed | degraded | stopped
    pub status: String,
    pub restart_count: u32,
    pub last_error: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    /// 该 server 当前已注册的工具（未连接/注册失败时为空）。
    pub tools: Vec<crate::tools::McpToolBrief>,
}

/// P2b：全局 MCP 总览（decls + 运行状态）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalMcpView {
    pub servers: Vec<GlobalMcpServerView>,
    pub enabled: bool,
}

/// 连接器 CLI 后台动作（登录 / 安装）状态表：`<user-key>:<connector-id>` → 运行时状态。
pub type ConnectorCliActionMap = Mutex<
    HashMap<String, Arc<Mutex<crate::connectors::cli::CliActionRuntime>>>,
>;

/// CLI 运行态 map 的 key：带用户维度，避免多用户互相覆盖 / 取消对方的登录安装。
fn connector_cli_action_key(session_user_id: &str, connector_id: &str) -> String {
    format!("{}:{connector_id}", crate::user_key::user_key(session_user_id))
}

/// 会话级召唤：按会话生效的专家插件 + 技能选择（不改全局插件启用状态）。
///
/// `expert_id` 是会话级状态，会落库到 `conversations.summon_expert_id`（重启后
/// 由 [`AppState::session_summons`] 懒加载恢复）；`skill_ids` 是一次性引用，
/// 只在内存，回合开始取出即清。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummons {
    /// 被召唤的专家插件 id（`None` = 本会话不召唤专家）。
    #[serde(default)]
    pub expert_id: Option<String>,
    /// 本会话额外注入的技能 id（用户选中的技能）。
    #[serde(default)]
    pub skill_ids: Vec<String>,
}

impl SessionSummons {
    /// 去空白 / 去重后的规范化形态；空字符串视作未设置。
    fn normalized(mut self) -> Self {
        self.expert_id = self
            .expert_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        self.skill_ids = self
            .skill_ids
            .into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
        self.skill_ids.sort();
        self.skill_ids.dedup();
        self
    }

    pub fn is_empty(&self) -> bool {
        self.expert_id.is_none() && self.skill_ids.is_empty()
    }
}

/// 本回合生效的会话召唤：回合专用注册表 + 专家 lead + 要注入的技能。
pub struct TurnSummons {
    pub skills: Arc<SkillRegistry>,
    pub agents: Arc<crate::agents::AgentRegistry>,
    /// 本回合 lead 的 agent id（覆盖 request / 全局 lead）。
    ///
    /// 召唤专家且 base 继承成功时是 **base agent id**（如 `general` / `computer`）：
    /// 本回合 `agents` 注册表里该 id 下是「base + 专家层」合成的 lead 视图；
    /// base 不可用（回退旧行为）时是专家自己的 agent id；未召唤 → `None`。
    pub lead_agent_id: Option<String>,
    /// 被召唤的专家插件 id（未召唤 / 插件不存在 → `None`）。
    pub expert_id: Option<String>,
    /// 被召唤专家的展示名（lead 专家 agent 的 `name`，缺省回退插件名；未召唤 → `None`）。
    pub expert_name: Option<String>,
    /// 写入本回合 lead 的 `On` 开关的技能（仅专家插件自带技能，进技能索引）。
    pub skill_ids: Vec<String>,
    /// 用户本回合显式引用的技能（chip / `/技能`），只注入正文 + 启用工具，不进技能索引。
    pub explicit_skill_ids: Vec<String>,
    /// 回合级 summons override 进入前的快照（仅 override 回合为 `Some`）。
    /// 调用方把它交给 [`TurnSummonsOverrideGuard`]，回合结束（成功 / 错误 /
    /// 取消）时由 guard 的 `Drop` 还原原 overlay 并释放临时运行时。
    pub override_snapshot: Option<TurnSummonsOverrideSnapshot>,
}

/// 回合级 summons override 进入前的快照。
///
/// 记录该会话原来的 skill / agent overlay、临时召唤登记表里的旧值，以及本次
/// override 的专家 id；由 [`AppState::restore_turn_summons_override`] 消费。
pub struct TurnSummonsOverrideSnapshot {
    conversation_id: String,
    skill_overlay: Option<Arc<SkillRegistry>>,
    agent_overlay: Option<Arc<crate::agents::AgentRegistry>>,
    previous_override: Option<SessionSummons>,
    registered_override: bool,
    expert_id: Option<String>,
}

/// 回合级 summons override 的还原 guard。
///
/// 回合结束（正常返回、错误、取消导致 future 被 drop、panic 展开）时自动恢复
/// 进入 override 前的 skill / agent overlay，移除临时召唤登记，并释放不再被
/// 任何会话召唤 / 未全局启用的专家插件运行时。
pub struct TurnSummonsOverrideGuard {
    state: Arc<AppState>,
    snapshot: Option<TurnSummonsOverrideSnapshot>,
}

impl TurnSummonsOverrideGuard {
    pub fn new(state: Arc<AppState>, snapshot: TurnSummonsOverrideSnapshot) -> Self {
        Self {
            state,
            snapshot: Some(snapshot),
        }
    }
}

impl Drop for TurnSummonsOverrideGuard {
    fn drop(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            self.state.restore_turn_summons_override(snapshot);
        }
    }
}

impl TurnSummons {
    /// 把专家插件技能写成 lead 的 `On` 开关，交给 `build_plan` 解析并注入技能索引。
    pub fn apply_skill_toggles(
        &self,
        agent_skill_state: &mut crate::models::AgentSkillState,
        lead_agent_id: Option<&str>,
    ) {
        if self.skill_ids.is_empty() {
            return;
        }
        let lead = lead_agent_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(crate::agents::DEFAULT_LEAD_AGENT_ID);
        let toggles = agent_skill_state.entry(lead.to_string()).or_default();
        for id in &self.skill_ids {
            toggles.insert(id.clone(), crate::models::SkillToggle::On);
        }
    }
}

pub struct AppState {
    pub tools: Arc<ToolRegistry>,
    /// Per-user skill catalogs (keyed by `user_key`). Prefer [`Self::skills_for`] /
    /// [`Self::skills`] over holding a single process-global registry.
    pub skill_store: Arc<crate::skills::SkillRegistryStore>,
    /// Per-user agent catalogs (builtins seeded per bucket).
    pub agent_store: Arc<crate::agents::AgentRegistryStore>,
    /// 会话级召唤（conversation_id → 专家插件 + 技能选择）。
    ///
    /// 专家选择落库到 `conversations.summon_expert_id`，内存未命中时懒加载；
    /// 技能引用只在内存（一次性）。
    pub session_summons: Mutex<HashMap<String, SessionSummons>>,
    /// 回合级召唤 override（cron 任务配置等）：conversation_id → 本回合生效的
    /// override。只在回合内存在，不落库、不读 / 写 `session_summons`；仅用于
    /// `summoned_expert_ids()` 在回合内保持 override 专家的插件运行时。
    pub turn_summons_overrides: Mutex<HashMap<String, SessionSummons>>,
    pub computer_state: Arc<crate::agents::computer::ComputerState>,
    pub platform_auth: SharedPlatformAuth,
    pub platform_config: SharedPlatformConfig,
    pub task_board_store: Arc<crate::task_board::TaskBoardStore>,
    pub file_write_locks: Arc<FileWriteLockManager>,
    pub memory_store: Arc<crate::memory::MemoryStore>,
    pub session_index: Arc<crate::session_search::SessionIndex>,
    /// Lifecycle hooks aligned with Python `call_extensions(extension_point, …)`.
    pub extensions: Arc<ExtensionRegistry>,
    pub cancels: Mutex<HashMap<String, CancellationToken>>,
    /// When set, the in-flight `terminal` tool for that conversation kills its subprocess (host-only; does not cancel the LLM turn).
    pub terminal_run_abort: Mutex<HashMap<ToolExecutionScope, Arc<AtomicBool>>>,
    /// 待审批的工具调用：会话作用域 → 工具调用 id → waiter。
    pub approvals: Mutex<ScopedWaiters<bool>>,
    /// 待回答的 `ask_user`：会话作用域 → 工具调用 id → waiter。
    pub ask_user_pending: Mutex<ScopedWaiters<crate::tools::ask_user::AskUserSubmission>>,
    /// IM Hermes-style `ask_user`: base conversation → pending registration.
    pub im_ask_user: Arc<crate::im_ask_user::ImAskUserRegistry>,
    /// Blocks `run_subagent` → computer until the UI confirms monitor selection.
    /// Keyed by [`wait_scope`], so cancel only touches its own conversation.
    pub monitor_picks: Mutex<HashMap<String, oneshot::Sender<Result<(), String>>>>,
    /// Pending terminal stdin submissions keyed by `request_id`.
    terminal_input_pending: Mutex<
        HashMap<
            TerminalPendingInputKey,
            std::sync::mpsc::Sender<crate::tools::terminal::TerminalInputResolution>,
        >,
    >,
    /// Long-lived user-owned PTY sessions shown by the workspace console.
    pub console_sessions: Arc<crate::console_session::ConsoleSessionManager>,
    /// Active main-agent task board key per conversation.
    pub active_main_task_boards: Mutex<HashMap<String, String>>,
    /// Main task board anchor bindings: conversation -> (store_key -> user_message_id).
    pub task_board_anchor_by_store_key: Mutex<HashMap<String, HashMap<String, String>>>,
    /// Last user/chat activity for curator idle detection.
    pub last_activity_at: Mutex<Instant>,
    /// Prevents overlapping curator LLM passes.
    pub curator_llm_running: AtomicBool,
    /// Reused by webhook/cron/IM on pointer-server (browser OAuth LLM credentials).
    automation_web_session: Arc<RwLock<Option<WebSessionAuth>>>,
    /// Server-global LLM credential snapshot; survives OAuth expiry and browser logout.
    automation_llm_creds: Arc<RwLock<Option<PlatformLoginCredentials>>>,
    /// Run observability span bus (non-blocking `try_send`); instrumentation points
    /// (run / tool / LLM / approval / retry) emit spans through this handle.
    pub trace_bus: Arc<crate::observability::TraceBus>,
    /// Shared lifecycle hook registry (built-in + host extra). Reused by the
    /// dispatcher so built-in hooks are registered exactly once.
    pub hooks: Arc<crate::dispatcher::HookRegistry>,
    /// Pointer 原生插件注册表（P1）：发现 / 授权 / 状态机；启用时由
    /// [`AppState::apply_plugins`] 装配能力到 tools/skills/agents/extensions。
    pub plugins: Arc<crate::plugins::registry::PluginRegistry>,
    /// 插件 MCP server 会话（P2）：启用时启动子进程并注册其工具；禁用/卸载时关闭。
    pub mcp_sessions: Arc<crate::plugins::mcp::McpSessionManager>,
    /// P2b 全局（非插件）MCP 配置（来自 pointer-server.toml；热重载由管理 API 驱动）。
    pub global_mcp: Arc<RwLock<GlobalMcpConfig>>,
    /// 连接器注册表（连接器包扫描结果；启用状态按用户落盘在 `connector-states.json`）。
    pub connectors: Arc<crate::connectors::registry::ConnectorRegistry>,
    /// 连接器 CLI 登录后台状态（连接器 id → 运行时状态；CLI 在用户会话环境内执行）。
    /// 已完成连接器会话装配的用户（进程内去重；重启后为空，首个入口补装）。
    connectors_synced_users: RwLock<HashSet<String>>,
    /// 串行化首次补装，避免并发首回合重复注销/重连 MCP。
    connectors_sync_gate: Mutex<()>,
    pub connector_cli_auth: ConnectorCliActionMap,
    /// 连接器 CLI 安装后台状态（连接器 id → 运行时状态）。
    pub connector_cli_install: ConnectorCliActionMap,
    /// Background `run_subagent` / (later) terminal jobs. Does not hold the session lane.
    pub jobs: super::job_supervisor::JobSupervisor,
    /// Parks token `finalize_run` until background jobs for that `run_id` finish.
    pub deferred_token_finalize: super::deferred_token_finalize::DeferredTokenFinalizeStore,
    /// 进程入口形态：桌面壳恒为本地管理员。入口在启动时声明一次，构造时捕获，
    /// 之后只读——判定不必每次再读进程级标记，测试也能按实例注入。
    pub entry: crate::process_entry::ProcessEntry,
}

impl AppState {
    /// 构造 AppState；会话库打不开就失败，启动阶段必须把原因报给调用方。
    pub fn try_new() -> anyhow::Result<Self> {
        crate::shell_env::bootstrap_process_path_from_login_shell();

        let platform_mgr = PlatformConfigManager::new();
        storage::ensure_legacy_settings_migrated();

        let platform_config = platform_mgr.shared();
        match storage::load_platform_model_catalog_cache_full() {
            Ok(data) if !data.providers.is_empty() => {
                let mut platform = platform_config.write();
                platform.model_catalog = data.catalog.clone();
                platform.tier_defaults = data.tier_defaults.clone();
                apply_login_platform_providers(&mut platform.providers, &data.providers);
                log::info!("platform_config: loaded cached platform model catalog");
            }
            Ok(_) => {}
            Err(err) => log::warn!("platform_config: failed to load cached model catalog: {err:#}"),
        }

        let tools = Arc::new(ToolRegistry::new());
        {
            // 会话被删除时清理该会话的 deferred 已加载集合（store 层拿不到 AppState）。
            let weak = Arc::downgrade(&tools);
            crate::tools::register_conversation_cleanup_hook(Arc::new(move |cid| {
                if let Some(reg) = weak.upgrade() {
                    reg.clear_loaded_for_conversation(cid);
                }
            }));
        }
        let task_board_store = match crate::task_board::open_default_persistence() {
            Some(db) => {
                std::sync::Arc::new(crate::task_board::TaskBoardStore::with_persistence(db))
            }
            None => {
                log::warn!("task_board: sqlite persistence unavailable; in-memory only");
                std::sync::Arc::new(crate::task_board::TaskBoardStore::new())
            }
        };
        let memory_store = match crate::memory::MemoryStore::open_default() {
            Ok(store) => Arc::new(store),
            Err(e) => {
                log::warn!("memory: open failed ({e:#}); using empty in-memory store");
                Arc::new(crate::memory::MemoryStore::open_in_dir(
                    crate::storage::app_data_dir()
                        .unwrap_or_else(|_| std::env::temp_dir())
                        .join("memories"),
                ))
            }
        };
        crate::tools::builtin::register_all(&tools, task_board_store.clone());
        crate::memory::register_memory_tool(&tools, memory_store.clone());
        // 会话库打不开就让构造失败：不降级临时库，也不退内存库。
        let session_index = crate::conversation_store::global_store()
            .map_err(|err| err.context("会话库打不开"))?;
        crate::session_search::register_session_search_tool(&tools, session_index.clone());
        crate::tools::cron_job::register(&tools, session_index.clone());
        let skill_store = Arc::new(crate::skills::SkillRegistryStore::new());
        crate::tools::builtin::register_skill_tools(&tools, skill_store.clone());
        // Boot has no bound user env — do not populate a global catalog.
        let user_settings = storage::load_user_settings().unwrap_or_default();
        crate::tools::parallel::ParallelLimits::from_settings(
            &platform_mgr.effective_model_settings(&user_settings),
        )
        .log_startup(&platform_mgr.effective_model_settings(&user_settings));
        let agent_store = Arc::new(crate::agents::AgentRegistryStore::new());
        // Seed computer pipeline config from builtins in the anon bucket.
        let boot_agents = agent_store.for_user("");
        let platform_auth = Arc::new(crate::platform_auth::PlatformAuthManager::new());
        let computer_state = Arc::new(crate::agents::computer::ComputerState::new(
            &boot_agents,
            platform_auth.clone(),
            platform_config.clone(),
        ));
        crate::tools::builtin::register_computer_tools(&tools, computer_state.clone());
        let mut extension_registry = ExtensionRegistry::new();
        crate::extensions::register_builtin_extensions(&mut extension_registry);
        crate::platform_config::register_global_platform_config(platform_config.clone());
        // Observability pipeline: `start_default()` works both inside a Tokio
        // runtime (consumer spawned on it) and outside one (dedicated thread),
        // so the desktop host (Tauri sync setup closure) also exports traces.
        let trace_bus = Arc::new(crate::observability::start_default());
        let hooks = crate::dispatcher::HookRegistry::new();
        crate::dispatcher::hooks::register_builtin_hooks(&hooks);
        let hooks = Arc::new(hooks);

        // Pointer 原生插件（P1）：扫描 + 装配已启用插件到 tools/skills/agents/extensions。
        let plugins = Arc::new(crate::plugins::registry::PluginRegistry::new());
        if let Err(err) = plugins.scan_bound() {
            log::warn!("plugin scan failed: {err:#}");
        }
        let boot_skills = skill_store.for_user("");
        // 构造期没有用户身份：装配留给 `init_launch` / 设置页入口（它们有绑定的环境）。
        let boot_scope = bound_plugin_scope();
        apply_plugins(
            &tools,
            &boot_skills,
            &boot_agents,
            &extension_registry,
            &hooks,
            &plugins,
            &boot_scope,
            None,
        );
        let mcp_sessions = Arc::new(crate::plugins::mcp::McpSessionManager::new());
        sync_mcp_sessions(&tools, &plugins, &mcp_sessions, &boot_scope, &HashSet::new());
        // P2b：全局（非插件）MCP——pointer-server.toml 装配；不绑定插件状态。
        let global_mcp = Arc::new(RwLock::new(GlobalMcpConfig::from_server_config()));
        sync_global_mcp_sessions(&tools, &global_mcp, &mcp_sessions);
        // 连接器注册表：扫描 `{app_data}/connectors-marketplace/connectors`；
        // 构造期没有用户身份，启用状态的装配留给 `sync_connector_sessions`。
        let connectors = Arc::new(crate::connectors::registry::ConnectorRegistry::new());
        if let Err(err) = connectors.scan() {
            log::warn!("connector scan failed: {err:#}");
        }
        // 注意：启动时的插件技能兜底（reconcile）由 server/Tauri 启动流程调用
        // `init_launch` 完成，避免 AppState::try_new 写入
        // user_settings（保持构造无副作用，测试隔离契约）。

        // AGENTS.md: `~/.pointer/AGENTS.md` then git-root → workspace (system cacheable).
        crate::plugins::agents_md::log_agents_md_startup();

        let state = Self {
            tools,
            skill_store,
            agent_store,
            session_summons: Mutex::new(HashMap::new()),
            turn_summons_overrides: Mutex::new(HashMap::new()),
            computer_state,
            platform_auth,
            platform_config,
            task_board_store,
            file_write_locks: Arc::new(FileWriteLockManager::default()),
            memory_store,
            session_index,
            extensions: Arc::new(extension_registry),
            cancels: Mutex::new(HashMap::new()),
            terminal_run_abort: Mutex::new(HashMap::new()),
            approvals: Mutex::new(HashMap::new()),
            ask_user_pending: Mutex::new(HashMap::new()),
            im_ask_user: Arc::new(crate::im_ask_user::ImAskUserRegistry::new()),
            monitor_picks: Mutex::new(HashMap::new()),
            terminal_input_pending: Mutex::new(HashMap::new()),
            console_sessions: Arc::new(crate::console_session::ConsoleSessionManager::default()),
            active_main_task_boards: Mutex::new(HashMap::new()),
            task_board_anchor_by_store_key: Mutex::new(HashMap::new()),
            last_activity_at: Mutex::new(Instant::now()),
            curator_llm_running: AtomicBool::new(false),
            automation_web_session: Arc::new(RwLock::new(None)),
            automation_llm_creds: Arc::new(RwLock::new(None)),
            trace_bus,
            hooks,
            plugins,
            mcp_sessions,
            global_mcp,
            connectors,
            connectors_synced_users: RwLock::new(HashSet::new()),
            connectors_sync_gate: Mutex::new(()),
            connector_cli_auth: Mutex::new(HashMap::new()),
            connector_cli_install: Mutex::new(HashMap::new()),
            jobs: super::job_supervisor::JobSupervisor::new(),
            deferred_token_finalize:
                super::deferred_token_finalize::DeferredTokenFinalizeStore::new(),
            entry: crate::process_entry::current(),
        };
        state.spawn_mcp_watchdog();
        let consoles = state.console_sessions.clone();
        crate::conversation_execution::set_console_closer(move |cid| {
            let closed = consoles.close_for_conversation(cid);
            if closed > 0 {
                log::info!(
                    "app_state: conversation cleanup closed {closed} console tab(s) conversation={cid}"
                );
            }
        });
        Ok(state)
    }

    /// 构造 AppState；失败即 panic，给测试与不需要向上传播的调用点用。
    pub fn new() -> Self {
        Self::try_new().expect("AppState 初始化失败")
    }

    /// Skill catalog for an explicit session user id.
    pub fn skills_for(&self, session_user_id: &str) -> Arc<SkillRegistry> {
        self.skill_store.for_user(session_user_id)
    }

    /// Skill catalog for the runtime settings user.
    ///
    /// 拿不到身份时用 **anon 桶**：那是「匿名会话」这个真实存在的作用域
    /// （启动期装配、匿名会话回合），不是把身份猜成某个用户。入口层若已知
    /// 操作者，请直接用 [`Self::skills_for`] 显式传 uid。
    pub fn skills(&self) -> Arc<SkillRegistry> {
        match self.runtime_settings_user_id() {
            Some(uid) => self.skills_for(&uid),
            None => self.skills_for(""),
        }
    }

    /// Agent catalog for an explicit session user id.
    pub fn agents_for(&self, session_user_id: &str) -> Arc<crate::agents::AgentRegistry> {
        self.agent_store.for_user(session_user_id)
    }

    /// Agent catalog for the runtime settings user.
    ///
    /// 无身份时同 [`Self::skills`]，用 anon 桶。
    pub fn agents(&self) -> Arc<crate::agents::AgentRegistry> {
        match self.runtime_settings_user_id() {
            Some(uid) => self.agents_for(&uid),
            None => self.agents_for(""),
        }
    }

    /// 读一个会话的召唤状态（没有记录 → 空）。
    ///
    /// 内存未命中时从会话库懒加载**专家选择**（重启后恢复）；技能引用不落库，
    /// 始终是当前回合的一次性输入。
    pub fn session_summons(&self, conversation_id: &str) -> SessionSummons {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return SessionSummons::default();
        }
        if let Some(existing) = self.session_summons.lock().get(cid).cloned() {
            return existing;
        }
        let Some(expert_id) = self.load_persisted_summon_expert_id(cid) else {
            return SessionSummons::default();
        };
        let loaded = SessionSummons {
            expert_id: Some(expert_id),
            skill_ids: Vec::new(),
        }
        .normalized();
        let mut g = self.session_summons.lock();
        g.entry(cid.to_string())
            .or_insert_with(|| loaded.clone())
            .clone()
    }

    /// 从会话库读持久化的召唤专家 id；库不可用 / 读失败时降级为 `None`（不 panic）。
    fn load_persisted_summon_expert_id(&self, conversation_id: &str) -> Option<String> {
        match crate::conversation_store::global_store() {
            Ok(store) => match store.session_summons_expert_id(conversation_id) {
                Ok(id) => id,
                Err(err) => {
                    log::warn!(
                        "session summons: load expert id failed conversation_id={conversation_id}: {err:#}"
                    );
                    None
                }
            },
            Err(err) => {
                log::debug!(
                    "session summons: conversation store unavailable, skip lazy load conversation_id={conversation_id}: {err:#}"
                );
                None
            }
        }
    }

    /// 把召唤专家 id 落库；库不可用 / 写失败只告警，不影响内存态。
    fn persist_summon_expert_id(&self, conversation_id: &str, expert_id: Option<&str>) {
        match crate::conversation_store::global_store() {
            Ok(store) => {
                if let Err(err) = store.patch_session_summons_expert_id(conversation_id, expert_id) {
                    log::warn!(
                        "session summons: persist expert id failed conversation_id={conversation_id}: {err:#}"
                    );
                }
            }
            Err(err) => {
                log::debug!(
                    "session summons: conversation store unavailable, skip persist conversation_id={conversation_id}: {err:#}"
                );
            }
        }
    }

    /// 写一个会话的召唤状态；规范化后为空等价清除。返回落库后的值。
    ///
    /// 专家选择会写进会话库（重启后仍能恢复），技能引用只在内存。
    /// 专家发生变化时释放旧专家的运行时（工具 / MCP 会话）如果已无人使用。
    pub fn set_session_summons(
        &self,
        conversation_id: &str,
        summons: SessionSummons,
    ) -> SessionSummons {
        let cid = conversation_id.trim();
        let normalized = summons.normalized();
        if cid.is_empty() {
            return normalized;
        }
        let previous_expert = {
            let mut g = self.session_summons.lock();
            let previous = g.get(cid).and_then(|entry| entry.expert_id.clone());
            if normalized.is_empty() {
                g.remove(cid);
            } else {
                g.insert(cid.to_string(), normalized.clone());
            }
            previous
        };
        self.persist_summon_expert_id(cid, normalized.expert_id.as_deref());
        if let Some(old_expert) = previous_expert {
            if normalized.expert_id.as_deref() != Some(old_expert.as_str()) {
                self.release_summon_plugin_runtime_if_unused(&old_expert);
            }
        }
        normalized
    }

    /// 清除一个会话的召唤状态（内存 + 会话库 + skill/agent overlay + 释放运行时）。
    pub fn clear_session_summons(&self, conversation_id: &str) {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return;
        }
        let removed = self.session_summons.lock().remove(cid);
        self.persist_summon_expert_id(cid, None);
        self.skill_store.clear_conversation_overlay(cid);
        self.agent_store.clear_conversation_overlay(cid);
        if let Some(expert_id) = removed.and_then(|entry| entry.expert_id) {
            self.release_summon_plugin_runtime_if_unused(&expert_id);
        }
    }

    /// 取出并清空会话里选中的技能引用（一次性消费，下一轮不再携带）。
    /// 专家选择仍保留为会话级状态。
    fn take_session_skill_ids(&self, conversation_id: &str) -> Vec<String> {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return Vec::new();
        }
        let mut g = self.session_summons.lock();
        let Some(entry) = g.get_mut(cid) else {
            return Vec::new();
        };
        let skill_ids = std::mem::take(&mut entry.skill_ids);
        if entry.expert_id.is_none() && entry.skill_ids.is_empty() {
            g.remove(cid);
        }
        skill_ids
    }

    /// 按会话召唤构造**本回合专用**的 skills / agents 注册表。
    ///
    /// - 没有召唤专家 → 原样返回基表，并清掉该会话的 skill / agent overlay；
    /// - 命中专家插件 → fork 基表后只加载该插件的 skills / agents（不改全局注册表、
    ///   不改插件启用状态），并把该快照登记为会话 overlay 供 `skill_read` / 子代理读取。
    /// - lead = 专家继承的 base agent id（`general` / `coder` / `computer`；该 id 下是
    ///   「base + 专家层」合成的 lead 视图）；base 不可用时回退为专家自己的 lead id。
    /// - `expert_id` / `expert_name` 记录被召唤的专家（插件 id / 展示名），未召唤为 `None`。
    /// - 召唤时确保该插件的 sidecar / MCP 工具已注册可用（即使插件未全局启用）。
    /// - 注入技能 = 插件技能 + 本回合引用的 `skill_ids`（取出即清，下一轮恢复默认）。
    ///
    /// `override_summons`：回合级召唤 override（cron 任务配置等）。`Some` 时它是
    /// 本回合召唤的唯一事实源 —— 不读 / 不消费 / 不写会话的 `session_summons`；
    /// 进入前快照该会话原 overlay（写入 `TurnSummons::override_snapshot`，由
    /// [`TurnSummonsOverrideGuard`] 在回合结束时还原），并把 override 专家临时
    /// 登记进 `turn_summons_overrides` 以保持插件运行时。空 override 等价
    /// 「本回合不召唤专家」，走 fallback（清 overlay），但不会碰会话 summons。
    pub fn apply_session_summons(
        &self,
        conversation_id: &str,
        session_user_id: &str,
        base_skills: Arc<SkillRegistry>,
        base_agents: Arc<crate::agents::AgentRegistry>,
        env: &Arc<dyn crate::env::Environment>,
        override_summons: Option<&SessionSummons>,
    ) -> TurnSummons {
        let (summons, turn_skill_ids, override_snapshot) = match override_summons {
            Some(ov) => {
                let normalized = ov.clone().normalized();
                let snapshot = self.begin_turn_summons_override(conversation_id, &normalized);
                let explicit = normalized.skill_ids.clone();
                (normalized, explicit, Some(snapshot))
            }
            None => (
                self.session_summons(conversation_id),
                self.take_session_skill_ids(conversation_id),
                None,
            ),
        };
        let Some(expert_id) = summons.expert_id.clone() else {
            self.clear_summons_overlays(conversation_id);
            return TurnSummons {
                skills: base_skills,
                agents: base_agents,
                lead_agent_id: None,
                expert_id: None,
                expert_name: None,
                skill_ids: Vec::new(),
                explicit_skill_ids: turn_skill_ids,
                override_snapshot,
            };
        };
        let scope = self.plugin_scope();
        let Some(record) = self.plugins.get(&scope, &expert_id) else {
            log::warn!(
                "session summons: expert plugin {expert_id} not found conversation_id={conversation_id} scope={scope}"
            );
            self.clear_summons_overlays(conversation_id);
            return TurnSummons {
                skills: base_skills,
                agents: base_agents,
                lead_agent_id: None,
                expert_id: None,
                expert_name: None,
                skill_ids: Vec::new(),
                explicit_skill_ids: turn_skill_ids,
                override_snapshot,
            };
        };
        let skills = Arc::new(base_skills.fork());
        let agents = Arc::new(base_agents.fork());
        let lead_agent_id =
            match crate::plugins::activation::activate_plugin_catalog(
                &skills, &agents, &record, env,
            ) {
                Ok(lead) => lead,
                Err(err) => {
                    log::warn!("session summons: load expert plugin {expert_id} failed: {err:#}");
                    None
                }
            };
        let mut skill_ids: Vec<String> = skills
            .list()
            .into_iter()
            .filter(|skill| skill.plugin_id.as_deref() == Some(expert_id.as_str()))
            .map(|skill| skill.id)
            .collect();
        // 用户显式引用的技能不进 `skill_ids`（不写 lead 的 On 开关、不进技能索引），
        // 由本回合的 `<skill>` 正文注入 + 工具启用路径处理。
        skill_ids.retain(|id| !turn_skill_ids.iter().any(|explicit| explicit == id));
        self.skill_store
            .set_conversation_overlay(conversation_id, skills.clone());
        self.agent_store
            .set_conversation_overlay(conversation_id, agents.clone());
        // 召唤即加载该插件的 sidecar / MCP 工具（插件未全局启用时也可用）。
        self.ensure_summon_plugin_runtime(&record, env, session_user_id);
        let expert_name = lead_agent_id
            .as_deref()
            .and_then(|lead_id| agents.get(lead_id))
            .map(|lead| lead.def().name)
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                let name = record.manifest.plugin.name.trim();
                (!name.is_empty()).then(|| name.to_string())
            });
        TurnSummons {
            skills,
            agents,
            lead_agent_id,
            expert_id: Some(expert_id),
            expert_name,
            skill_ids,
            explicit_skill_ids: turn_skill_ids,
            override_snapshot,
        }
    }

    /// 清掉该会话的 skill / agent overlay（无专家召唤时回落用户基表）。
    fn clear_summons_overlays(&self, conversation_id: &str) {
        self.skill_store.clear_conversation_overlay(conversation_id);
        self.agent_store.clear_conversation_overlay(conversation_id);
    }

    /// 进入回合级 summons override：快照该会话原 overlay，登记临时召唤。
    fn begin_turn_summons_override(
        &self,
        conversation_id: &str,
        summons: &SessionSummons,
    ) -> TurnSummonsOverrideSnapshot {
        let cid = conversation_id.trim();
        let skill_overlay = self.skill_store.conversation_overlay(cid);
        let agent_overlay = self.agent_store.conversation_overlay(cid);
        let registered_override = !cid.is_empty() && !summons.is_empty();
        let previous_override = if registered_override {
            self.turn_summons_overrides
                .lock()
                .insert(cid.to_string(), summons.clone())
        } else {
            None
        };
        TurnSummonsOverrideSnapshot {
            conversation_id: cid.to_string(),
            skill_overlay,
            agent_overlay,
            previous_override,
            registered_override,
            expert_id: summons.expert_id.clone(),
        }
    }

    /// 还原回合级 summons override：恢复进入前的 skill / agent overlay，移除临时
    /// 召唤登记，并按「无会话召唤且未全局启用」释放专家插件运行时。
    pub fn restore_turn_summons_override(&self, snapshot: TurnSummonsOverrideSnapshot) {
        let cid = snapshot.conversation_id.as_str();
        if !cid.is_empty() {
            self.skill_store
                .restore_conversation_overlay(cid, snapshot.skill_overlay);
            self.agent_store
                .restore_conversation_overlay(cid, snapshot.agent_overlay);
            if snapshot.registered_override {
                let mut g = self.turn_summons_overrides.lock();
                match snapshot.previous_override {
                    Some(prev) => {
                        g.insert(cid.to_string(), prev);
                    }
                    None => {
                        g.remove(cid);
                    }
                }
            }
        }
        if let Some(expert_id) = snapshot.expert_id.as_deref() {
            self.release_summon_plugin_runtime_if_unused(expert_id);
        }
    }

    /// 一个会话的 agent 注册表：会话 overlay 优先，否则回落用户基表。
    pub fn agents_for_conversation(&self, conversation_id: &str) -> Arc<crate::agents::AgentRegistry> {
        match self.runtime_settings_user_id() {
            Some(uid) => self.agent_store.for_conversation(&uid, conversation_id),
            None => self.agent_store.for_conversation("", conversation_id),
        }
    }

    /// 一个会话的 skill 注册表：会话 overlay 优先，否则回落用户基表。
    pub fn skills_for_conversation(&self, conversation_id: &str) -> Arc<SkillRegistry> {
        match self.runtime_settings_user_id() {
            Some(uid) => self.skill_store.for_conversation(&uid, conversation_id),
            None => self.skill_store.for_conversation("", conversation_id),
        }
    }

    /// 内存中当前被召唤的专家插件 id 集合（多个会话可能召唤同一插件）。
    ///
    /// 含会话级召唤（`session_summons`）与回合级 override 的临时登记
    /// （`turn_summons_overrides`），后者只在 override 回合内存在。
    pub fn summoned_expert_ids(&self) -> HashSet<String> {
        let mut ids: HashSet<String> = self
            .session_summons
            .lock()
            .values()
            .filter_map(|entry| entry.expert_id.clone())
            .collect();
        for entry in self.turn_summons_overrides.lock().values() {
            if let Some(id) = entry
                .expert_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                ids.insert(id.to_string());
            }
        }
        ids
    }

    /// 会话召唤专家时，确保该插件的 sidecar / MCP 工具运行时可用。
    ///
    /// 插件未全局启用时全局装配不会注册它的工具；召唤的会话里必须能用自带能力：
    /// - sidecar `[[tools.tool]]`：直接注册（幂等覆盖）；
    /// - `[[mcp_servers.server]]`：已有存活会话且工具齐全则跳过，否则重建。
    ///
    /// 失败只告警，不 panic、不影响本回合其它能力。
    fn ensure_summon_plugin_runtime(
        &self,
        record: &crate::plugins::registry::PluginRecord,
        env: &Arc<dyn crate::env::Environment>,
        session_user_id: &str,
    ) {
        let plugin_id = record.id.as_str();
        if !record.manifest.tools.tool.is_empty() {
            if let Err(err) =
                crate::plugins::activation::activate_plugin_tools(&self.tools, record, env)
            {
                log::warn!(
                    "session summons: register sidecar tools for {plugin_id} failed: {err:#}"
                );
            }
        }
        if record.manifest.mcp_servers.server.is_empty() {
            return;
        }
        let ready = self.mcp_sessions.has_session(plugin_id)
            && self.mcp_sessions.any_alive(plugin_id)
            && !self.tools.plugin_mcp_tool_names(plugin_id).is_empty();
        if ready {
            return;
        }
        self.mcp_sessions.shutdown_plugin(plugin_id);
        self.tools.unregister_mcp_by_plugin(plugin_id);
        match crate::plugins::mcp::activate_mcp_servers_in(&self.tools, record, env, session_user_id)
        {
            Ok(clients) => self.mcp_sessions.register(plugin_id, clients),
            Err(err) => log::warn!(
                "session summons: start MCP servers for {plugin_id} failed: {err:#}"
            ),
        }
    }

    /// 释放专家插件的召唤运行时（工具 / MCP 会话）。
    ///
    /// 仍被其它会话召唤、或插件处于全局启用状态（全局拥有运行时）时保留。
    fn release_summon_plugin_runtime_if_unused(&self, plugin_id: &str) {
        let pid = plugin_id.trim();
        if pid.is_empty() {
            return;
        }
        if self.summoned_expert_ids().contains(pid) {
            return;
        }
        // 不能按当前线程 scope 判断：server 请求线程可能没有绑定 scope，`get` 返回
        // `None` 会把全局启用插件的工具误注销。查所有 scope（含 server 表）。
        if self.plugins.is_enabled_any_scope(pid) {
            return;
        }
        let tools = self.tools.unregister_by_plugin(pid);
        let sessions = self.mcp_sessions.shutdown_plugin(pid);
        if tools == 0 && sessions == 0 {
            log::debug!(
                "session summons: released expert runtime {pid} (tools={tools} mcp_sessions={sessions})"
            );
        } else {
            log::info!(
                "session summons: released expert runtime {pid} (tools={tools} mcp_sessions={sessions})"
            );
        }
    }

    /// 设置页 / UI 需要的「这个 agent 最终会用哪些技能」。
    ///
    /// 与 [`crate::agents::AgentOrchestrator::build_plan`] 共用
    /// [`crate::agents::resolve_skill_ids`]：同一份 `agentSkillState` +
    /// `defaultSkillIds` + 企业 `default_on`，不允许 UI 与运行时各算一套。
    pub fn effective_skill_ids_for(
        &self,
        session_user_id: &str,
        agent_id: &str,
    ) -> anyhow::Result<EffectiveSkillIds> {
        let settings = self.load_user_settings_for(Some(session_user_id));
        let agents = self.agents_for(session_user_id);
        let agent = agents
            .get(agent_id)
            .or_else(|| agents.get(crate::agents::DEFAULT_AGENT_ID))
            .ok_or_else(|| anyhow::anyhow!("未找到 Agent: {agent_id}"))?;
        let skills = self.skills_for(session_user_id);
        let default_enabled = skills.default_enabled_ids();
        let ids = crate::agents::resolve_skill_ids(
            &agent.def(),
            &[],
            &settings.agent_skill_state,
            &default_enabled,
        );
        let ids = skills.canonicalize_ids(ids);
        let missing = ids
            .iter()
            .filter(|id| skills.get(id).is_none())
            .cloned()
            .collect();
        Ok(EffectiveSkillIds {
            agent_id: agent.def().id.clone(),
            ids,
            missing,
            default_enabled,
        })
    }

    /// 设置页入口：按当前绑定用户重扫注册表后解析，保证与列表同源。
    pub fn effective_skill_ids_for_ui(&self, agent_id: &str) -> anyhow::Result<EffectiveSkillIds> {
        let (env, _user_env) = self.settings_user_env()?;
        // 扫注册表与读设置必须和绑环境用**同一个** uid。这里不能再问线程身份：
        // 桌面 IPC 线程没有身份，`runtime_settings_user_id()` 是 None，
        // `unwrap_or_default()` 会把设置读成默认值（点启用永远不生效）。
        let uid = self.settings_scope_uid()?;
        self.scan_skills_for_ui(env.as_ref(), &uid, true)?;
        self.effective_skill_ids_for(&uid, agent_id)
    }

    /// 按 PluginRegistry 当前状态装配已启用插件（幂等）：对每个 `Enabled` 插件
    /// 注册能力到 tools/skills/agents/extensions；其余状态先按 plugin_id 注销。
    /// enable/disable/uninstall 后调用（由 server/Tauri 命令层驱动）。
    ///
    /// `env` 由调用方显式给出（入口刚绑定的那份）：这里不再查线程绑定，
    /// 也不按部署档位兜底。
    pub fn apply_plugins(&self, env: Option<&Arc<dyn crate::env::Environment>>) {
        let skills = self.skills();
        let agents = self.agents();
        let scope = bound_plugin_scope();
        apply_plugins(
            &self.tools,
            &skills,
            &agents,
            &self.extensions,
            &self.hooks,
            &self.plugins,
            &scope,
            env,
        );
    }

    /// 登录 / 会话环境绑定后装配已启用插件（tools / skills / agents / hooks）。
    ///
    /// 与回合内的分工：回合里只 `scan_bound`，装配只在这个「用户环境刚拿到、还没进
    /// 回合」的点做一次。[`crate::plugins::activation::activate_plugin`] 会先按
    /// plugin id 注销再注册，多回合并发时在回合内重装配会短暂摘掉别的回合正在用的
    /// 工具。
    ///
    /// 失败语义（不静默跳过）：
    /// - 拿不到用户身份 / 用户执行环境 → 返回 `Err`，由调用方记 warn 并说明原因；
    /// - 扫描失败 → 同样返回 `Err` 且**不装配**：注册表没扫出来就装配，等于把已启用
    ///   插件的能力全部注销。
    pub fn apply_plugins_for_user(&self, user_id: &str) -> anyhow::Result<usize> {
        let uid = user_id.trim();
        if uid.is_empty() {
            anyhow::bail!("插件装配需要用户身份：当前没有登录用户");
        }
        // 同一用户已经绑定就沿用它（登录预热 / 设置页刚绑过），否则按用户树建一份。
        let (env, _user_env) = match crate::env::current_session()
            .filter(|session| crate::env::session_env::session_env_matches_user(session, uid))
        {
            Some(session) => (session.environment(), None),
            None => {
                let (env, guard) = self.bind_user_env_for(uid)?;
                (env, Some(guard))
            }
        };
        // 技能 / 子代理目录按**这个用户**取：登录出口没有会话身份，走 `skills()`
        // 会落进匿名桶，装配出来的能力谁都看不见。
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let skills = self.skills_for(uid);
        let agents = self.agents_for(uid);
        let scanned = self.plugins.scan_bound()?;
        let scope = bound_plugin_scope();
        apply_plugins(
            &self.tools,
            &skills,
            &agents,
            &self.extensions,
            &self.hooks,
            &self.plugins,
            &scope,
            Some(&env),
        );
        if let Err(err) = self.cleanup_expert_skill_overrides(&scope, env.as_ref()) {
            log::warn!("plugins: cleanup stale expert skill overrides failed: {err:#}");
        }
        // 服务重启后连接器不会随进程恢复：登录出口按用户补装已启用连接器的 MCP / 技能。
        if let Err(err) = self.ensure_connector_sessions_synced(uid) {
            log::warn!("connectors: assemble after login failed user={uid}: {err:#}");
        }
        Ok(scanned)
    }

    /// 入口用：当前线程绑定的插件作用域 id，绑定后读一次再显式下传给注册表。
    ///
    /// 没有绑定返回空串——与注册表旧实现「没有作用域 → 找不到记录」等价，
    /// 调用方（命令层 / HTTP 层）不需要自己认识 `current_session`。
    pub fn plugin_scope(&self) -> String {
        bound_plugin_scope()
    }

    /// 回合外插件入口（enable / disable / uninstall / 探测 / 外部导入）绑定用户执行环境。
    ///
    /// 这些入口没有会话上下文，而注册表的作用域（入口读一次 `current_session().scope().id`
    /// 再显式下传）、插件目录发现、授权文件位置都取自当前环境：没有绑定就一律返回空，表现为
    /// 「插件 {id} 不存在」。已经有绑定（设置页刚绑过 / 回合内）就沿用它，否则按
    /// [`crate::user_ctx::get_or_create`] 取该用户的环境——容器档位是容器，local 档位
    /// 是用户树。**拿不到就报错，不回落宿主。**
    ///
    /// 返回的 guard 必须覆盖整个操作：注册表 / 装配 / sidecar 都读线程绑定。
    pub(crate) fn bind_plugin_user_env(
        &self,
    ) -> anyhow::Result<(
        Arc<dyn crate::env::Environment>,
        Option<crate::env::EnvironmentGuard>,
    )> {
        let uid = crate::platform_auth::owner_user_id(&self.active_platform_auth());
        // 已绑定的环境：同一用户就直接用（设置页 / 回合内都走这条），换人则重新绑定。
        if let Some(session) = crate::env::current_session() {
            let belongs = match uid.as_deref() {
                Some(uid) => crate::env::session_env::session_env_matches_user(&session, uid),
                // 解析不出身份时，绑定本身就是唯一来源（设置页入口已经核过归属）。
                None => true,
            };
            if belongs {
                return Ok((session.environment(), None));
            }
            log::info!(
                "plugins: bound scope={} 不属于当前用户，按用户环境重新绑定",
                session.scope().id
            );
        }
        let uid = uid.ok_or_else(|| anyhow::anyhow!("无法确定当前用户的执行环境：请先登录"))?;
        let (env, guard) = self.bind_user_env_for(&uid)?;
        Ok((env, Some(guard)))
    }

    /// 按显式用户 id 建 / 绑执行环境（`user_ctx` 缓存优先；拿不到就报错、不回落宿主）。
    ///
    /// 返回的 guard 已进入线程绑定，调用方必须持有到操作结束：注册表 / 装配 /
    /// sidecar 都读线程绑定。
    fn bind_user_env_for(
        &self,
        uid: &str,
    ) -> anyhow::Result<(Arc<dyn crate::env::Environment>, crate::env::EnvironmentGuard)> {
        let user = crate::user_ctx::get_or_create(uid)?;
        let env = user.io_arc();
        let session = crate::env::SessionEnv::wrap(uid, "", env.clone())?;
        log::info!(
            "plugins: bind user env user={uid} scope={} kind={:?}",
            session.scope().id,
            env.kind()
        );
        Ok((env, crate::env::EnvironmentGuard::enter(session)))
    }

    /// 平台多用户 Web 部署里，local 档位多个账号会共用宿主 `~/.pointer`；
    /// 首个访问连接器的账号占用目录，后续不同账号直接拒绝，避免状态 / 凭据串写。
    /// 桌面单用户与容器档位（每用户独立 home）不走这个守卫。
    fn ensure_connector_owner(
        env: &dyn crate::env::Environment,
        uid: &str,
    ) -> anyhow::Result<()> {
        let guard_shared_local = crate::process_entry::current()
            == crate::process_entry::ProcessEntry::Server
            && crate::deployment_mode::try_deployment_mode()
                == Some(crate::deployment_mode::DeploymentMode::Platform)
            && crate::env::user_tier_is_local(uid);
        crate::connectors::registry::ensure_local_connector_owner(env, uid, guard_shared_local)
    }

    /// 连接器元数据 / 状态 / 凭据使用的宿主侧用户环境（与设置页同一布局）。
    ///
    /// 连接器包、状态、凭据都在 `{home}/.pointer/connectors`，宿主用户树与沙箱挂载的是
    /// 同一份卷；列表 / 重扫 / 市场 / 状态读写走宿主侧，不绕 envd。需要进沙箱执行的
    /// CLI / MCP 操作继续用 [`Self::connector_user_env`]。
    fn connector_host_env(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<Arc<dyn crate::env::Environment>> {
        let uid = session_user_id.trim();
        if uid.is_empty() {
            anyhow::bail!("连接器操作需要用户身份：当前没有登录用户");
        }
        let buckets = crate::env::skill_bucket_mode_for_user(uid);
        let layout = crate::user_data_paths::ensure_user_layout(uid, "settings", buckets)?;
        let workspace = layout.data.join("workspaces");
        let session = crate::env::SessionEnv::open_local_layout(
            uid,
            "settings",
            &layout,
            &workspace,
            buckets,
        )?;
        let env = session.environment();
        Self::ensure_connector_owner(env.as_ref(), uid)?;
        Ok(env)
    }

    /// 连接器 CLI / MCP 执行用的用户环境（`user_ctx` 缓存优先；拿不到就报错、不回落宿主）。
    ///
    /// 连接器用户目录是 `env.home_root()/.pointer/connectors`，与 skill / plugin 一致；
    /// 不额外按 `user_key` 分桶（隔离由环境本身保证）。
    fn connector_user_env(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<Arc<dyn crate::env::Environment>> {
        let uid = session_user_id.trim();
        if uid.is_empty() {
            anyhow::bail!("连接器操作需要用户身份：当前没有登录用户");
        }
        let env = crate::user_ctx::get_or_create(uid)?.io_arc();
        Self::ensure_connector_owner(env.as_ref(), uid)?;
        Ok(env)
    }

    /// 连接器状态存储（走宿主侧用户环境）。
    fn connector_state_store(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<crate::connectors::registry::ConnectorStateStore> {
        Ok(crate::connectors::registry::ConnectorStateStore::for_env(
            self.connector_host_env(session_user_id)?,
        ))
    }

    /// 连接器凭据存储（走宿主侧用户环境；salt 沿用历史口径以兼容已有密文）。
    fn connector_creds_store(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<crate::connectors::credentials::ConnectorCredentialsStore> {
        let uid = session_user_id.trim();
        let env = self.connector_host_env(uid)?;
        let salt = if crate::env::user_tier_is_local(uid) {
            env.home_root().to_string_lossy().to_string()
        } else {
            crate::env::mounts::GUEST_HOME.to_string()
        };
        Ok(
            crate::connectors::credentials::ConnectorCredentialsStore::for_env_with_salt(
                env, salt,
            ),
        )
    }

    /// P2③：MCP 健康检查 watchdog。周期探测已启用插件的 MCP 会话：崩溃 /
    /// 启动失败按指数退避重启（见 [`mcp_watchdog_cycle`]），达上限标记
    /// `degraded`（UI 插件状态显示）。仅在 tokio 运行时内启动（server / Tauri
    /// 默认满足；`AppState::new` 的同步构造测试不启动）。
    pub fn spawn_mcp_watchdog(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let tools = self.tools.clone();
        let plugins = self.plugins.clone();
        let sessions = self.mcp_sessions.clone();
        let global_mcp = self.global_mcp.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(MCP_WATCHDOG_INTERVAL_MS))
                    .await;
                mcp_watchdog_cycle(&tools, &plugins, &sessions, &global_mcp);
            }
        });
        // 启动证据：没有这行日志就无法区分「循环已起」与「上面提前 return」。
        log::info!(
            "app_state: mcp watchdog started interval_ms={}",
            MCP_WATCHDOG_INTERVAL_MS
        );
    }

    /// P2b：热重载全局 MCP 配置（管理 API / 测试用）：全量关闭旧会话 → 注销
    /// 全局 MCP 工具 → 更新配置 → 重新装配。不重启进程。
    pub fn reload_global_mcp(
        &self,
        decls: Vec<crate::plugins::manifest::McpServerDecl>,
        base_dir: PathBuf,
    ) -> anyhow::Result<()> {
        use crate::plugins::mcp::GLOBAL_MCP_KEY;
        // 写锁贯穿 关闭→注销→换配置→重新装配 全程，与 watchdog 互斥，
        // 避免装配窗口内被 watchdog 并发注销工具（竞态丢工具）。
        let mut cfg = self.global_mcp.write();
        self.mcp_sessions.shutdown_plugin(GLOBAL_MCP_KEY);
        self.tools.unregister_mcp_by_plugin(GLOBAL_MCP_KEY);
        *cfg = GlobalMcpConfig { decls, base_dir };
        sync_global_mcp_sessions_locked(&self.tools, &cfg, &self.mcp_sessions);
        Ok(())
    }

    /// P2b：从 `pointer-server.toml` 重新解析并热重载全局 MCP（管理 API 用）。
    /// 无配置文件 / 非 toml / 解析失败时清空全局 MCP（等价于停用）。
    pub fn reload_global_mcp_from_config(&self) -> anyhow::Result<GlobalMcpView> {
        let (decls, base_dir) =
            crate::server_config::reload_mcp_servers_config()?.unwrap_or_default();
        self.reload_global_mcp(decls, base_dir)?;
        Ok(self.global_mcp_view())
    }

    /// P2b：**界面直接配置**——保存全局 MCP server 列表到用户设置并热重载。
    /// 相对 command 以进程 cwd 为基准（建议界面填写绝对路径）。
    pub fn save_global_mcp_servers(
        &self,
        decls: Vec<crate::plugins::manifest::McpServerDecl>,
    ) -> anyhow::Result<GlobalMcpView> {
        let mut user = self.load_user_settings();
        user.global_mcp_servers = decls.clone();
        self.save_user_settings(&user)?;
        self.reload_global_mcp(decls, PathBuf::from("."))?;
        Ok(self.global_mcp_view())
    }

    /// P2b：全局 MCP 运行状态视图（管理 API / UI）。
    pub fn global_mcp_view(&self) -> GlobalMcpView {
        use crate::plugins::mcp::GLOBAL_MCP_KEY;
        let cfg = self.global_mcp.read();
        let st = self.mcp_sessions.status(GLOBAL_MCP_KEY);
        let has = self.mcp_sessions.has_session(GLOBAL_MCP_KEY);
        let alive = has && self.mcp_sessions.any_alive(GLOBAL_MCP_KEY);
        let degraded = st.as_ref().is_some_and(|s| s.degraded);
        let servers = cfg
            .decls
            .iter()
            .map(|d| GlobalMcpServerView {
                name: d.name.clone(),
                command: d.command.clone(),
                transport: d.transport.clone(),
                status: if degraded {
                    "degraded".to_string()
                } else if alive {
                    "healthy".to_string()
                } else if has {
                    "crashed".to_string()
                } else {
                    "stopped".to_string()
                },
                restart_count: st.as_ref().map(|s| s.restart_count).unwrap_or(0),
                last_error: st.as_ref().and_then(|s| s.last_error.clone()),
                args: d.args.clone(),
                env: d.env.clone(),
                url: d.url.clone(),
                headers: d.headers.clone(),
                tools: self.tools.mcp_tools_for_server(GLOBAL_MCP_KEY, &d.name),
            })
            .collect();
        GlobalMcpView {
            servers,
            enabled: !cfg.decls.is_empty(),
        }
    }

    /// 启动兜底（所有入口统一调用）：刷新技能元数据，并把当前 Enabled 插件的
    /// 技能兜底合并进 general 启用列表。覆盖「旧代码已启用过插件 / 重启后首次
    /// 加载」场景，使插件技能始终自动启用。
    /// server / Tauri 启动流程必须经此初始化，避免行为分叉。
    pub fn init_launch(&self) -> anyhow::Result<usize> {
        let skills = self.skills();
        // 启动兜底可能早于登录：拿不到用户环境就沿用「跳过重扫、保留旧列表」的语义，
        // 不按部署档位回落宿主。
        let bound = self.settings_user_env().ok();
        let env = bound.as_ref().map(|(env, _)| env.as_ref());
        let count = skills.reload_meta(env)?;
        if let Err(err) = self.agents().reload_external(env) {
            log::warn!("init_launch: reload external agents failed: {err:#}");
        }
        self.reconcile_enabled_plugin_skills()?;
        Ok(count)
    }

    /// 遍历当前 Enabled 的普通插件，把其注册技能幂等合并进 general 的 agentSkillState。
    fn reconcile_enabled_plugin_skills(&self) -> anyhow::Result<()> {
        reconcile_enabled_plugin_skills(&self.skills(), &self.plugins, &bound_plugin_scope())
    }

    /// 授权并启用插件（一次性完成授权 + enable + 装配；普通插件自动启用其技能，专家技能仅召唤时加载）。
    /// 粒度化：只装配目标插件，避免全量重装配影响其他插件。
    ///
    /// 返回**装配后的插件记录**：调用方（命令层 / HTTP 层）用返回值构造视图，
    /// 不要再 `plugins.get(&self.plugin_scope(), ..)` 二次查询——本方法返回时
    /// 绑定的环境 guard 已 drop，作用域变成空串，二次查询只会得到「插件不存在」。
    pub fn plugin_enable(
        &self,
        id: &str,
    ) -> anyhow::Result<crate::plugins::registry::PluginRecord> {
        let (env, _user_env) = self.bind_plugin_user_env()?;
        let scope = bound_plugin_scope();
        let status = self.plugins.get(&scope, id).map(|r| r.status.clone());
        if let Some(crate::plugins::registry::PluginStatus::Rejected(reason)) = status {
            return Err(anyhow::anyhow!("插件 {id} 校验失败: {reason}"));
        }
        // P2b：同名 MCP server 冲突——全局优先，插件启用时拒绝（避免静默覆盖）。
        {
            let global = self.global_mcp.read();
            if !global.decls.is_empty() {
                let Some(record) = self.plugins.get(&scope, id) else {
                    return Err(anyhow::anyhow!("插件 {id} 不存在"));
                };
                for decl in &record.manifest.mcp_servers.server {
                    if global.decls.iter().any(|g| g.name == decl.name) {
                        return Err(anyhow::anyhow!(
                            "插件 {id} 的 MCP server `{}` 与全局 MCP 同名（全局优先），请先在设置面板移除/改名全局配置",
                            decl.name
                        ));
                    }
                }
            }
        }
        self.plugins.authorize(env.as_ref(), &scope, id)?;
        self.plugins.enable(env.as_ref(), &scope, id)?;
        let record = self
            .plugins
            .get(&scope, id)
            .ok_or_else(|| anyhow::anyhow!("插件 {id} 不存在"))?;
        crate::plugins::activation::activate_plugin(
            &self.tools,
            &self.skills(),
            &self.agents(),
            &self.extensions,
            &self.hooks,
            &record,
            &env,
        )?;
        sync_mcp_sessions(
            &self.tools,
            &self.plugins,
            &self.mcp_sessions,
            &scope,
            &self.summoned_expert_ids(),
        );
        self.auto_enable_plugin_skills(id, record.is_expert())?;
        Ok(record)
    }

    /// 普通插件启用后，把其注册的技能自动加入通用助手的启用列表并落盘，
    /// 使技能面板显示「已启用」且会话默认加载。
    /// 专家自带技能不走这里（只在会话召唤时进入回合 overlay）。
    /// 普通插件技能只能由插件 enable/disable 生命周期管理（UI 不可手动切换），
    /// 因此这里只追加不删除；卸载时由 `remove_plugin_skills_from_overrides` 清理。
    /// 幂等：仅追加不删除；插件技能未启用时也允许（如只有工具/规则）。
    fn auto_enable_plugin_skills(
        &self,
        plugin_id: &str,
        is_expert: bool,
    ) -> anyhow::Result<()> {
        if is_expert {
            log::info!(
                "plugin {}: 专家自带技能不并入 general（仅召唤时加载）",
                plugin_id
            );
            return Ok(());
        }
        let skill_ids: Vec<String> = self
            .skills()
            .list()
            .iter()
            .filter(|s| s.plugin_id.as_deref() == Some(plugin_id))
            .map(|s| s.id.clone())
            .collect();
        if skill_ids.is_empty() {
            return Ok(());
        }
        let mut user = self.load_user_settings();
        let toggles = user
            .agent_skill_state
            .entry("general".to_string())
            .or_default();
        let mut changed = false;
        for id in &skill_ids {
            if toggles.get(id) != Some(&crate::models::SkillToggle::On) {
                toggles.insert(id.clone(), crate::models::SkillToggle::On);
                changed = true;
            }
        }
        if changed {
            self.save_user_settings(&user)?;
        }
        log::info!(
            "plugin {}: 自动启用 {} 个技能 → general",
            plugin_id,
            skill_ids.len()
        );
        Ok(())
    }

    /// 禁用插件并注销其能力（粒度化：只注销目标插件，不动其他插件）。
    ///
    /// 返回**禁用后的插件记录**（`status = Disabled`），调用方不再二次 `get`。
    pub fn plugin_disable(
        &self,
        id: &str,
    ) -> anyhow::Result<crate::plugins::registry::PluginRecord> {
        let (env, _user_env) = self.bind_plugin_user_env()?;
        let scope = bound_plugin_scope();
        let expert_skill_ids = self
            .plugins
            .get(&scope, id)
            .filter(|r| r.is_expert())
            .map(|r| {
                crate::plugins::registry::plugin_skill_views(&r, env.as_ref())
                    .into_iter()
                    .map(|s| s.id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.plugins.disable(env.as_ref(), &scope, id)?;
        crate::plugins::activation::deactivate_plugin(
            &self.tools,
            &self.skills(),
            &self.agents(),
            &self.extensions,
            &self.hooks,
            id,
        );
        sync_mcp_sessions(
            &self.tools,
            &self.plugins,
            &self.mcp_sessions,
            &scope,
            &self.summoned_expert_ids(),
        );
        if !expert_skill_ids.is_empty() {
            self.remove_plugin_skills_from_overrides(id, &expert_skill_ids)?;
        }
        // 仍在 guard 有效期内取记录：禁用只改状态，记录本身保留。
        self.plugins
            .get(&scope, id)
            .ok_or_else(|| anyhow::anyhow!("插件 {id} 不存在"))
    }

    /// 连接器：启用/禁用一个连接器（写用户状态 + 合并 `mcp.json`），并立即同步会话。
    ///
    /// 仅处理连接器本身的状态与工具装配；OAuth 登录、CLI 安装/登录由调用方按需触发。
    pub fn connector_set_enabled(
        &self,
        session_user_id: &str,
        connector_id: &str,
        enabled: bool,
    ) -> anyhow::Result<()> {
        let env = self.connector_host_env(session_user_id)?;
        if self.connectors.get_for(env.as_ref(), connector_id).is_none() {
            return Err(anyhow::anyhow!("连接器 {connector_id} 不存在"));
        }
        let store = crate::connectors::registry::ConnectorStateStore::for_env(env.clone());
        store.set_enabled(connector_id, enabled)?;
        crate::connectors::registry::write_merged_mcp_config(
            env.as_ref(),
            &store,
            &self.connectors,
        )?;
        self.sync_connector_sessions(session_user_id)?;
        log::info!(
            "connector {connector_id}: 用户 {session_user_id} {}",
            if enabled { "启用" } else { "禁用" }
        );
        Ok(())
    }

    /// 连接器 token：按 `token-schema.json` 校验并保存字段到本机加密凭证库，然后自动启用。
    ///
    /// 只接受 schema 中声明的字段；空值表示清除该字段（必填字段不允许清空）。
    /// 已有值可保留：请求里省略的字段不会删除，便于只更新其中一项。
    pub fn connector_save_token(
        &self,
        session_user_id: &str,
        connector_id: &str,
        values: &HashMap<String, String>,
    ) -> anyhow::Result<()> {
        let env = self.connector_host_env(session_user_id)?;
        let pkg = self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 不存在"))?;
        if pkg.kind != crate::connectors::manifest::ConnectorKind::McpToken {
            anyhow::bail!("连接器 {connector_id} 不是 token 认证");
        }
        let schema = pkg
            .token_schema
            .as_ref()
            .filter(|s| s.has_fields())
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 缺少 token-schema.json"))?;
        let allowed: HashSet<&str> = schema
            .fields
            .iter()
            .map(|f| f.key.trim())
            .filter(|k| !k.is_empty())
            .collect();
        let mut normalized: HashMap<&str, &str> = HashMap::new();
        for (key, value) in values {
            let key = key.trim();
            if !allowed.contains(key) {
                anyhow::bail!("连接器 {connector_id} 的 token-schema 不包含字段 {key}");
            }
            normalized.insert(key, value.as_str());
        }
        let scope = crate::connectors::runtime::connector_secret_scope(connector_id);
        for field in &schema.fields {
            let key = field.key.trim();
            if key.is_empty() {
                continue;
            }
            let Some(value) = normalized.get(key) else {
                continue;
            };
            if value.trim().is_empty() {
                if field.required {
                    let label = field.label.trim();
                    anyhow::bail!(
                        "必填凭证不能为空：{}",
                        if label.is_empty() { key } else { label }
                    );
                }
                crate::secret_store::delete_secret(session_user_id, &scope, key)?;
            } else {
                crate::secret_store::put_secret(session_user_id, &scope, key, value)?;
            }
        }
        let mut missing = Vec::new();
        for field in &schema.fields {
            let key = field.key.trim();
            if key.is_empty() || !field.required {
                continue;
            }
            if crate::secret_store::get_secret(session_user_id, &scope, key)?.is_none() {
                let label = field.label.trim();
                missing.push(if label.is_empty() {
                    key.to_string()
                } else {
                    label.to_string()
                });
            }
        }
        if !missing.is_empty() {
            anyhow::bail!("缺少必填凭证：{}", missing.join("、"));
        }
        if let Err(e) = self.connector_set_enabled(session_user_id, connector_id, true) {
            log::warn!("connector {connector_id}: token 保存后自动启用失败: {e:#}");
            self.sync_connector_sessions(session_user_id)?;
        }
        log::info!("connector {connector_id}: 用户 {session_user_id} 保存 token 凭据");
        Ok(())
    }

    /// 连接器：解绑（撤销远端授权 + 清除本地凭据 + 禁用）。
    ///
    /// - CLI 连接器：执行 `unAuth`；失败则中止，避免留下本地登录态。
    /// - OAuth 连接器：有 `revocation_endpoint` 时撤销 refresh/access token，
    ///   再删除 token、动态客户端与元数据；远端撤销失败只记日志，仍清理本地。
    pub fn connector_unbind(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<()> {
        let env = self.connector_host_env(session_user_id)?;
        let pkg = self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 不存在"))?;

        if let Some(cli) = pkg.cli.as_ref() {
            let platform = crate::connectors::cli::current_platform();
            if crate::connectors::cli::un_auth_command(cli, platform).is_some() {
                let result = self.connector_cli_logout(session_user_id, connector_id)?;
                if !result.success {
                    let detail = result
                        .message
                        .unwrap_or_else(|| "CLI 登出失败".to_string());
                    anyhow::bail!("解绑失败：{detail}");
                }
            }
        }

        let creds = self.connector_creds_store(session_user_id)?;
        if let Some(token) = crate::connectors::oauth::load_token(&creds, connector_id)? {
            if let Some(client) = crate::connectors::oauth::load_client(&creds, connector_id)? {
                let mut revocation_endpoint = crate::connectors::oauth::load_meta(&creds, connector_id)?
                    .and_then(|meta| meta.revocation_endpoint);
                if revocation_endpoint.is_none() {
                    if let Ok((url, headers)) =
                        self.connector_mcp_http_target(session_user_id, connector_id)
                    {
                        if let Ok(discovery) = crate::connectors::oauth::discover_from_mcp_endpoint(
                            &url,
                            &headers,
                            crate::connectors::oauth::default_http_timeout(),
                        ) {
                            revocation_endpoint = discovery.server.revocation_endpoint;
                        }
                    }
                }
                if let Some(endpoint) = revocation_endpoint {
                    let (token_value, hint) = match token
                        .refresh_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(refresh) => (refresh, "refresh_token"),
                        None => (token.access_token.as_str(), "access_token"),
                    };
                    if let Err(e) = crate::connectors::oauth::revoke_token(
                        &endpoint,
                        &client.client_id,
                        client.client_secret.as_deref(),
                        token_value,
                        hint,
                        crate::connectors::oauth::default_http_timeout(),
                    ) {
                        log::warn!(
                            "connector {connector_id}: 撤销 OAuth 令牌失败（继续清理本地凭据）: {e:#}"
                        );
                    }
                }
            }
        }

        self.connector_set_enabled(session_user_id, connector_id, false)?;
        creds.delete(connector_id)?;
        creds.delete(&crate::connectors::oauth::oauth_client_key(connector_id))?;
        creds.delete(&crate::connectors::oauth::oauth_meta_key(connector_id))?;
        if let Some(schema) = pkg.token_schema.as_ref() {
            let scope = crate::connectors::runtime::connector_secret_scope(connector_id);
            for field in &schema.fields {
                let key = field.key.trim();
                if key.is_empty() {
                    continue;
                }
                crate::secret_store::delete_secret(session_user_id, &scope, key)?;
            }
        }
        self.sync_connector_sessions(session_user_id)?;
        log::info!("connector {connector_id}: 用户 {session_user_id} 解绑");
        Ok(())
    }

    /// 连接器：按用户启用状态装配 MCP 会话与连接器技能
    /// （先注销旧的 `connector:<id>` 工具、会话与技能）。
    ///
    /// - 只处理 `is_active()`（enabled 且未被 userDisabled）的连接器；
    /// - 连接器 `skills/` 加载失败只 warn，不影响 MCP 装配；禁用时按
    ///   `connector:<id>` 注销；
    /// - `preAuth: "cli"` 的 stdio 连接器在 CLI 状态非 Connected 时跳过装配（不自动登录）；
    /// - 过期 OAuth token 有 `refresh_token` 时自动刷新并落盘；无 refresh 或刷新
    ///   失败则记录日志并跳过装配（绝不发送明显过期的 token）；
    /// - 占位符缺密钥时 fail closed（跳过该 server，不发送未解析值）；
    /// - CLI-only 连接器不注册 MCP 工具。
    pub fn sync_connector_sessions(&self, session_user_id: &str) -> anyhow::Result<()> {
        let env = self.connector_user_env(session_user_id)?;
        let store = crate::connectors::registry::ConnectorStateStore::for_env(env.clone());
        let states = store.load();
        let skills = self.skills_for(session_user_id);
        let api_base = self.active_platform_auth().request_base();
        let packages = self.connectors.list_for(env.as_ref());
        for pkg in &packages {
            let key = crate::connectors::runtime::connector_session_key_for(session_user_id, &pkg.id);
            self.tools.unregister_connector_by_user(session_user_id, &pkg.id);
            self.mcp_sessions.shutdown_plugin(&key);
            crate::connectors::runtime::forget_connector_clients(&key);
            let skill_key = crate::connectors::runtime::connector_session_key(&pkg.id);
            skills.unregister_by_plugin(&skill_key);
        }
        let creds = crate::connectors::credentials::ConnectorCredentialsStore::for_env(env.clone());
        // 覆盖目录模式（测试 / 配置）下包在宿主路径上，技能文件也要按宿主读。
        let override_io = self
            .connectors
            .packages_dir()
            .map(|_| crate::connectors::registry::marketplace_io());
        let pkg_io: &dyn crate::env::Environment = override_io.as_deref().unwrap_or(env.as_ref());
        for pkg in &packages {
            let Some(state) = states.states.get(&pkg.id) else {
                continue;
            };
            if !state.is_active() {
                continue;
            }
            let key = crate::connectors::runtime::connector_session_key_for(session_user_id, &pkg.id);
            // 连接器技能：加载失败只 warn，不影响 MCP 装配。
            // 技能注册表按用户隔离，plugin_id 沿用不带用户维度的 `connector:<id>`。
            let skill_key = crate::connectors::runtime::connector_session_key(&pkg.id);
            crate::connectors::registry::load_connector_skills_into(
                pkg_io,
                &skills,
                pkg,
                &skill_key,
            );
            if pkg.mcp.is_none() {
                continue;
            }
            let extra_env = crate::connectors::runtime::connector_env_map(
                &pkg.id,
                &pkg.dir,
                env.home_root(),
                &api_base,
            );
            if pkg.needs_cli_pre_auth() {
                if let Some(cli) = &pkg.cli {
                    let platform = crate::connectors::cli::current_platform();
                    match crate::connectors::cli::check_status_with_env(
                        env.as_ref(),
                        cli,
                        platform,
                        std::time::Duration::from_secs(5),
                        &extra_env,
                    ) {
                        Ok(crate::connectors::cli::CliStatus::Connected) => {}
                        Ok(other) => {
                            log::info!(
                                "connector {}: CLI 状态 {other:?}，跳过 MCP 装配",
                                pkg.id
                            );
                            continue;
                        }
                        Err(e) => {
                            log::warn!(
                                "connector {}: CLI 状态检查失败，跳过 MCP 装配: {e:#}",
                                pkg.id
                            );
                            continue;
                        }
                    }
                }
            }
            let token = match crate::connectors::oauth::ensure_fresh_token(
                &creds,
                &pkg.id,
                std::time::Duration::from_secs(10),
            ) {
                Ok(Some(t)) => Some(t.access_token),
                Ok(None) => None,
                Err(e) => {
                    log::warn!("connector {}: {e:#}，跳过 MCP 装配", pkg.id);
                    continue;
                }
            };
            let resolver = crate::connectors::runtime::StorePlaceholderResolver {
                session_user_id,
                connector_id: &pkg.id,
                header_overrides: &state.header_overrides,
                env_overrides: &state.env_overrides,
            };
            let clients = crate::connectors::runtime::activate_connector_mcp(
                &self.tools,
                session_user_id,
                pkg,
                &resolver,
                token.as_deref(),
                &env,
                &api_base,
            );
            if !clients.is_empty() {
                self.mcp_sessions.register(&key, clients);
            }
        }
        self.connectors_synced_users
            .write()
            .insert(session_user_id.trim().to_string());
        Ok(())
    }

    /// 进程内首次使用时补装连接器会话（服务重启后已启用连接器不会自动装配）。
    ///
    /// 登录出口（`apply_plugins_for_user`）、首回合与连接器面板都走这里；
    /// 装配成功后记入 `connectors_synced_users`，后续调用为 O(1) 跳过。
    pub fn ensure_connector_sessions_synced(&self, session_user_id: &str) -> anyhow::Result<()> {
        let uid = session_user_id.trim();
        if uid.is_empty() {
            return Ok(());
        }
        if self.connectors_synced_users.read().contains(uid) {
            return Ok(());
        }
        let _gate = self.connectors_sync_gate.lock();
        if self.connectors_synced_users.read().contains(uid) {
            return Ok(());
        }
        self.sync_connector_sessions(uid)
    }

    /// 连接器：重新扫描当前用户的双桶（`user` → `org`），发现运行期间新导入的连接器包。
    ///
    /// 包缓存按环境维度；运行中新导入的包需要显式重扫才能进入该用户缓存；
    /// 返回本次扫描到的连接器数量。
    pub fn connector_rescan(&self, session_user_id: &str) -> anyhow::Result<usize> {
        let env = self.connector_host_env(session_user_id)?;
        let count = self.connectors.scan_for(env.as_ref())?;
        log::info!("连接器重扫完成（用户 {session_user_id}）：{count} 个");
        Ok(count)
    }

    /// 连接器市场：拉取远端目录并叠加当前用户的安装/启用状态。
    ///
    /// 拉取成功后写目录缓存；网络失败时回退上次同步的目录缓存（没有缓存才报错）。
    pub async fn connector_market_catalog(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<crate::connectors::market::ConnectorMarketCatalog> {
        let auth = self.active_platform_auth();
        let remote = match crate::connectors::market::fetch_catalog(&auth).await {
            Ok(remote) => {
                if let Err(err) = crate::connectors::sync::write_catalog_cache(&remote) {
                    log::warn!("connector market: 写目录缓存失败: {err:#}");
                }
                remote
            }
            Err(err) => match crate::connectors::sync::read_catalog_cache() {
                Some(cached) => {
                    log::warn!("connector market: 拉取目录失败，回退目录缓存: {err:#}");
                    cached
                }
                None => return Err(err),
            },
        };
        let env = self.connector_host_env(session_user_id)?;
        let store = self.connector_state_store(session_user_id)?;
        let states = store.load();
        let connectors = self.connectors.clone();
        tokio::task::spawn_blocking(move || {
            crate::connectors::market::build_catalog(
                env.as_ref(),
                &remote,
                connectors.as_ref(),
                &states,
            )
        })
        .await
        .map_err(|err| anyhow::anyhow!("connector market: build catalog task failed: {err}"))
    }

    /// 连接器市场头像：按 slug 取目录里的 `avatarUrl`，带 Bearer 拉取并缓存到本地，
    /// 返回本地缓存路径；没有头像或拉取失败返回 `None`（前端回退首字占位）。
    pub async fn connector_market_avatar_path(
        &self,
        slug: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        let auth = self.active_platform_auth();
        crate::connectors::market::connector_market_avatar_path(&auth, slug).await
    }

    /// 企业下发包（技能 / 插件）头像：读目录缓存里的 `avatarUrl`，带 Bearer 拉取并缓存，
    /// 返回本地缓存路径；没有头像或拉取失败返回 `None`（前端回退首字占位）。
    pub async fn org_package_avatar_path(
        &self,
        kind: crate::skills::org_sync::PackageKind,
        slug: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        let auth = self.active_platform_auth();
        crate::skills::org_sync::org_package_avatar_path(&auth, kind, slug).await
    }

    /// 企业技能（未安装的「可启用」项）头像。
    pub async fn skill_org_avatar_path(
        &self,
        slug: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        self.org_package_avatar_path(crate::skills::org_sync::PackageKind::Skill, slug)
            .await
    }

    /// 企业插件（未安装项）头像。
    pub async fn org_plugin_avatar_path(
        &self,
        slug: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        self.org_package_avatar_path(crate::skills::org_sync::PackageKind::Plugin, slug)
            .await
    }

    /// 连接器：后台同步一次（拉目录写缓存 → 按 scope 下载 → default_on 自动启用）。
    ///
    /// 只在确实安装/升级了已启用连接器或新启用了 `default_on` 时，才重写合并
    /// `mcp.json` 并按需同步会话；不无条件重建所有会话，也不做 OAuth / CLI 授权。
    pub async fn connector_sync_once(
        &self,
    ) -> anyhow::Result<crate::connectors::sync::SyncReport> {
        let auth = self.active_platform_auth();
        let uid = crate::platform_auth::owner_user_id(&auth)
            .ok_or_else(|| anyhow::anyhow!(crate::platform_auth::PlatformLoginRequired))?;
        let env = self.connector_host_env(&uid)?;
        let store = crate::connectors::registry::ConnectorStateStore::for_env(env.clone());
        let states = store.load();
        let report =
            crate::connectors::sync::sync(&auth, env.as_ref(), &self.connectors, &states)
                .await?;
        if report.installed.is_empty() && report.enable.is_empty() {
            return Ok(report);
        }
        for id in &report.enable {
            store.set_enabled(id, true)?;
        }
        let sessions_changed =
            !report.enable.is_empty() || report.installed.iter().any(|id| store.is_active(id));
        if sessions_changed {
            crate::connectors::registry::write_merged_mcp_config(
                env.as_ref(),
                &store,
                &self.connectors,
            )?;
            self.sync_connector_sessions(&uid)?;
        }
        Ok(report)
    }

    /// 连接器市场：按 slug 安装远端包（落盘 + 写 `connector.json` + 重扫）。
    ///
    /// `activation == "default_on"` 时自动启用（写状态 + 合并 MCP + 同步会话）；
    /// `optional` 只落盘不启用，但若该连接器此前已启用（升级场景）会重新同步会话。
    pub async fn connector_market_install(
        &self,
        session_user_id: &str,
        slug: &str,
    ) -> anyhow::Result<crate::connectors::registry::ConnectorView> {
        let auth = self.active_platform_auth();
        let env = self.connector_host_env(session_user_id)?;
        let meta = crate::connectors::market::install_remote(
            &auth,
            slug,
            env.as_ref(),
            &self.connectors,
        )
        .await?;
        let store = crate::connectors::registry::ConnectorStateStore::for_env(env.clone());
        let was_active = store.is_active(&meta.id);
        if meta.activation == crate::connectors::market::DEFAULT_ON_ACTIVATION {
            self.connector_set_enabled(session_user_id, &meta.id, true)?;
        } else if was_active {
            crate::connectors::registry::write_merged_mcp_config(
                env.as_ref(),
                &store,
                &self.connectors,
            )?;
            self.sync_connector_sessions(session_user_id)?;
        }
        log::info!(
            "connector {}: 市场安装完成（version={}）",
            meta.id,
            meta.version
        );
        self.connector_view(session_user_id, &meta.id)
    }

    /// 连接器：导入本地目录包（目录名作 id，复制到包目录并写 `connector.json`）。
    ///
    /// 目标已存在一律拒绝；成功后重扫注册表并返回连接器视图（不自动启用）。
    pub fn connector_import_local(
        &self,
        session_user_id: &str,
        path: &str,
    ) -> anyhow::Result<crate::connectors::registry::ConnectorView> {
        let env = self.connector_host_env(session_user_id)?;
        let meta = crate::connectors::market::import_local_dir(
            std::path::Path::new(path),
            env.as_ref(),
            &self.connectors,
        )?;
        log::info!("connector {}: 本地导入完成（{path}）", meta.id);
        self.connector_view(session_user_id, &meta.id)
    }

    /// 连接器：当前用户的连接器视图列表（`GET /api/connectors`）。
    pub fn connector_views(
        &self,
        session_user_id: &str,
    ) -> anyhow::Result<Vec<crate::connectors::registry::ConnectorView>> {
        let env = self.connector_host_env(session_user_id)?;
        let store = self.connector_state_store(session_user_id)?;
        let states = store.load();
        let creds = self.connector_creds_store(session_user_id)?.snapshot();
        let mut out = Vec::new();
        for pkg in self.connectors.list_for(env.as_ref()) {
            out.push(self.connector_view_from(
                session_user_id,
                env.as_ref(),
                &pkg,
                &states,
                &creds,
                false,
            ));
        }
        Ok(out)
    }

    /// 连接器：单个连接器视图。
    pub fn connector_view(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::registry::ConnectorView> {
        let env = self.connector_host_env(session_user_id)?;
        let pkg = self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 不存在"))?;
        let store = self.connector_state_store(session_user_id)?;
        let states = store.load();
        let creds = self.connector_creds_store(session_user_id)?.snapshot();
        Ok(self.connector_view_from(
            session_user_id,
            env.as_ref(),
            &pkg,
            &states,
            &creds,
            true,
        ))
    }

    fn connector_view_from(
        &self,
        session_user_id: &str,
        env: &dyn crate::env::Environment,
        pkg: &crate::connectors::manifest::ConnectorPackage,
        states: &crate::connectors::registry::ConnectorStatesFile,
        creds: &crate::connectors::credentials::ConnectorCredentialsSnapshot,
        with_details: bool,
    ) -> crate::connectors::registry::ConnectorView {
        let active = states
            .states
            .get(&pkg.id)
            .map(crate::connectors::registry::ConnectorState::is_active)
            .unwrap_or(false);
        let auth_mode = match pkg.kind {
            crate::connectors::ConnectorKind::McpOAuth => "oauth",
            crate::connectors::ConnectorKind::McpToken => "token",
            crate::connectors::ConnectorKind::McpServerSide => "server-side",
            _ => "cli",
        };
        let is_token = pkg.kind == crate::connectors::ConnectorKind::McpToken;
        let token_schema = if is_token { pkg.token_schema.clone() } else { None };
        let mut token_configured = Vec::new();
        if is_token {
            let scope = crate::connectors::runtime::connector_secret_scope(&pkg.id);
            if let Some(schema) = token_schema.as_ref() {
                for field in &schema.fields {
                    let key = field.key.trim();
                    if key.is_empty() {
                        continue;
                    }
                    if crate::secret_store::get_secret(session_user_id, &scope, key)
                        .ok()
                        .flatten()
                        .is_some()
                    {
                        token_configured.push(key.to_string());
                    }
                }
            }
        }
        let token_ready = if is_token {
            match token_schema.as_ref().filter(|s| s.has_fields()) {
                Some(schema) => schema
                    .fields
                    .iter()
                    .filter(|f| f.required && !f.key.trim().is_empty())
                    .all(|f| token_configured.iter().any(|k| k == f.key.trim())),
                None => true,
            }
        } else {
            false
        };
        // server-side 连接器只在存在 HTTP MCP 端点时走 OAuth 授权（端点可能 401 发现，
        // 如 qcc-company / fbs-connector）；没有 HTTP 端点的保持 `enabled`。
        let has_http_mcp = pkg.mcp_servers().into_iter().any(|(_, s)| {
            s.is_http()
                && s.url
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty())
        });
        // 探测到免 OAuth 的端点（`initialize` 直接成功）不再要求授权。
        let no_auth = states
            .states
            .get(&pkg.id)
            .map(|s| s.no_auth)
            .unwrap_or(false);
        let needs_oauth = !no_auth
            && (pkg.kind == crate::connectors::ConnectorKind::McpOAuth
                || (pkg.kind == crate::connectors::ConnectorKind::McpServerSide
                    && has_http_mcp));
        // 只有需要 OAuth 的连接器才读 token；其余连接器不碰凭据快照。
        let has_token = needs_oauth
            && crate::connectors::oauth::load_token_from_snapshot(creds, &pkg.id)
                .ok()
                .flatten()
                .is_some();
        // OAuth 已拿到 token 即视为 authorized，不因尚未启用而被 `disabled` 覆盖
        // （前端据此区分「未连接」与「已授权但未启用」）。token 连接器同理：
        // 必填字段齐全即 authorized，不要求先启用。
        let status = if is_token {
            if !token_ready {
                if active { "needs-auth" } else { "disabled" }
            } else {
                "authorized"
            }
        } else if needs_oauth && has_token {
            "authorized"
        } else if !active {
            "disabled"
        } else if needs_oauth {
            "needs-auth"
        } else {
            "enabled"
        };
        crate::connectors::registry::ConnectorView {
            connector_id: pkg.id.clone(),
            name: pkg.name.clone(),
            description: pkg.description.clone(),
            kind: pkg.kind.as_str().to_string(),
            auth_mode: auth_mode.to_string(),
            enabled: active,
            status: status.to_string(),
            // 列表只返回元数据；技能 / 工具名只在详情里按需读取。
            skills: if with_details {
                let override_io = self
                    .connectors
                    .packages_dir()
                    .map(|_| crate::connectors::registry::marketplace_io());
                let pkg_io: &dyn crate::env::Environment =
                    override_io.as_deref().unwrap_or(env);
                crate::connectors::registry::connector_skill_ids(pkg_io, pkg)
            } else {
                Vec::new()
            },
            tools: if with_details {
                self.tools
                    .connector_tool_names_for_connector(session_user_id, &pkg.id)
            } else {
                Vec::new()
            },
            token_schema,
            token_configured,
            avatar: crate::connectors::registry::connector_avatar_path(&pkg.dir)
                .map(|p| p.to_string_lossy().into_owned()),
        }
    }

    /// 连接器头像文件路径（包内 `avatars/*` 图片，回退 `assets/avatar.png`）。
    pub fn connector_avatar_path(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        let env = self.connector_host_env(session_user_id)?;
        Ok(self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .and_then(|pkg| crate::connectors::registry::connector_avatar_path(&pkg.dir)))
    }

    /// 已安装技能的头像文件路径（包内 `avatars/*` 图片，回退 `assets/avatar.png`）。
    ///
    /// 从注册表取（持有宿主路径），不读 `skills_for_ui` 的沙箱改写副本。
    pub fn skill_avatar_path(
        &self,
        session_user_id: &str,
        skill_id: &str,
    ) -> anyhow::Result<Option<std::path::PathBuf>> {
        Ok(self
            .skills_for(session_user_id)
            .list()
            .into_iter()
            .find(|skill| skill.id == skill_id)
            .and_then(|skill| skill.avatar)
            .map(std::path::PathBuf::from))
    }

    /// 连接器 OAuth：取 HTTP MCP 端点 URL 与已解析请求头（占位符缺失时 fail closed）。
    fn connector_mcp_http_target(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<(String, std::collections::HashMap<String, String>)> {
        let env = self.connector_host_env(session_user_id)?;
        let pkg = self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 不存在"))?;
        let (_, server) = pkg
            .mcp_servers()
            .into_iter()
            .find(|(_, s)| s.is_http() && s.url.as_deref().is_some_and(|u| !u.trim().is_empty()))
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 没有可用的 HTTP MCP 端点"))?;
        let url = server.url.clone().unwrap_or_default();
        let state_store = self.connector_state_store(session_user_id)?;
        let state = state_store.get(connector_id);
        let resolver = crate::connectors::runtime::StorePlaceholderResolver {
            session_user_id,
            connector_id,
            header_overrides: &state.header_overrides,
            env_overrides: &state.env_overrides,
        };
        let url = crate::connectors::runtime::resolve_placeholders(&url, &resolver)
            .map_err(|e| anyhow::anyhow!("解析连接器 {connector_id} URL 失败: {e:#}"))?;
        // 发现请求带静态头 + 已解析的动态头；占位符缺失时 fail closed。
        let mut header_map = server.static_headers.clone();
        for (k, v) in &server.headers {
            header_map.insert(k.clone(), v.clone());
        }
        let headers = crate::connectors::runtime::resolve_map(&header_map, &resolver)
            .map_err(|e| anyhow::anyhow!("解析连接器 {connector_id} 请求头失败: {e:#}"))?;
        Ok((url, headers))
    }

    /// 连接器 OAuth：发起授权（发现 → 绑定 loopback → 复用/动态注册客户端 → 拼授权 URL）。
    ///
    /// 返回的 [`crate::connectors::oauth::PendingAuthorization`] 持有 loopback 监听器，
    /// 必须交给 [`Self::connector_authorize`] 或 `complete_authorization` 收尾。
    pub async fn connector_authorize_start(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::oauth::PendingAuthorization> {
        let (url, headers) = self.connector_mcp_http_target(session_user_id, connector_id)?;
        let creds = self.connector_creds_store(session_user_id)?;
        let scopes: Vec<String> = Vec::new();
        let req = crate::connectors::oauth::ConnectorAuthorizeRequest {
            connector_id,
            mcp_url: &url,
            headers: &headers,
            scopes: &scopes,
            resource: None,
            client_name: "Pointer",
            timeout: crate::connectors::oauth::default_http_timeout(),
            callback_timeout_secs: 180,
        };
        crate::connectors::oauth::start_authorization(&req, &creds).await
    }

    /// 连接器 OAuth：完整授权（打开浏览器 → 等 loopback 回调 → 换 token → 保存 → 自动启用）。
    ///
    /// 供 Tauri / 本地入口使用；服务端 API 用 [`Self::connector_authorize_spawn`]
    /// 避免阻塞请求（普通路由有 30s 超时）。
    pub async fn connector_authorize(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::oauth::OAuthToken> {
        let pending = self
            .connector_authorize_start(session_user_id, connector_id)
            .await?;
        crate::platform_auth::open_url_in_browser(&pending.authorize_url)
            .map_err(|e| anyhow::anyhow!("打开浏览器失败: {e:#}"))?;
        let creds = self.connector_creds_store(session_user_id)?;
        let token =
            crate::connectors::oauth::complete_authorization(pending, &creds).await?;
        self.apply_authorized_connector(session_user_id, connector_id)?;
        Ok(token)
    }

    /// 授权成功后自动启用该连接器（写状态 + 合并 `mcp.json` + 同步会话）。
    ///
    /// 启用失败只记录日志并退回到仅同步会话，避免丢失已保存的 token。
    fn apply_authorized_connector(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<()> {
        match self.connector_set_enabled(session_user_id, connector_id, true) {
            Ok(()) => Ok(()),
            Err(e) => {
                log::warn!("connector {connector_id}: 授权后自动启用失败: {e:#}");
                self.sync_connector_sessions(session_user_id)
            }
        }
    }

    /// 连接器 OAuth：发起授权并后台等待回调（服务端 API 用，立即返回授权 URL + state）。
    pub async fn connector_authorize_spawn(
        self: &Arc<Self>,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::oauth::ConnectorAuthorizeStart> {
        // 先探测 MCP 端点：免 OAuth 的端点直接启用，避免把 200/202 误报成「未返回 401」。
        let (url, headers) = self.connector_mcp_http_target(session_user_id, connector_id)?;
        let probe = {
            let url = url.clone();
            let headers = headers.clone();
            tokio::task::spawn_blocking(move || {
                crate::connectors::oauth::probe_mcp_endpoint(
                    &url,
                    &headers,
                    crate::connectors::oauth::default_http_timeout(),
                )
            })
            .await
            .map_err(|e| anyhow::anyhow!("MCP 端点探测任务失败: {e}"))?
        };
        match probe {
            crate::connectors::oauth::McpEndpointProbe::Open => {
                let store = self.connector_state_store(session_user_id)?;
                store.set_no_auth(connector_id, true)?;
                self.connector_set_enabled(session_user_id, connector_id, true)?;
                log::info!("connector {connector_id}: MCP 端点免 OAuth，已直接启用");
                return Ok(crate::connectors::oauth::ConnectorAuthorizeStart {
                    connector_id: connector_id.to_string(),
                    authorize_url: String::new(),
                    state: String::new(),
                    no_auth: true,
                });
            }
            crate::connectors::oauth::McpEndpointProbe::NeedsOAuth { .. } => {
                // 之前可能误标为免 OAuth；重新探测要求授权时清除，恢复“需授权”状态。
                self.connector_state_store(session_user_id)?
                    .set_no_auth(connector_id, false)?;
            }
            crate::connectors::oauth::McpEndpointProbe::Failed { status, body } => {
                self.connector_state_store(session_user_id)?
                    .set_no_auth(connector_id, false)?;
                return Err(anyhow::anyhow!(
                    "MCP 端点不可用（status={}）：{}",
                    status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "网络错误".to_string()),
                    body.chars().take(200).collect::<String>()
                ));
            }
        }
        let pending = self
            .connector_authorize_start(session_user_id, connector_id)
            .await?;
        let start = pending.start_info();
        let creds = self.connector_creds_store(session_user_id)?;
        let core = self.clone();
        let uid = session_user_id.to_string();
        let cid = connector_id.to_string();
        tokio::spawn(async move {
            match crate::connectors::oauth::complete_authorization(pending, &creds).await {
                Ok(_) => {
                    let core2 = core.clone();
                    let uid2 = uid.clone();
                    let cid2 = cid.clone();
                    match tokio::task::spawn_blocking(move || {
                        core2.apply_authorized_connector(&uid2, &cid2)
                    })
                    .await
                    {
                        Ok(Ok(())) => {
                            log::info!("connector {cid}: OAuth 授权完成并已自动启用");
                        }
                        Ok(Err(e)) => {
                            log::warn!("connector {cid}: 授权后自动启用失败: {e:#}");
                        }
                        Err(e) => log::warn!("connector {cid}: 授权后启用任务失败: {e}"),
                    }
                }
                Err(e) => log::warn!("connector {cid}: OAuth 授权失败: {e:#}"),
            }
        });
        Ok(start)
    }

    /// 连接器 CLI：取连接器包与其 `cli.json` 配置（包或配置不存在时报错）。
    fn connector_cli_package(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<(
        Arc<crate::connectors::manifest::ConnectorPackage>,
        crate::connectors::manifest::CliConfig,
    )> {
        let env = self.connector_host_env(session_user_id)?;
        let pkg = self
            .connectors
            .get_for(env.as_ref(), connector_id)
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 不存在"))?;
        let cli = pkg
            .cli
            .clone()
            .ok_or_else(|| anyhow::anyhow!("连接器 {connector_id} 没有 CLI 配置"))?;
        Ok((pkg, cli))
    }

    /// 连接器 CLI：取连接器包里的 `cli.json` 配置（不存在时报错）。
    fn connector_cli_config(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::manifest::CliConfig> {
        Ok(self.connector_cli_package(session_user_id, connector_id)?.1)
    }

    /// 连接器运行环境（环境内执行）：`CONNECTOR_DIR`（环境路径）、`POINTER_API_BASE`、
    /// `pointer-admin` 的 `POINTER_ADMIN_TOKEN_FILE`（环境路径）。
    fn connector_runtime_env(
        &self,
        env: &dyn crate::env::Environment,
        pkg: &crate::connectors::manifest::ConnectorPackage,
    ) -> std::collections::BTreeMap<String, String> {
        let api_base = self.active_platform_auth().request_base();
        // 包元数据来自宿主侧扫描（pkg.dir 是宿主路径）；沙箱执行时翻成环境内路径。
        let pkg_dir = if env.path_map().is_host_passthrough() {
            pkg.dir.clone()
        } else {
            env.path_map()
                .to_agent(&pkg.dir)
                .unwrap_or_else(|_| pkg.dir.clone())
        };
        crate::connectors::runtime::connector_env_map(
            &pkg.id,
            &pkg_dir,
            env.home_root(),
            &api_base,
        )
    }

    fn cli_action_snapshot(
        map: &ConnectorCliActionMap,
        connector_id: &str,
    ) -> crate::connectors::cli::CliActionRuntime {
        map.lock()
            .get(connector_id)
            .map(|rt| rt.lock().clone())
            .unwrap_or_default()
    }

    /// 开始一次后台动作：已有运行中的任务时返回 `None`（防重复）。
    fn start_cli_action(
        map: &ConnectorCliActionMap,
        connector_id: &str,
    ) -> Option<Arc<Mutex<crate::connectors::cli::CliActionRuntime>>> {
        let mut guard = map.lock();
        if let Some(cur) = guard.get(connector_id) {
            if cur.lock().is_running() {
                return None;
            }
        }
        let rt = Arc::new(Mutex::new(crate::connectors::cli::CliActionRuntime::running()));
        guard.insert(connector_id.to_string(), rt.clone());
        Some(rt)
    }

    /// 请求取消运行中的动作；没有运行中的任务时返回 `false`。
    fn cancel_cli_action(map: &ConnectorCliActionMap, connector_id: &str) -> bool {
        let rt = map.lock().get(connector_id).cloned();
        if let Some(rt) = rt {
            let guard = rt.lock();
            if guard.is_running() {
                guard.request_cancel();
                return true;
            }
        }
        false
    }

    /// 等运行中的动作停下（取消后流式执行器会在几十毫秒内 kill 进程）。
    fn wait_cli_action_stopped(
        map: &ConnectorCliActionMap,
        connector_id: &str,
        timeout: std::time::Duration,
    ) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let running = map
                .lock()
                .get(connector_id)
                .map(|rt| rt.lock().is_running())
                .unwrap_or(false);
            if !running {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// 连接器 CLI：同步检查连接状态与版本（各 5s 超时），并附带后台登录/安装状态快照。
    pub fn connector_cli_status(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliStatusView> {
        let (pkg, cli) = self.connector_cli_package(session_user_id, connector_id)?;
        let platform = crate::connectors::cli::current_platform();
        let env = self.connector_user_env(session_user_id)?;
        let extra_env = self.connector_runtime_env(env.as_ref(), &pkg);
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        let timeout = std::time::Duration::from_secs(5);
        let status = crate::connectors::cli::check_status_with_env(
            env.as_ref(),
            &cli,
            platform,
            timeout,
            &extra_env,
        )?;
        let version_ok = match crate::connectors::cli::check_version_with_env(
            env.as_ref(),
            &cli,
            platform,
            timeout,
            &extra_env,
        ) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("connector {connector_id}: CLI 版本检查失败: {e:#}");
                None
            }
        };
        let auth = Self::cli_action_snapshot(&self.connector_cli_auth, &action_key);
        let install = Self::cli_action_snapshot(&self.connector_cli_install, &action_key);
        // 已安装判定：有 versionCheck 时以版本满足为准；没有 versionCheck（zspace-nas）
        // 时看本次安装是否成功，或 status 命令已能匹配（CLI 可运行）。
        let installed = match version_ok {
            Some(true) => true,
            Some(false) => false,
            None => {
                install.state == crate::connectors::cli::CLI_STATE_SUCCEEDED
                    || matches!(status, crate::connectors::cli::CliStatus::Connected)
            }
        };
        Ok(crate::connectors::cli::CliStatusView {
            status: status.as_str().to_string(),
            version_ok,
            installed,
            auth_state: auth.state,
            auth_url: auth.url,
            auth_output: auth.output,
            auth_error: auth.error,
            install_state: install.state,
            install_output: install.output,
            install_error: install.error,
        })
    }

    /// 连接器 CLI：后台安装（`init`，300s 超时），流式回传安装输出，立即返回 `started`。
    pub fn connector_cli_install_spawn(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliActionStarted> {
        let (pkg, cli) = self.connector_cli_package(session_user_id, connector_id)?;
        let platform = crate::connectors::cli::current_platform();
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        if crate::connectors::cli::init_command(&cli, platform).is_none() {
            return Err(anyhow::anyhow!(
                "该连接器在平台 `{platform}` 上没有 init 命令"
            ));
        }
        let env = self.connector_user_env(session_user_id)?;
        // init 在用户会话环境内执行：容器档位落在该用户 home，local 档位 env 即宿主。
        let extra_env = self.connector_runtime_env(env.as_ref(), &pkg);
        let env_task = env.clone();
        let Some(runtime) = Self::start_cli_action(&self.connector_cli_install, &action_key)
        else {
            return Ok(crate::connectors::cli::CliActionStarted { started: false });
        };
        let cid = connector_id.to_string();
        let cancel = runtime.lock().cancel.clone();
        tokio::task::spawn_blocking(move || {
            const TIMEOUT_SECS: u64 = 300;
            let res = {
                let rt_cb = runtime.clone();
                let mut on_output = |chunk: &str| rt_cb.lock().append_output(chunk);
                crate::connectors::cli::run_init_streaming(
                    env_task.as_ref(),
                    &cli,
                    platform,
                    std::time::Duration::from_secs(TIMEOUT_SECS),
                    &cancel,
                    &extra_env,
                    &mut on_output,
                )
            };
            let cancelled = cancel.load(Ordering::Relaxed);
            let mut g = runtime.lock();
            if cancelled {
                g.state = crate::connectors::cli::CLI_STATE_CANCELLED.to_string();
                g.error = None;
                log::info!("connector {cid}: CLI 安装已取消");
                return;
            }
            match res {
                Ok(out) if out.success() => {
                    g.state = crate::connectors::cli::CLI_STATE_SUCCEEDED.to_string();
                    g.error = None;
                    log::info!("connector {cid}: CLI 安装完成");
                }
                Ok(out) => {
                    let detail = if out.timed_out {
                        format!("安装超时（{TIMEOUT_SECS}s）")
                    } else {
                        crate::connectors::cli::cli_error_detail(&out)
                    };
                    log::warn!(
                        "connector {cid}: CLI 安装失败（exit={}）: {detail}",
                        out.exit_code
                    );
                    g.state = crate::connectors::cli::CLI_STATE_FAILED.to_string();
                    g.error = Some(detail);
                }
                Err(e) => {
                    let detail = format!("{e:#}");
                    log::warn!("connector {cid}: CLI 安装失败: {detail}");
                    g.state = crate::connectors::cli::CLI_STATE_FAILED.to_string();
                    g.error = Some(detail);
                }
            }
        });
        Ok(crate::connectors::cli::CliActionStarted { started: true })
    }

    /// 连接器 CLI：取消运行中的安装（幂等）。
    pub fn connector_cli_install_cancel(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliActionStarted> {
        let _ = self.connector_cli_config(session_user_id, connector_id)?;
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        let started = Self::cancel_cli_action(&self.connector_cli_install, &action_key);
        if started {
            log::info!("connector {connector_id}: 已请求取消 CLI 安装");
        }
        Ok(crate::connectors::cli::CliActionStarted { started })
    }

    /// 连接器 CLI：后台登录（`auth` 步骤，300s 超时），流式回传输出与授权链接，
    /// 成功后同步会话；可被 [`Self::connector_cli_auth_cancel`] 取消。
    pub fn connector_cli_auth_spawn(
        self: &Arc<Self>,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliActionStarted> {
        let (pkg, cli) = self.connector_cli_package(session_user_id, connector_id)?;
        let platform = crate::connectors::cli::current_platform();
        let steps = crate::connectors::cli::auth_steps(&cli, platform);
        if steps.is_empty() {
            return Err(anyhow::anyhow!(
                "该连接器在平台 `{platform}` 上没有 auth 命令"
            ));
        }
        let env = self.connector_user_env(session_user_id)?;
        // auth 在用户会话环境内执行：容器档位落在该用户 home，local 档位 env 即宿主。
        let env_extra_env = self.connector_runtime_env(env.as_ref(), &pkg);
        let env_task = env.clone();
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        let Some(runtime) = Self::start_cli_action(&self.connector_cli_auth, &action_key) else {
            return Ok(crate::connectors::cli::CliActionStarted { started: false });
        };
        // 授权链接域名偏好：各步骤的 authUrlDomain + cli 级 authUrlDomain。
        let domains: Vec<String> = steps
            .iter()
            .filter_map(|s| s.auth_url_domain.clone())
            .chain(cli.auth_url_domain.clone())
            .collect();
        let core = self.clone();
        let uid = session_user_id.to_string();
        let cid = connector_id.to_string();
        let cancel = runtime.lock().cancel.clone();
        tokio::spawn(async move {
            const TIMEOUT_SECS: u64 = 300;
            let cli_task = cli.clone();
            let env_extra_env_task = env_extra_env.clone();
            let rt_for_task = runtime.clone();
            let cid_task = cid.clone();
            let cancel_task = cancel.clone();
            let task = tokio::task::spawn_blocking(move || {
                let rt_cb = rt_for_task.clone();
                let domains_cb = domains;
                let mut on_output = |chunk: &str| {
                    let mut g = rt_cb.lock();
                    g.append_output(chunk);
                    if g.url.is_none() {
                        if let Some(url) =
                            crate::connectors::cli::extract_url_preferring(&g.output, &domains_cb)
                        {
                            log::info!("connector {cid_task}: 授权链接已获取: {url}");
                            g.url = Some(url);
                        }
                    }
                };
                let res = crate::connectors::cli::run_auth_steps_streaming(
                    env_task.as_ref(),
                    &cli_task,
                    platform,
                    std::time::Duration::from_secs(TIMEOUT_SECS),
                    &cancel_task,
                    &env_extra_env_task,
                    &mut on_output,
                );
                // 状态在阻塞线程里直接落定：取消时即使 tokio 调度线程正被同步等待占用，
                // `connector_cli_status` / `connector_cli_logout` 也能立刻看到终态。
                let cancelled = cancel_task.load(Ordering::Relaxed);
                let finish = |state: &str, error: Option<String>| {
                    let mut g = rt_for_task.lock();
                    // 失败/取消后旧授权链接已失效，清掉避免用户从弹窗里再次打开触发 Oray state 错误。
                    if state != crate::connectors::cli::CLI_STATE_SUCCEEDED {
                        g.url = None;
                    }
                    g.state = state.to_string();
                    g.error = error;
                };
                match res {
                    Ok(_) if !cancelled => {
                        // 有些 CLI（如 awesun-cli）登录失败仍以 0 退出，只把错误打印到输出；
                        // 这里再用 status 命令核实，避免把失败误报成登录成功。
                        let connected = match core.connector_user_env(&uid) {
                            Ok(env) => {
                                let mut connected = false;
                                for attempt in 0..3 {
                                    match crate::connectors::cli::check_status_with_env(
                                        env.as_ref(),
                                        &cli_task,
                                        platform,
                                        std::time::Duration::from_secs(5),
                                        &env_extra_env_task,
                                    ) {
                                        Ok(crate::connectors::cli::CliStatus::Disconnected)
                                            if attempt < 2 =>
                                        {
                                            std::thread::sleep(std::time::Duration::from_millis(300));
                                        }
                                        Ok(crate::connectors::cli::CliStatus::Disconnected) => {
                                            connected = false;
                                            break;
                                        }
                                        Ok(_) => {
                                            connected = true;
                                            break;
                                        }
                                        Err(e) => {
                                            log::warn!(
                                                "connector {cid_task}: CLI 登录后状态检查失败: {e:#}"
                                            );
                                            connected = false;
                                            break;
                                        }
                                    }
                                }
                                connected
                            }
                            Err(e) => {
                                log::warn!("connector {cid_task}: 读取 CLI 环境失败: {e:#}");
                                false
                            }
                        };
                        if !connected {
                            let detail = {
                                let g = rt_for_task.lock();
                                crate::connectors::cli::auth_output_error(&cli_task, &g.output)
                                    .unwrap_or_else(|| {
                                        "CLI 未登录（退出码 0，但状态检查未通过）".to_string()
                                    })
                            };
                            log::warn!("connector {cid_task}: CLI 登录未生效: {detail}");
                            finish(crate::connectors::cli::CLI_STATE_FAILED, Some(detail));
                        } else {
                            match core.sync_connector_sessions(&uid) {
                                Ok(()) => log::info!("connector {cid_task}: CLI 登录完成并已同步"),
                                Err(e) => {
                                    log::warn!("connector {cid_task}: CLI 登录后同步失败: {e:#}")
                                }
                            }
                            finish(crate::connectors::cli::CLI_STATE_SUCCEEDED, None);
                        }
                    }
                    Ok(_) => {
                        log::info!("connector {cid_task}: CLI 登录已取消");
                        finish(crate::connectors::cli::CLI_STATE_CANCELLED, None);
                    }
                    Err(e) => {
                        if cancelled {
                            log::info!("connector {cid_task}: CLI 登录已取消");
                            finish(crate::connectors::cli::CLI_STATE_CANCELLED, None);
                        } else {
                            // 失败文案优先用 cli.json 的 authFailureCleanups（如豆包账号策略错误）。
                            let detail = {
                                let g = rt_for_task.lock();
                                crate::connectors::cli::cleanup_error_message(&cli_task, &g.output)
                                    .unwrap_or_else(|| format!("{e:#}"))
                            };
                            log::warn!("connector {cid_task}: CLI 登录失败: {detail}");
                            finish(crate::connectors::cli::CLI_STATE_FAILED, Some(detail));
                        }
                    }
                }
            });
            if let Err(e) = task.await {
                log::warn!("connector {cid}: CLI 登录任务失败: {e}");
                let mut g = runtime.lock();
                if g.is_running() {
                    g.state = crate::connectors::cli::CLI_STATE_FAILED.to_string();
                    g.error = Some(format!("登录任务失败: {e}"));
                }
            }
        });
        Ok(crate::connectors::cli::CliActionStarted { started: true })
    }

    /// 连接器 CLI：取消运行中的登录（幂等：没有运行中的任务返回 `started=false`）。
    pub fn connector_cli_auth_cancel(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliActionStarted> {
        let _ = self.connector_cli_config(session_user_id, connector_id)?;
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        let started = Self::cancel_cli_action(&self.connector_cli_auth, &action_key);
        if started {
            log::info!("connector {connector_id}: 已请求取消 CLI 登录");
        }
        Ok(crate::connectors::cli::CliActionStarted { started })
    }

    /// 连接器 CLI：同步登出（`unAuth`，30s 超时）并返回执行结果。
    ///
    /// - 先取消运行中的登录 / 安装，避免后台进程在登出后重新写入配置；
    /// - 未配置 / 未登录视为成功（幂等）。
    pub fn connector_cli_logout(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> anyhow::Result<crate::connectors::cli::CliCommandResult> {
        let (pkg, cli) = self.connector_cli_package(session_user_id, connector_id)?;
        let platform = crate::connectors::cli::current_platform();
        let action_key = connector_cli_action_key(session_user_id, connector_id);
        Self::cancel_cli_action(&self.connector_cli_auth, &action_key);
        Self::cancel_cli_action(&self.connector_cli_install, &action_key);
        Self::wait_cli_action_stopped(
            &self.connector_cli_auth,
            &action_key,
            std::time::Duration::from_secs(2),
        );
        Self::wait_cli_action_stopped(
            &self.connector_cli_install,
            &action_key,
            std::time::Duration::from_secs(2),
        );
        // 若后台任务尚未被调度（或仍在收尾），直接落成「已取消」终态：取消标志已置位，
        // 任务真正停下时同样写入 cancelled，不会误标 succeeded / failed。
        for map in [&self.connector_cli_auth, &self.connector_cli_install] {
            if let Some(rt) = map.lock().get(&action_key) {
                let mut g = rt.lock();
                if g.is_running() {
                    g.state = crate::connectors::cli::CLI_STATE_CANCELLED.to_string();
                    g.error = None;
                }
            }
        }
        let env = self.connector_user_env(session_user_id)?;
        let extra_env = self.connector_runtime_env(env.as_ref(), &pkg);
        let out = crate::connectors::cli::run_un_auth_with_env(
            env.as_ref(),
            &cli,
            platform,
            std::time::Duration::from_secs(30),
            &extra_env,
        )?;
        let result = crate::connectors::cli::logout_result(out);
        // 登出后清空登录状态快照（保留取消标志，旧任务若仍在收尾不会误标 succeeded）。
        if let Some(rt) = self.connector_cli_auth.lock().get(&action_key) {
            let mut g = rt.lock();
            if !g.is_running() {
                *g = crate::connectors::cli::CliActionRuntime::default();
            }
        }
        log::info!(
            "connector {connector_id}: CLI 登出{}",
            if result.success { "完成" } else { "失败" }
        );
        Ok(result)
    }

    /// 卸载插件并注销其能力，同时从其技能启用列表中移除插件技能。
    pub fn plugin_uninstall(&self, id: &str) -> anyhow::Result<()> {
        let (env, _user_env) = self.bind_plugin_user_env()?;
        let scope = bound_plugin_scope();
        // 卸载前收集该插件的技能 id：专家技能已不进全局注册表，要从插件目录读取；
        // 普通插件仍从注册表收集（卸载后 registry 已注销，取不到）。
        let mut plugin_skill_ids: Vec<String> = self
            .plugins
            .get(&scope, id)
            .map(|r| {
                crate::plugins::registry::plugin_skill_views(&r, env.as_ref())
                    .into_iter()
                    .map(|s| s.id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        plugin_skill_ids.extend(
            self.skills()
                .list()
                .iter()
                .filter(|s| s.plugin_id.as_deref() == Some(id))
                .map(|s| s.id.clone()),
        );
        plugin_skill_ids.sort();
        plugin_skill_ids.dedup();
        // 组织插件：用户树 `plugins/org/<id>` 是 `org-plugins` 缓存的拷贝。
        // 卸载时必须连共享缓存和 `.org_manifest` 一起清掉，否则下一次物化会把包拷回来。
        let org_bucket = crate::plugins::org_plugins_dir(env.as_ref()).ok();
        let is_org_plugin = self.plugins.get(&scope, id).is_some_and(|rec| {
            let dir = crate::plugins::env_view_path(env.as_ref(), &rec.dir);
            org_bucket
                .as_ref()
                .is_some_and(|bucket| dir.starts_with(bucket))
        });
        if is_org_plugin {
            let uid = crate::platform_auth::owner_user_id(&self.active_platform_auth())
                .or_else(crate::session_user_env::current_identity)
                .unwrap_or_default();
            crate::skills::org_sync::disable_package(
                crate::skills::org_sync::PackageKind::Plugin,
                id,
                &uid,
            )
            .with_context(|| format!("清理企业插件缓存失败: {id}"))?;
        }
        self.plugins.uninstall(env.as_ref(), &scope, id)?;
        // uninstall 已把记录从 registry 删除，apply_plugins 遍历不到 → 显式注销能力
        crate::plugins::activation::deactivate_plugin(
            &self.tools,
            &self.skills(),
            &self.agents(),
            &self.extensions,
            &self.hooks,
            id,
        );
        sync_mcp_sessions(
            &self.tools,
            &self.plugins,
            &self.mcp_sessions,
            &scope,
            &self.summoned_expert_ids(),
        );
        // 记录已从 registry 删除，sync_mcp_sessions 遍历不到它 → 显式关会话。
        self.mcp_sessions.shutdown_plugin(id);
        self.remove_plugin_skills_from_overrides(id, &plugin_skill_ids)?;
        Ok(())
    }

    /// 登录装配后清理历史版本写入的专家技能开关：专家技能不再进常规技能集合，
    /// 残留的 `On` 会变成 missing id。
    fn cleanup_expert_skill_overrides(
        &self,
        scope: &str,
        env: &dyn crate::env::Environment,
    ) -> anyhow::Result<()> {
        let mut skill_ids = Vec::new();
        for record in self.plugins.list(scope).iter().filter(|r| r.is_expert()) {
            skill_ids.extend(
                crate::plugins::registry::plugin_skill_views(record, env)
                    .into_iter()
                    .map(|s| s.id),
            );
        }
        if skill_ids.is_empty() {
            return Ok(());
        }
        self.remove_skill_ids_from_overrides(&skill_ids)
    }

    /// 从所有 agent 的启用列表移除指定技能 id 并落盘（幂等）。
    fn remove_skill_ids_from_overrides(&self, skill_ids: &[String]) -> anyhow::Result<()> {
        if skill_ids.is_empty() {
            return Ok(());
        }
        let mut user = self.load_user_settings();
        let mut changed = false;
        for toggles in user.agent_skill_state.values_mut() {
            let before = toggles.len();
            toggles.retain(|id, _| !skill_ids.contains(id));
            if toggles.len() != before {
                changed = true;
            }
        }
        if changed {
            self.save_user_settings(&user)?;
        }
        Ok(())
    }

    /// 卸载插件后，把该插件的技能 id 从所有 agent 的启用列表移除并落盘，
    /// 避免残留 id 出现在 `<available_skills>` 注入占位。
    /// 幂等：仅移除不新增；插件技能为空时也允许。
    fn remove_plugin_skills_from_overrides(
        &self,
        plugin_id: &str,
        skill_ids: &[String],
    ) -> anyhow::Result<()> {
        if skill_ids.is_empty() {
            return Ok(());
        }
        self.remove_skill_ids_from_overrides(skill_ids)?;
        log::info!(
            "plugin {}: 从启用列表移除 {} 个技能",
            plugin_id,
            skill_ids.len()
        );
        Ok(())
    }

    fn deployment_is_sandbox_tier(uid: &str) -> bool {
        let Ok(cfg) = crate::env::provider::ProviderConfig::from_env() else {
            return false;
        };
        match cfg.resolve(if uid.is_empty() { None } else { Some(uid) }) {
            Ok(resolved) => matches!(
                resolved.tier,
                crate::env::provider::Tier::Headless | crate::env::provider::Tier::Desktop
            ),
            Err(err) => {
                log::warn!("skills: resolve tier for UI path mapping failed: {err:#}");
                false
            }
        }
    }

    /// 把当前登录用户的 home/data 绑到本线程，供设置页技能 / 插件发现与导入使用。
    ///
    /// 技能 `skill_roots` 与插件作用域都依赖 `current_env()`；
    /// Web/桌面设置接口若不先绑定，列表会静默为空。
    pub(crate) fn bind_settings_user_env(&self) -> anyhow::Result<crate::env::EnvironmentGuard> {
        self.settings_user_env().map(|(_, guard)| guard)
    }

    /// 设置页 / 技能页归属的 uid：**进程内当前登录用户**（`platform_user_id`）。
    ///
    /// 与 [`Self::runtime_settings_user_id`] 分工不同：后者是「本线程 / 本请求的归属」，
    /// 拿不到即 fail-closed；这里是「设置页要绑哪一份用户树」，由登录态决定。
    /// 设置页入口必须用**同一个** uid 绑环境、扫注册表、读设置——否则会出现
    /// 「环境按登录用户绑、设置按空身份读」，读到的永远是 `UserSettings::default()`。
    fn settings_scope_uid(&self) -> anyhow::Result<String> {
        let uid = self
            .active_platform_auth()
            .platform_user_id()
            .unwrap_or_default();
        let uid = uid.trim();
        if uid.is_empty() {
            anyhow::bail!("请先登录后再管理技能与插件");
        }
        Ok(uid.to_string())
    }

    /// 同 [`Self::bind_settings_user_env`]，同时交出这次绑定的环境。
    ///
    /// 需要往下传环境（装配插件、读用户树）的入口用它，而不是绑完再回头查线程绑定。
    pub fn settings_user_env(
        &self,
    ) -> anyhow::Result<(Arc<dyn crate::env::Environment>, crate::env::EnvironmentGuard)> {
        self.settings_user_env_with_materialize(true)
    }

    /// `materialize = false`：只建/绑环境，**不**把企业包物化进用户树。
    /// 后台同步循环要用这个口径（循环不写用户树）。
    fn settings_user_env_with_materialize(
        &self,
        materialize: bool,
    ) -> anyhow::Result<(Arc<dyn crate::env::Environment>, crate::env::EnvironmentGuard)> {
        let uid = self.settings_scope_uid()?;
        let uid = uid.as_str();
        // 桶形态按**该用户**的档位判：local → 软链（宿主侧看得见），容器档位 → 挂载点。
        let buckets = crate::env::skill_bucket_mode_for_user(uid);
        let layout = crate::user_data_paths::ensure_user_layout(uid, "settings", buckets)?;
        // Bring control-plane caches into this user's home tree before discovery.
        // 物化写的是该用户树（容器要挂载的那份宿主目录）：取 `EnvUse::Bootstrap`
        // 并把这份视图交给物化链，别让它自己再要宿主视图。
        if materialize {
            match crate::env::session_env::user_env(uid, crate::env::session_env::EnvUse::Bootstrap) {
                Ok(env) => crate::skills::org_sync::materialize_all_for_user(env.as_ref(), uid),
                Err(err) => log::warn!(
                    "settings: bootstrap view for org materialize failed ({err:#}); skip materialize"
                ),
            }
        }
        let workspace = layout.data.join("workspaces");
        // 目录由 `open_local_layout` 建（同一份 `workspace`），这里不再自己 `create_dir_all`。
        let session = crate::env::SessionEnv::open_local_layout(
            uid,
            "settings",
            &layout,
            &workspace,
            buckets,
        )?;
        log::info!(
            "settings: bind user env scope={}",
            session.scope().id
        );
        let env = session.environment();
        Ok((env, crate::env::EnvironmentGuard::enter(session)))
    }

    /// 后台同步用：已启用插件的 id（扫一遍插件目录，但不物化用户树）。
    pub fn enabled_plugin_ids_for_sync(&self) -> Vec<String> {
        let Ok((_env, _guard)) = self.settings_user_env_with_materialize(false) else {
            return Vec::new();
        };
        if let Err(err) = self.plugins.scan_bound() {
            log::warn!("plugins: scan for org sync failed: {err:#}");
        }
        self.plugins
            .list(&bound_plugin_scope())
            .into_iter()
            .filter(|record| record.status == crate::plugins::registry::PluginStatus::Enabled)
            .map(|record| record.id)
            .collect()
    }

    /// 设置页技能列表：绑定用户环境后按需重扫，APP / Web 共用。
    ///
    /// `rescan = false` 时若该环境已加载过则直接读内存缓存；`true` 强制重扫。
    pub fn skills_for_ui(&self, rescan: bool) -> anyhow::Result<Vec<crate::models::SkillDef>> {
        let (env, _user_env) = self.settings_user_env()?;
        let uid = self.settings_scope_uid()?;
        self.scan_skills_for_ui(env.as_ref(), &uid, rescan)
    }

    /// 在**已绑定的**用户环境上按需重扫技能注册表（调用方负责持有环境守卫）。
    fn scan_skills_for_ui(
        &self,
        env: &dyn crate::env::Environment,
        uid: &str,
        force: bool,
    ) -> anyhow::Result<Vec<crate::models::SkillDef>> {
        // 桶必须与 `effective_skill_ids_for(uid)` 用同一个：无身份时 `self.skills()`
        // 落到 anon 桶，扫完再按 uid 去查就是空表（missing 全量）。
        let skills_reg = self.skills_for(uid);
        if force {
            log::info!("skills: ui list after bind, running forced reload_meta");
            skills_reg.reload_meta_force(Some(env))?;
        } else if !skills_reg.is_loaded_for(env) {
            log::info!("skills: ui list after bind, running reload_meta");
            skills_reg.reload_meta(Some(env))?;
        }
        Ok(self.skills_ui_list_from_registry(uid, &skills_reg))
    }

    /// 始终重扫（并发请求由单飞合并），用于「可启用」区判断包是否已落盘/被移除。
    fn reload_skills_for_ui(
        &self,
        env: &dyn crate::env::Environment,
        uid: &str,
    ) -> anyhow::Result<Vec<crate::models::SkillDef>> {
        let skills_reg = self.skills_for(uid);
        log::info!("skills: ui list after bind, running reload_meta");
        skills_reg.reload_meta(Some(env))?;
        Ok(self.skills_ui_list_from_registry(uid, &skills_reg))
    }

    fn skills_ui_list_from_registry(
        &self,
        uid: &str,
        skills_reg: &crate::skills::SkillRegistry,
    ) -> Vec<crate::models::SkillDef> {
        let mut skills = skills_reg.list();
        // Settings bind LocalEnv (host paths). In sandbox deployments expose guest
        // skill paths so "create project from skill" can pass container cwd checks.
        if Self::deployment_is_sandbox_tier(uid) {
            for skill in &mut skills {
                if let Some(src) = skill.source.as_deref() {
                    if let Some(guest) =
                        crate::workspace_resolve::map_host_skill_path_to_guest(uid, src)
                    {
                        skill.source = Some(guest);
                    }
                }
            }
        }
        skills
    }

    /// 设置页「可启用」区：目录缓存里有、本地还没下载的平台技能。
    ///
    /// 已下载的仍走 [`Self::skills_for_ui`]（注册表），这里只补「还没落到本机」的
    /// 那部分，让员工勾选后由设置保存路径触发按需下载。
    ///
    /// 「已落盘」只看注册表。沙箱档位下用户树里的 `skills/org` 在宿主侧确实是空
    /// 挂载点，但 `LocalEnv::for_user` 的 overlay 把共享缓存 `{app_data}/org-skills`
    /// 盖在它上面，`list_dir` / `read_to_string` 先过 `PathMap`——注册表读到的就是
    /// 共享缓存里的真内容，不需要再单独问一次缓存。
    pub fn available_org_skills_for_ui(
        &self,
    ) -> anyhow::Result<Vec<crate::skills::org_sync::AvailableOrgSkill>> {
        // standalone 没有控制面：旧目录缓存也不得露出平台技能。
        if crate::deployment_mode::is_standalone() {
            return Ok(Vec::new());
        }
        let (env, _user_env) = self.settings_user_env()?;
        let uid = self.settings_scope_uid()?;
        let present: std::collections::HashSet<String> = self
            .reload_skills_for_ui(env.as_ref(), &uid)?
            .into_iter()
            .flat_map(|skill| {
                let mut ids = vec![skill.id];
                // 平台目录按 slug 对齐；包内 name 与目录 slug 不同时，靠目录名
                // 也能认出「已经下载过」，避免一直留在可启用清单里。
                if let Some(slug) = skill
                    .source
                    .as_deref()
                    .and_then(|source| Path::new(source).file_name())
                    .and_then(|name| name.to_str())
                {
                    ids.push(slug.to_string());
                }
                ids
            })
            .collect();
        let enabled = crate::skills::org_sync::enabled_skill_ids_for_user(&uid);
        Ok(crate::skills::org_sync::available_org_skills(
            &present, &enabled,
        ))
    }

    /// 按需查询若干平台技能键是否已落盘（下载轮询用）。
    ///
    /// **只读内存注册表**：不调 `scan_skills_for_ui` / `reload_meta`——后台下载线程
    /// 落盘后已经 `reload_meta`，轮询方没必要每 1.5s 触发一次全量扫描。
    /// 键按 `resolve_id`（直接按注册表 id 匹配，不做别名映射）查，找不到即
    /// `installed = false`。重复键按首次出现去重，保持输入顺序。
    pub fn org_skill_install_status_for_ui(
        &self,
        keys: &[String],
    ) -> anyhow::Result<Vec<crate::skills::org_sync::OrgSkillInstallStatus>> {
        let uid = self.settings_scope_uid()?;
        let reg = self.skills_for(&uid);
        let sandbox = Self::deployment_is_sandbox_tier(&uid);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for key in keys {
            let key = key.trim();
            if key.is_empty() || !seen.insert(key.to_string()) {
                continue;
            }
            let skill = reg.resolve_id(key).and_then(|cid| reg.get(&cid)).map(|mut skill| {
                // 与 `scan_skills_for_ui` 同一口径：沙箱档位把 source 映射成 guest 路径。
                if sandbox {
                    if let Some(src) = skill.source.as_deref() {
                        if let Some(guest) =
                            crate::workspace_resolve::map_host_skill_path_to_guest(&uid, src)
                        {
                            skill.source = Some(guest);
                        }
                    }
                }
                skill
            });
            out.push(crate::skills::org_sync::OrgSkillInstallStatus {
                key: key.to_string(),
                installed: skill.is_some(),
                skill,
            });
        }
        Ok(out)
    }

    /// 设置页技能详情正文：读 `SKILL.md`（已安装走注册表，未安装 / 已停用走企业缓存）。
    ///
    /// 找不到（未安装且本地无缓存）返回空正文，不报错——由 UI 显示空态提示。
    pub fn skill_detail_content_for_ui(
        &self,
        key: &str,
    ) -> anyhow::Result<crate::models::SkillDetailContent> {
        let key = key.trim();
        if key.is_empty() {
            return Ok(crate::models::SkillDetailContent::default());
        }
        let (env, _user_env) = self.settings_user_env()?;
        let uid = self.settings_scope_uid()?;
        let reg = self.skills_for(&uid);
        if let Some(canonical) = reg.resolve_id(key) {
            if let Ok(raw) = reg.read_raw_instructions(env.as_ref(), &canonical) {
                return Ok(crate::models::SkillDetailContent {
                    body: raw.body,
                    path: raw.path,
                });
            }
        }
        if let Some((body, path)) =
            crate::skills::org_sync::read_cached_skill_instructions(key)
        {
            return Ok(crate::models::SkillDetailContent {
                body,
                path: Some(path.to_string_lossy().into_owned()),
            });
        }
        Ok(crate::models::SkillDetailContent::default())
    }

    /// 刷新企业技能 / 插件目录缓存（只拉元数据，不下载包）。
    ///
    /// 后台不再按周期轮询；应用启动与打开面板时各调一次即可让「可启用」
    /// 列表反映控制面最新目录。两类包各试一次，单个失败不影响另一个，
    /// 最后把首个错误抛给调用方。
    pub async fn refresh_org_catalog(&self) -> anyhow::Result<()> {
        let auth = self.active_platform_auth();
        let mut first_err: Option<anyhow::Error> = None;
        for kind in [
            crate::skills::org_sync::PackageKind::Skill,
            crate::skills::org_sync::PackageKind::Plugin,
        ] {
            if let Err(err) =
                crate::skills::org_sync::refresh_catalog(auth.as_ref(), kind).await
            {
                log::warn!(
                    "org {} refresh catalog failed: {err:#}",
                    kind.segment()
                );
                first_err.get_or_insert(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// 企业下发插件目录（含未安装项）：读本地目录缓存并叠加当前用户已安装状态，不联网。
    pub fn list_org_plugins_for_ui(&self) -> Vec<crate::skills::org_sync::OrgPluginView> {
        use crate::skills::org_sync::{read_catalog_cache, OrgPluginView, PackageKind};
        // standalone 没有控制面：旧目录缓存也不得露出企业专家。
        if crate::deployment_mode::is_standalone() {
            return Vec::new();
        }
        let installed: std::collections::HashSet<String> =
            self.plugin_list().iter().map(|r| r.id.clone()).collect();
        read_catalog_cache(PackageKind::Plugin)
            .into_iter()
            .map(|item| OrgPluginView {
                installed: item
                    .plugin_id
                    .as_deref()
                    .map(|id| installed.contains(id))
                    .unwrap_or(false),
                slug: item.slug,
                name: item.name,
                plugin_id: item.plugin_id,
                description: item.description.trim().to_string(),
                version: item.version,
                size_bytes: item.size_bytes,
                activation: item.activation,
                avatar_url: item.avatar_url.trim().to_string(),
                preview: item.preview,
            })
            .collect()
    }

    /// 管理端配置的技能 / 专家推荐位（读本地目录缓存，不联网）。
    ///
    /// standalone 没有控制面：直接返回空列表，旧目录缓存不展示。
    pub fn org_recommendations_for_ui(&self) -> (Vec<String>, Vec<String>) {
        use crate::skills::org_sync::{read_catalog_recommended, PackageKind};
        if crate::deployment_mode::is_standalone() {
            return (Vec::new(), Vec::new());
        }
        (
            read_catalog_recommended(PackageKind::Skill),
            read_catalog_recommended(PackageKind::Plugin),
        )
    }

    /// 未下载企业插件的详情预览（从包内 manifest / SKILL.md 解析，不安装）。
    ///
    /// 桌面端与 Web server 共用：鉴权走 [`Self::active_platform_auth`]（Web 端取请求
    /// 作用域会话，桌面端回落到进程级会话）。
    pub async fn preview_org_plugin_for_ui(
        &self,
        slug: &str,
    ) -> anyhow::Result<crate::skills::org_sync::OrgPluginPreview> {
        let auth = self.active_platform_auth();
        crate::skills::org_sync::preview_package(
            auth.as_ref(),
            crate::skills::org_sync::PackageKind::Plugin,
            slug,
        )
        .await
    }

    /// 按需安装一个企业插件（`optional` 的走这里；`default_on` 后台已自动下过）。
    ///
    /// 安装后重扫插件目录并应用，让新专家立刻出现在本地插件列表里。
    pub async fn install_org_plugin_for_ui(&self, slug: &str) -> anyhow::Result<()> {
        let auth = self.active_platform_auth();
        crate::skills::org_sync::install_package(
            auth.as_ref(),
            crate::skills::org_sync::PackageKind::Plugin,
            slug,
        )
        .await?;
        let (env, _user_env) = self.settings_user_env()?;
        self.plugins.scan_bound()?;
        self.apply_plugins(Some(&env));
        Ok(())
    }

    /// 设置页 zip 导入：写入当前用户 `skills/user` 并刷新注册表。
    pub fn import_skill_zip_for_ui(
        &self,
        bytes: &[u8],
    ) -> anyhow::Result<crate::models::SkillImportResult> {
        let (env, _user_env) = self.settings_user_env()?;
        let uid = self.settings_scope_uid()?;
        self.skills_for(&uid).import_zip(env.as_ref(), bytes)
    }

    /// 从目录批量导入插件（写入该用户 `home/.pointer/plugins/user/<id>/`），随后重新扫描并装配。
    /// 导入插件：目录 → 自动识别 Pointer / Codex / Claude 候选批量导入；
    /// `.zip` 文件 → 解压后同样自动识别导入。返回全部导入报告。
    pub fn plugin_import(
        &self,
        source: &std::path::Path,
    ) -> anyhow::Result<Vec<crate::plugins::importer::ImportReport>> {
        let (env, _user_env) = self.settings_user_env()?;
        let target_root = crate::plugins::user_plugins_dir(env.as_ref())?;
        // 导入源是宿主文件选择器给出的路径（可能在用户主目录之外），问宿主视图：
        // 会话环境的可见范围只有用户 home/data，读不到选择器选中的原文件。
        let host = crate::env::host_env();
        let source_meta = host.metadata(source).map_err(|e| {
            anyhow::anyhow!("无法读取文件 {}: {e}", source.display())
        })?;
        if source_meta.is_file {
            let bytes = host
                .read_file(source)
                .map_err(|e| anyhow::anyhow!("无法读取文件 {}: {e}", source.display()))?;
            return self.plugin_import_zip(&bytes);
        }
        let reports =
            crate::plugins::importer::import_plugin_directory_all(env.as_ref(), source, &target_root)?;
        self.plugins.scan_bound()?;
        self.apply_plugins(Some(&env));
        Ok(reports)
    }

    /// 从 zip 字节导入插件（解压 → 目录导入 → 装配）。
    pub fn plugin_import_zip(
        &self,
        bytes: &[u8],
    ) -> anyhow::Result<Vec<crate::plugins::importer::ImportReport>> {
        let (env, _user_env) = self.settings_user_env()?;
        let target_root = crate::plugins::user_plugins_dir(env.as_ref())?;
        let reports = crate::plugins::importer::import_plugin_zip(env.as_ref(), bytes, &target_root)?;
        self.plugins.scan_bound()?;
        self.apply_plugins(Some(&env));
        Ok(reports)
    }

    /// 发现目录（含一层子目录）中的可导入插件候选，供 UI 列出。
    pub fn plugin_discover(
        &self,
        dir: &std::path::Path,
    ) -> anyhow::Result<Vec<crate::plugins::importer::DiscoveredPlugin>> {
        crate::plugins::importer::discover_plugin_packages(dir)
    }

    /// 列出插件记录（发现/授权/启用状态），供 server / Tauri 命令层返回。
    ///
    /// 先绑定设置页用户环境；该 scope 尚未扫描时再扫一次。
    pub fn plugin_list(&self) -> Vec<crate::plugins::registry::PluginRecord> {
        let _user_env = match self.bind_settings_user_env() {
            Ok(guard) => guard,
            Err(err) => {
                log::warn!("plugins: list skipped, cannot bind settings user env: {err:#}");
                return Vec::new();
            }
        };
        if let Err(err) = self.plugins.scan_bound() {
            log::warn!("plugins: settings ensure_scanned failed: {err:#}");
        }
        self.plugins.list(&bound_plugin_scope())
    }

    /// 设置页插件列表 + 视图：同一次 settings 环境绑定内完成扫描与技能摘要，
    /// 避免 `plugin_list` 与 `plugin_views` 各物化一次用户环境。
    pub fn plugin_list_views(&self) -> Vec<crate::plugins::registry::PluginView> {
        let (env, _user_env) = match self.settings_user_env() {
            Ok(bound) => bound,
            Err(err) => {
                log::warn!("plugins: list skipped, cannot bind settings user env: {err:#}");
                return Vec::new();
            }
        };
        if let Err(err) = self.plugins.scan_bound() {
            log::warn!("plugins: settings ensure_scanned failed: {err:#}");
        }
        let mut records = self.plugins.list(&bound_plugin_scope());
        if self.is_admin_session() {
            if let Err(err) = self.plugins.ensure_server_scanned() {
                log::warn!("plugins: server scope scan failed: {err:#}");
            }
            records.extend(self.plugins.list_server());
        }
        self.plugin_views_in_env(&records, env.as_ref())
    }

    /// 用插件记录构造前端视图（叠加 MCP degraded 状态）。
    ///
    /// 桌面端命令层与 server HTTP 层共用这一份，避免两端状态映射漂移。
    /// 记录来自 `plugin_enable` / `plugin_disable` 的返回值——返回后再
    /// `plugins.get(&self.plugin_scope(), ..)` 会因环境 guard 已 drop 而取不到。
    pub fn plugin_view(
        &self,
        plugin_id: &str,
        record: &crate::plugins::registry::PluginRecord,
    ) -> crate::plugins::registry::PluginView {
        let skills = match self.bind_plugin_user_env() {
            Ok((env, _guard)) => {
                crate::plugins::registry::plugin_skill_views(record, env.as_ref())
            }
            Err(err) => {
                log::warn!("plugins: load skill views for {plugin_id} failed: {err:#}");
                Vec::new()
            }
        };
        crate::plugins::registry::PluginView::from_record_with_skills(
            record,
            self.mcp_sessions.is_degraded(plugin_id),
            skills,
        )
    }

    /// 批量构造插件视图：设置页列表与 `plugin_list` 同源，优先走宿主 settings 环境，
    /// 避免无会话绑定时落到 `user_ctx` 沙箱环境；失败才回退插件用户环境。
    pub fn plugin_views(
        &self,
        records: &[crate::plugins::registry::PluginRecord],
    ) -> Vec<crate::plugins::registry::PluginView> {
        if records.is_empty() {
            return Vec::new();
        }
        let bound = match self.settings_user_env() {
            Ok((env, guard)) => Ok((env, Some(guard))),
            Err(err) => {
                log::warn!("plugins: settings env unavailable for batch skill views: {err:#}");
                self.bind_plugin_user_env()
            }
        };
        let env = match &bound {
            Ok((env, _guard)) => env.as_ref(),
            Err(err) => {
                log::warn!("plugins: batch skill views skipped, cannot bind env: {err:#}");
                return Vec::new();
            }
        };
        self.plugin_views_in_env(records, env)
    }

    fn plugin_views_in_env(
        &self,
        records: &[crate::plugins::registry::PluginRecord],
        env: &dyn crate::env::Environment,
    ) -> Vec<crate::plugins::registry::PluginView> {
        records
            .iter()
            .map(|r| {
                let skills = crate::plugins::registry::plugin_skill_views(r, env);
                crate::plugins::registry::PluginView::from_record_with_skills(
                    r,
                    self.mcp_sessions.is_degraded(&r.id),
                    skills,
                )
            })
            .collect()
    }

    /// 探测本机外部插件来源（Claude Code / Codex），供「导入」入口列出可导入项。
    pub fn plugin_probe_external(
        &self,
    ) -> anyhow::Result<crate::plugins::external_probe::ExternalPluginsProbeResult> {
        let (env, _user_env) = self.bind_plugin_user_env()?;
        crate::plugins::external_probe::probe_external_plugin_sources(&env)
    }

    /// 按来源 id 导入外部插件（转原生格式并装配）。
    pub fn plugin_import_external(
        &self,
        source_id: &str,
    ) -> anyhow::Result<crate::plugins::importer::ImportReport> {
        let (env, _user_env) = self.bind_plugin_user_env()?;
        let report = crate::plugins::external_probe::import_external_plugin(source_id, &env)?;
        self.plugins.scan_bound()?;
        self.apply_plugins(Some(&env));
        Ok(report)
    }

    /// Persist LLM keys for headless automation (webhook / cron / IM).
    pub fn remember_automation_llm_creds(&self, creds: &PlatformLoginCredentials) {
        if !crate::platform_auth::credentials_have_llm_keys(creds) {
            return;
        }
        *self.automation_llm_creds.write() = Some(creds.clone());
        log::debug!("automation: cached LLM credentials for headless runs");
    }

    /// Browser OAuth session reused by webhook/cron (pointer-server).
    pub fn set_automation_web_session(&self, auth: Option<WebSessionAuth>) {
        if let Some(ref session) = auth {
            self.remember_automation_llm_creds(&session.creds);
        }
        *self.automation_web_session.write() = auth;
    }

    pub fn automation_web_session_auth(&self) -> Option<WebSessionAuth> {
        self.automation_web_session.read().clone()
    }

    /// Auth + creds for headless runs: live browser session, else cached LLM keys.
    ///
    /// Standalone local login stores empty platform creds (LLM keys live in
    /// settings); still return that session so cron / idle push get `web_session`.
    pub fn automation_execution_auth(&self) -> Option<WebSessionAuth> {
        if let Some(live) = self.automation_web_session.read().clone() {
            if crate::platform_auth::credentials_have_llm_keys(&live.creds) {
                return Some(live);
            }
            if live.kind == crate::web_request_auth::WebSessionAuthKind::Local {
                return Some(live);
            }
        }
        let creds = self.automation_llm_creds.read().clone()?;
        if !crate::platform_auth::credentials_have_llm_keys(&creds) {
            return None;
        }
        Some(WebSessionAuth {
            kind: crate::web_request_auth::WebSessionAuthKind::Platform,
            auth: self.platform_auth.clone(),
            creds,
        })
    }

    pub fn touch_activity(&self) {
        *self.last_activity_at.lock() = Instant::now();
    }

    pub fn idle_duration(&self) -> std::time::Duration {
        self.last_activity_at.lock().elapsed()
    }

    pub fn start_background_tasks(self: &Arc<Self>) {
        crate::skills::curator::start_background_loop(self.clone());
        crate::skills::org_sync::start_background_sync(self.clone());
        crate::connectors::sync::start_background_sync(self.clone());
    }

    /// Build a [`crate::dispatcher::RunDispatcher`] backed by this state.
    /// Hosts (Tauri / server) construct one dispatcher after wrapping
    /// `AppState` in `Arc` and share it across all trigger sources. The
    /// dispatcher reuses this `AppState` (and its `run_chat` entry), so the
    /// existing execution path is unchanged. Built-in lifecycle hooks
    /// (structured logging) are pre-registered.
    pub fn build_dispatcher(self: &Arc<Self>) -> crate::dispatcher::RunDispatcher {
        self.build_dispatcher_with_extra_finished_hooks(Vec::new())
    }

    /// Like [`Self::build_dispatcher`], but lets the host register extra
    /// [`OnRunFinishedHook`]s after the built-in lifecycle hooks. Used by the
    /// Run → IM outbound bus: the host builds the `ChannelGateway` first,
    /// wraps `ImDeliverHook` around it, and passes it here so the dispatcher
    /// fires it on every terminal run. Re-registering the same `override_key`
    /// replaces the prior hook (registry semantics), so hosts may safely call
    /// this with a fresh vec on every rebuild.
    ///
    /// The dispatcher shares this state's [`crate::dispatcher::HookRegistry`]
    /// (`Arc`, no deep copy): hooks registered later — plugin `SessionStart` /
    /// `SessionEnd` after an enable — must reach the live dispatcher.
    pub fn build_dispatcher_with_extra_finished_hooks(
        self: &Arc<Self>,
        extra: Vec<Arc<dyn crate::dispatcher::OnRunFinishedHook>>,
    ) -> crate::dispatcher::RunDispatcher {
        if let Err(e) = self.session_index.runs_reconcile_interrupted() {
            log::warn!("dispatcher: reconcile interrupted runs failed: {e:#}");
        }
        let hooks = self.hooks.clone();
        for hook in extra {
            hooks.register_on_run_finished(hook);
        }
        let max = self.resolve_max_concurrent_runs();
        let dispatcher = crate::dispatcher::RunDispatcher::with_hooks_and_max_concurrent(
            self.clone(),
            hooks,
            max,
        );
        // Live process: free ghost lane holders / cancel orphan queued rows.
        // (DB queued/running from a prior process were already cleared by
        // `runs_reconcile_interrupted` above.)
        dispatcher.reconcile_lane_occupancy();
        dispatcher.spawn_reconcile_loop();
        crate::chat_service::idle_job_push::install(&dispatcher);
        dispatcher
    }

    /// Global dispatcher concurrency cap from merged user settings.
    pub fn resolve_max_concurrent_runs(&self) -> usize {
        crate::dispatcher::resolve_max_concurrent_runs(&self.effective_settings())
    }

    pub fn sync_dispatcher_concurrency(&self, dispatcher: &crate::dispatcher::RunDispatcher) {
        dispatcher.set_max_concurrent(self.resolve_max_concurrent_runs());
    }

    pub fn load_user_settings(&self) -> UserSettings {
        self.load_user_settings_for(self.runtime_settings_user_id().as_deref())
    }

    /// 显式归属用户的设置（`None` = 没有归属，返回默认值 + 共享设置）。
    ///
    /// 入口层（Tauri 命令 / 服务端 handler）解析出操作者后走这里，库内部不再猜身份。
    pub fn load_user_settings_for(&self, uid: Option<&str>) -> UserSettings {
        let Some(uid) = uid.map(str::trim).filter(|uid| !uid.is_empty()) else {
            log::info!("user-settings: no owner, using defaults");
            let mut user = UserSettings::default();
            let share = storage::load_share_settings();
            crate::share_settings::apply_share_onto_user(&mut user, &share);
            return user;
        };
        let uid = uid.to_string();
        // 平台副本判据的原料：这份 AppState 自己的平台层 + 全局注册表 + 目录缓存。
        // 生产里三者一致；显式传进来也让测试不会读到别的用例注册的平台配置。
        let platform_ids = {
            let platform = self.platform_config.read();
            storage::platform_known_provider_ids_from(&platform.providers)
        };
        // 旧 share 曾把服务商 / 当前模型当共享字段：并入用户层后清空（幂等，marker 短路）。
        // 与平台同 id 的是平台数据的老快照 —— 丢弃，只并入真正的自建服务商。
        storage::migrate_legacy_share_ownership_with(&uid, &platform_ids);
        // 存量清理：上一版迁移把平台副本搬进了用户层，这里按同一判据删掉。
        storage::purge_platform_provider_copies_with(&uid, &platform_ids);
        let mut user = storage::load_user_settings_for(&uid).unwrap_or_else(|err| {
            log::warn!("user-settings: load {uid} failed: {err:#}");
            UserSettings::default()
        });
        let share = storage::ensure_share_settings_seeded_from(&user);
        // share 只管组织策略：文件存在即视为组织已建立。服务商不再由 share 覆盖，
        // 所以「空 share 把 activeProviderId / model 清空」这个老问题不存在了。
        if storage::share_settings_seeded() {
            crate::share_settings::apply_share_onto_user(&mut user, &share);
        }
        storage::apply_user_runtime_overlay(&mut user, &uid);
        // Parallel caps live in share; prefer share over legacy per-user runtime.
        if share.max_parallel_tool_calls.is_some() {
            user.max_parallel_tool_calls = share.max_parallel_tool_calls;
        }
        if share.max_parallel_sub_agents.is_some() {
            user.max_parallel_sub_agents = share.max_parallel_sub_agents;
        }
        user
    }

    /// 用户级运行时设置（终端环境 / 并行上限）的归属用户。
    ///
    /// 只认**有明确归属**的来源，按优先级：
    ///
    /// 1. 会话身份（`current_identity`：工具上下文 → 同步紧作用域 → 回合快照）；
    /// 2. **请求作用域**的平台身份（Web 请求由 `web_request_auth::run_scoped` 挂上）。
    ///
    /// 两者都没有时返回 `None`：库内部**不再**回落「本地操作者」。桌面端单用户
    /// 身份由入口层显式赋值（`SessionUserIdGuard`），调用方必须显式处理 `None`
    /// （fail-closed），不要在这里猜。
    pub fn runtime_settings_user_id(&self) -> Option<String> {
        if let Some(uid) = crate::session_user_env::current_identity() {
            return Some(uid);
        }
        // 请求作用域里的 auth 是「这一个 HTTP 请求的调用者」，不是进程级登录态。
        if crate::web_request_auth::try_scoped_auth().is_some() {
            return crate::platform_auth::owner_user_id(self.active_platform_auth().as_ref());
        }
        None
    }

    /// Resolved UI locale from `UserSettings.ui_locale` (same rules as frontend `resolveUiLocale`).
    pub fn ui_locale(&self) -> crate::i18n::UiLocale {
        crate::i18n::resolve_ui_locale(&self.load_user_settings().ui_locale)
    }

    /// Per-agent skill overrides for automated runs (IM, cron, webhook) and UI
    /// requests that omit an explicit override map.
    pub fn default_run_agent_skill_state(&self) -> crate::models::AgentSkillState {
        self.load_user_settings().agent_skill_state
    }

    pub fn active_platform_auth(&self) -> Arc<crate::platform_auth::PlatformAuthManager> {
        crate::web_request_auth::scoped_auth(&self.platform_auth)
    }

    /// 当前请求视角是否平台管理员——只认控制面签发的会话票。
    ///
    /// 平台连接 / 分享这类平台面用它。本机特权面（特权设置分区、调试面板、
    /// 会话可见范围）用 [`Self::is_local_admin_session`]。
    pub fn is_platform_admin_session(&self) -> bool {
        crate::platform_auth::is_platform_admin_session(
            self.active_platform_auth().is_platform_admin(),
        )
    }

    /// 当前请求视角是否本地管理员——桌面壳恒真，或名单命中，或 standalone 运维会话。
    ///
    /// 规则本体在 [`crate::platform_auth::is_local_admin_session`]，这里只把入口形态、
    /// 部署模式、会话用户 id 三个输入凑齐。
    pub fn is_local_admin_session(&self) -> bool {
        let auth = self.active_platform_auth();
        let session_user_id = auth.platform_user_id();
        crate::platform_auth::is_local_admin_session(
            &crate::server_config::admin_accounts(),
            crate::deployment_mode::is_standalone(),
            session_user_id.as_deref(),
            self.entry,
        )
    }

    /// 当前请求视角是否管理员——[`crate::platform_auth::is_admin_session`] 的唯一装配点。
    ///
    /// 会话列表可见范围（server / 桌面端 `platform_list_scope`）、平台设置与调试
    /// 设置写入（[`Self::update_platform_settings`] /
    /// [`Self::update_debug_session_settings`]）全部调用它。判定规则本身只有一处，
    /// 这里只负责把会话票、部署模式、会话用户 id 三个输入凑齐。
    pub fn is_admin_session(&self) -> bool {
        self.is_platform_admin_session() || self.is_local_admin_session()
    }

    pub fn save_user_settings(&self, user: &UserSettings) -> anyhow::Result<()> {
        self.save_user_settings_for(self.runtime_settings_user_id().as_deref(), user)
    }

    /// 显式归属用户的设置落盘；没有归属即报错（fail-closed，不猜 uid）。
    pub fn save_user_settings_for(
        &self,
        uid: Option<&str>,
        user: &UserSettings,
    ) -> anyhow::Result<()> {
        let uid = uid
            .map(str::trim)
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| anyhow::anyhow!("用户设置缺少当前用户"))?;
        // 平台副本判据用这份 AppState 自己的平台层（与迁移同一来源）。
        let platform_ids = {
            let platform = self.platform_config.read();
            storage::platform_known_provider_ids_from(&platform.providers)
        };
        storage::save_user_settings_for_with(uid, user, &platform_ids)
    }

    pub fn effective_settings(&self) -> crate::models::ModelSettings {
        self.effective_settings_for(self.runtime_settings_user_id().as_deref())
    }

    /// 带上指定用户运行时覆盖（`terminalEnvOverrides` / 并行上限）的有效设置。
    ///
    /// 消费侧（终端环境注入、并行上限）可能跑在阻塞线程池 / 后台任务里，
    /// `current_session_user_id()` 的 thread-local 在那里是空的，所以身份必须由
    /// 调用方从会话上下文显式传入——不要在这里做身份解析，后台线程会回落到
    /// 进程级 auth，等于跨用户取值。`uid = None` 与 [`Self::effective_settings`]
    /// 完全一致。
    pub fn effective_settings_for(&self, uid: Option<&str>) -> crate::models::ModelSettings {
        // 必须用传入的 uid 取用户设置。早先这里从 `effective_settings()`（thread-local
        // 身份）起手、只用 uid 叠运行时覆盖——调用点显式给了 uid，读到的却是
        // 当前线程的身份（拿不到就是默认值，`maxToolRounds` 变 5000）。
        let user = self.load_user_settings_for(uid);
        let platform = self.platform_config.read().clone();
        let mut settings =
            finalize_merged_settings(crate::models::merge_user_platform(&user, &platform));
        if let Some(creds) = crate::web_request_auth::scoped_login_creds() {
            crate::platform_config::apply_login_credentials_to_model_settings(
                &mut settings,
                &creds,
            );
        }
        if let Some(uid) = uid.map(str::trim).filter(|uid| !uid.is_empty()) {
            storage::apply_user_runtime_overlay_to_model_settings(&mut settings, uid);
        }
        settings
    }

    /// 会话级有效设置：按该会话持久化的 `session_user_id` 取用户覆盖。
    ///
    /// 会话 id → uid 走会话行（阻塞线程上同样可靠），不读 thread-local。
    pub fn effective_settings_for_session(
        &self,
        conversation_id: &str,
    ) -> crate::models::ModelSettings {
        let uid = self
            .session_index
            .session_user_id(conversation_id)
            .ok()
            .map(|uid| uid.trim().to_string())
            .filter(|uid| !uid.is_empty());
        self.effective_settings_for(uid.as_deref())
    }

    pub fn effective_settings_view(&self) -> EffectiveSettingsView {
        self.effective_settings_view_for(self.runtime_settings_user_id().as_deref())
    }

    /// 显式归属用户的设置视图（`None` = 无归属，只返回全局 + 共享设置）。
    pub fn effective_settings_view_for(&self, uid: Option<&str>) -> EffectiveSettingsView {
        let mut user = self.load_user_settings_for(uid);
        let platform = self.platform_config.read().clone();
        // `merged` 必须和 `user` 用同一个显式 uid；走 `effective_settings()`
        // 会在后台线程退回 thread-local 身份，读成默认值。
        let merged = self.effective_settings_for(uid);
        // 运行时设置按用户覆盖：读取和保存同源。uid 由调用方显式给出，
        // 后台线程 / 桌面命令线程上不再靠 thread-local 或进程级登录态猜。
        if let Some(uid) = uid.map(str::trim).filter(|uid| !uid.is_empty()) {
            storage::apply_user_runtime_overlay(&mut user, uid);
        }
        // 两个身份各自独立：平台管理员只认会话票，本地管理员看入口 / 名单 /
        // standalone 运维会话。`can_edit_platform` 是写入闸门，取两者之或。
        let is_platform_admin = self.is_platform_admin_session();
        let is_local_admin = self.is_local_admin_session();
        EffectiveSettingsView {
            user,
            platform,
            merged,
            can_edit_platform: is_platform_admin || is_local_admin,
            is_platform_admin,
            is_local_admin,
        }
    }

    pub fn update_platform_settings(
        &self,
        patch: PlatformSettings,
    ) -> anyhow::Result<EffectiveSettingsView> {
        if !self.is_admin_session() {
            anyhow::bail!("only platform admins may edit platform settings");
        }
        // Platform settings are in-memory only: providers (runtime keys) and
        // media_oss. User-owned fields live in user_settings.json.
        let mut platform = self.platform_config.write();
        if !patch.providers.is_empty() {
            platform.providers = patch.providers;
        }
        if !patch.media_oss.bucket.trim().is_empty() {
            platform.media_oss = patch.media_oss;
        }
        drop(platform);
        Ok(self.effective_settings_view())
    }

    pub fn update_debug_session_settings(
        &self,
        mut incoming: DebugSessionSettings,
    ) -> anyhow::Result<EffectiveSettingsView> {
        if !self.is_admin_session() {
            anyhow::bail!("only platform admins may edit debug session settings");
        }
        let active_provider_id = incoming.active_provider_id.trim().to_string();
        if active_provider_id.is_empty() {
            anyhow::bail!("active provider id is required");
        }
        let model = incoming.model.trim().to_string();
        if model.is_empty() {
            anyhow::bail!("active model is required");
        }
        let active_provider = incoming
            .providers
            .iter()
            .find(|provider| provider.id == active_provider_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "active provider '{}' is not present in debug providers",
                    active_provider_id
                )
            })?;
        if !active_provider
            .models
            .iter()
            .any(|candidate| candidate == &model)
        {
            anyhow::bail!(
                "active model '{}' is not configured for provider '{}'",
                model,
                active_provider_id
            );
        }
        incoming.active_provider_id = active_provider_id;
        incoming.model = model;

        // 会话级调试（DebugSessionSettings 契约：must never be persisted）。
        // 只更新 platform 内存 providers（临时调试），不写 user_settings.json，
        // 避免调试 provider 覆盖用户/平台默认配置。
        let mut platform = self.platform_config.write();
        let existing_keys: HashMap<String, String> = platform
            .providers
            .iter()
            .map(|provider| (provider.id.clone(), provider.api_key.clone()))
            .collect();
        for provider in &mut incoming.providers {
            if provider.api_key.trim().is_empty() || provider.api_key == "****" {
                if let Some(api_key) = existing_keys.get(provider.id.as_str()) {
                    provider.api_key = api_key.clone();
                }
            }
        }
        platform.providers = incoming.providers;
        platform.debug_session_providers = true;
        let provider_count = platform.providers.len();
        drop(platform);

        log::info!(
            "debug_session_settings: session providers updated (in-memory only) count={}",
            provider_count
        );
        Ok(self.effective_settings_view())
    }

    /// 用户配置板块统一保存入口：前端仍发完整 UserSettings 快照；后端按角色拆写：
    /// - 管理员：共享字段 → `share_settings.json`；个人 + 特权 → 本人 user 文件；
    ///   `terminalEnvOverrides` → 本人 `runtime.json`（并行上限改走 share）。
    ///   经 [`Self::update_user_settings_from_json`] 进来时，共享层**和**个人层都按
    ///   payload 的字段存在性合并：没出现的键保留旧值，显式空值才清空。
    /// - 非管理员：只接受个人字段；共享 / 特权从现有值保留，禁止写穿。
    ///
    /// 另保留原有保护：Web 脱敏回传、apiKey 空/"****" 回填、source=platform 不落盘。
    pub fn update_user_settings(
        &self,
        incoming: UserSettings,
    ) -> anyhow::Result<EffectiveSettingsView> {
        self.update_user_settings_for(self.runtime_settings_user_id().as_deref(), incoming)
    }

    /// JSON 入口（Web `PUT /api/user-settings`）：额外带上请求体的**字段存在性**。
    ///
    /// 管理员保存共享层时必须区分「这次没提供该键」与「显式清空」：反序列化后的
    /// `UserSettings` 里，payload 没出现的字段都是默认值，两者无法区分。历史缺陷：
    /// `PUT {"theme":"dark"}` 用默认值全量覆盖了 `share_settings.json`，org 层
    /// provider / 密钥被清空，所有用户立刻「尚未配置 API Key」。
    pub fn update_user_settings_from_json(
        &self,
        payload: &serde_json::Value,
    ) -> anyhow::Result<EffectiveSettingsView> {
        let incoming: UserSettings = serde_json::from_value(payload.clone())
            .map_err(|err| anyhow::anyhow!("invalid user settings payload: {err}"))?;
        let keys: HashSet<String> = payload
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        self.update_user_settings_for_payload(
            self.runtime_settings_user_id().as_deref(),
            incoming,
            Some(&keys),
        )
    }

    /// 显式归属用户的设置写入。`uid = None` 时读回全局默认值、写入直接报错。
    pub fn update_user_settings_for(
        &self,
        uid: Option<&str>,
        incoming: UserSettings,
    ) -> anyhow::Result<EffectiveSettingsView> {
        self.update_user_settings_for_payload(uid, incoming, None)
    }

    /// `payload_keys`：
    /// - `Some(keys)`：管理员共享层按**字段存在性**合并（payload 出现的键才替换）。
    /// - `None`：调用方给的是完整快照（桌面端 / 测试），沿用整段覆盖。
    pub fn update_user_settings_for_payload(
        &self,
        uid: Option<&str>,
        mut incoming: UserSettings,
        payload_keys: Option<&HashSet<String>>,
    ) -> anyhow::Result<EffectiveSettingsView> {
        let uid = uid.map(str::trim).filter(|uid| !uid.is_empty());
        // 「提供了该键」：完整快照入口（`payload_keys == None`）所有字段都算提供。
        let provided = |key: &str| match payload_keys {
            Some(keys) => keys.contains(key),
            None => true,
        };
        if incoming.theme.trim().is_empty() && provided("theme") {
            incoming.theme = "system".into();
        }
        // 未提供 `uiLocale` 是「这次没说」，不是「给了空值」：保留现值，也不告警。
        if provided("uiLocale") {
            if incoming.ui_locale.trim().is_empty() {
                log::warn!("i18n: uiLocale empty on save; falling back to system");
                incoming.ui_locale = "system".into();
            } else {
                let normalized =
                    crate::i18n::normalize_ui_locale_preference(&incoming.ui_locale).to_string();
                if normalized != incoming.ui_locale.trim() {
                    incoming.ui_locale = normalized;
                }
            }
        }
        let existing = self.load_user_settings_for(uid);
        let is_admin = self.is_admin_session();
        let response_was_redacted = crate::web_request_auth::scoped_auth_kind().is_some();
        if response_was_redacted && !is_admin {
            crate::models::preserve_platform_debug_settings_in_user(&mut incoming, &existing);
        }

        let mut key_pool: HashMap<String, String> = existing
            .providers
            .iter()
            .map(|p| (p.id.clone(), p.api_key.clone()))
            .collect();
        for p in &self.platform_config.read().providers {
            key_pool
                .entry(p.id.clone())
                .or_insert_with(|| p.api_key.clone());
        }
        for provider in &mut incoming.providers {
            if provider.api_key.trim().is_empty() || provider.api_key.trim() == "****" {
                if let Some(key) = key_pool.get(&provider.id) {
                    provider.api_key = key.clone();
                }
            }
        }
        incoming
            .providers
            .retain(|p| p.source.as_deref() != Some("platform"));

        // Build the disk-bound user slice from role rules.
        // 个人字段同样按 payload 的**键存在性**合并：只发 `{"theme":...}` 时
        // `uiLocale` / `enabledSkillIds` / `agentSkillState` / `globalMcpServers`
        // 保留现值，显式 `[]` / `null` / `""` 才清空（字段清单只有 `copy_personal_fields` 一份）。
        let mut to_user = existing.clone();
        match payload_keys {
            Some(keys) => {
                let personal =
                    crate::share_settings::merge_personal_slice(&existing, &incoming, keys);
                crate::share_settings::copy_personal_fields(&personal, &mut to_user);
            }
            None => crate::share_settings::copy_personal_fields(&incoming, &mut to_user),
        }
        // 服务商属于用户层（平台副本已剔除）：payload 带了就替换，没带就保留现值。
        if provided("providers") {
            to_user.providers = incoming.providers.clone();
        }
        if is_admin {
            crate::share_settings::copy_privileged_fields(&incoming, &mut to_user);
            // 共享层：JSON 入口按字段存在性合并；完整快照入口整段覆盖。
            let share = match payload_keys {
                Some(keys) => crate::share_settings::merge_share_slice(
                    &storage::load_share_settings(),
                    &incoming,
                    keys,
                ),
                None => crate::share_settings::extract_share_slice(&incoming),
            };
            if let Err(err) = storage::save_share_settings(&share) {
                log::error!("share-settings: save failed: {err:#}");
                return Err(err);
            }
            log::info!(
                "share-settings: admin saved providers={} model={}",
                share.providers.len(),
                share.model
            );
        } else {
            // Non-admin cannot change privileged or share fields.
            crate::share_settings::copy_privileged_fields(&existing, &mut to_user);
            log::info!("user-settings: non-admin save kept share/privileged from server");
        }

        // terminalEnvOverrides stay per-user privileged in runtime.json.
        // Parallel caps moved to share_settings (admin write above).
        let overlay = crate::models::UserRuntimeOverlay {
            terminal_env_overrides: Some(to_user.terminal_env_overrides.clone()),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
        };
        match uid {
            Some(uid) => {
                if let Err(err) = storage::save_user_runtime_overlay(uid, &overlay) {
                    log::warn!("user-settings: save overlay for {uid} failed: {err:#}");
                }
            }
            None => log::warn!(
                "user-settings: no owner user id for runtime settings; \
                 terminal env not persisted"
            ),
        }
        // 技能启用集合的差集：保存后按需下载企业包（停用只改启用集合，不删本地包）。
        let enabled_before = crate::skills::org_sync::union_enabled_skill_ids(&existing);
        let enabled_after = crate::skills::org_sync::union_enabled_skill_ids(&to_user);
        self.save_user_settings_for(uid, &to_user)?;
        self.schedule_org_skill_reconcile(uid, &enabled_before, &enabled_after);
        Ok(self.effective_settings_view_for(uid))
    }

    /// 技能启用集合变化后：按需下载 / 刷新注册表（best-effort，不阻塞设置保存）。
    ///
    /// 启用 → 从目录缓存取元数据，缓存里已有该包就直接物化到用户树、不重新下载；
    /// 禁用 → 只改启用集合，**不删本地包**（重新启用直接复用缓存）。
    /// 只有**目录缓存里有的包**才处理：随包系统技能与员工自建技能会被滤掉，
    /// 保存设置不会为它们起线程。
    fn schedule_org_skill_reconcile(
        &self,
        uid: Option<&str>,
        before: &HashSet<String>,
        after: &HashSet<String>,
    ) {
        use crate::skills::org_sync::{enable_package, PackageKind};

        let Some(uid) = uid.map(str::trim).filter(|uid| !uid.is_empty()) else {
            return;
        };
        let platform = crate::skills::org_sync::platform_skill_ids();
        let added: Vec<String> = after
            .difference(before)
            .filter(|key| platform.contains(*key))
            .cloned()
            .collect();
        let removed: Vec<String> = before
            .difference(after)
            .filter(|key| platform.contains(*key))
            .cloned()
            .collect();
        if added.is_empty() && removed.is_empty() {
            return;
        }
        // Web platform 的登录态在请求作用域里（task-local），全局 `platform_auth`
        // 在 web 请求线程里是未登录状态；必须取当前作用域的 auth 再带进下载线程。
        let auth = self.active_platform_auth();
        let skills = self.skills_for(uid);
        let uid = uid.to_string();
        // 设置保存是同步命令（桌面端不一定在 tokio 上下文里），这里用一条短命线程跑
        // 下载：不阻塞 UI，也不依赖调用线程有没有运行时。
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    log::warn!("org skills: build runtime for reconcile failed: {err:#}");
                    return;
                }
            };
            runtime.block_on(async move {
                // 停用不删包：只要启用集合变了（含仅停用）就重扫注册表，让注入立即生效。
                let mut changed = !removed.is_empty();
                for key in &added {
                    match enable_package(auth.as_ref(), PackageKind::Skill, key, &uid).await {
                        Ok(report) => {
                            // 命中缓存（unchanged）也要重扫：包在、注册表里还没有它。
                            changed |=
                                !report.installed.is_empty() || !report.unchanged.is_empty();
                            log::info!(
                                "org skills: enable {key} installed={} unchanged={} failed={:?}",
                                report.installed.len(),
                                report.unchanged.len(),
                                report.failed
                            );
                        }
                        Err(err) => log::warn!("org skills: enable {key} failed: {err:#}"),
                    }
                }
                if !changed {
                    return;
                }
                // 包落盘 / 复用缓存后重扫注册表，让「启用即注入、禁用即不注入」立即生效。
                // 这条线程没有回合身份，必须按 uid 显式重载（`reload_meta` 会读到空启用集合）。
                match crate::env::SessionEnv::open_local(&uid, "org-skill-enable") {
                    Ok(session) => {
                        let env = session.environment();
                        let _guard = crate::env::EnvironmentGuard::enter(session);
                        if let Err(err) = skills.reload_meta_for(&uid, env.as_ref()) {
                            log::warn!("org skills: reload after enable failed: {err:#}");
                        }
                    }
                    Err(err) => log::warn!("org skills: bind env after enable failed: {err:#}"),
                }
            });
        });
    }

    pub fn apply_login_credentials(&self, creds: &PlatformLoginCredentials) {
        self.remember_automation_llm_creds(creds);
        let mut platform = self.platform_config.write();
        // 平台服务商模板创建/更新（客户端不再内置任何平台服务商）。
        apply_login_platform_providers(&mut platform.providers, &creds.platform_providers);
        if !creds.model_catalog.is_empty() {
            platform.model_catalog = creds.model_catalog.clone();
        }
        if !creds.tier_defaults.is_null() {
            platform.tier_defaults = creds.tier_defaults.clone();
        }
        if !creds.model_catalog.is_empty() || !creds.platform_providers.is_empty() {
            if let Err(err) = storage::save_platform_model_catalog_cache_full(
                &creds.model_catalog,
                &creds.platform_providers,
                &creds.tier_defaults,
                creds.model_catalog_hash.as_deref(),
            ) {
                log::warn!("platform_config: failed to cache platform model catalog: {err:#}");
            }
        }
        apply_login_llm_provider_api_keys(&mut platform.providers, &creds.provider_api_keys);
        apply_login_llm_credentials(
            &mut platform.providers,
            creds.api_key.as_deref(),
            creds.llm_provider.as_deref(),
        );
        if let Some(media) = creds.media_oss.as_ref() {
            apply_login_media_oss(&mut platform.media_oss, Some(media));
        }
    }

    pub fn cancel(&self, conversation_id: &str) {
        self.cancel_with_options(conversation_id, true);
    }

    /// Cancel the active lead turn (and related waits).
    /// When `cancel_background_jobs` is false, JobSupervisor jobs keep running
    /// (Codex-style: new message / end-wait ends sync only). Hard stop uses true.
    pub fn cancel_with_options(&self, conversation_id: &str, cancel_background_jobs: bool) {
        let base = crate::channel_outbound::im_base_conversation_id(conversation_id);
        let cancel_keys: Vec<String> = {
            let guard = self.cancels.lock();
            guard
                .keys()
                .filter(|k| {
                    k.as_str() == conversation_id
                        || crate::channel_outbound::im_base_conversation_id(k) == base
                })
                .cloned()
                .collect()
        };
        for key in &cancel_keys {
            if let Some(token) = self.cancels.lock().get(key) {
                token.cancel();
            }
            if cancel_background_jobs {
                let _ = self.abort_terminal_command(key, None);
            }
        }
        if cancel_keys.is_empty() {
            if let Some(token) = self.cancels.lock().get(conversation_id) {
                token.cancel();
            }
            if cancel_background_jobs {
                let _ = self.abort_terminal_command(conversation_id, None);
            }
        }

        // 三张等待表都按会话作用域存放：这里只摘掉本次取消那一格。
        for tx in take_scope_waiters(&mut self.approvals.lock(), conversation_id) {
            let _ = tx.send(false);
        }

        // IM 注册表是另一份记录（base 会话 → pending），跟着一起清；waiters 本身
        // 已经在上面的作用域里，这里不需要再按 id 逐个摘。
        let _ = self.im_ask_user.clear_matching(conversation_id);
        for tx in take_scope_waiters(&mut self.ask_user_pending.lock(), conversation_id) {
            drop(tx);
        }

        if let Some(tx) = self.monitor_picks.lock().remove(&wait_scope(conversation_id)) {
            let _ = tx.send(Err(crate::i18n::generation_stopped_msg()));
        }
        let pending_inputs = {
            let mut pending = self.terminal_input_pending.lock();
            let keys: Vec<_> = pending
                .keys()
                .filter(|key| {
                    key.scope.conversation_id == conversation_id
                        || crate::channel_outbound::im_base_conversation_id(
                            &key.scope.conversation_id,
                        ) == base
                })
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| pending.remove(&key))
                .collect::<Vec<_>>()
        };
        for tx in pending_inputs {
            let _ = tx.send(crate::tools::terminal::TerminalInputResolution::Cancelled);
        }

        if cancel_background_jobs {
            let outcome = self.jobs.cancel_conversation(conversation_id);
            if !outcome.cancelled.is_empty() {
                log::info!(
                    "app_state: cancel fan-out background jobs conversation_id={conversation_id} count={}",
                    outcome.cancelled.len()
                );
            }
            crate::chat_service::run_subagent_delegation::finalize_cancelled_job_hosts(
                &outcome.hosts,
            );
            // Always publish occupancy (often 0 after cancel_ids finishes jobs)
            // so the composer「后台任务」bar and host「后台执行中」reconcile even
            // when the lead stream is already gone (hard-stop / abort timeout).
            crate::chat_service::run_subagent_delegation::publish_background_jobs(
                conversation_id,
                &self.jobs,
            );
        } else {
            log::info!(
                "app_state: soft cancel conversation_id={conversation_id} (background jobs kept)"
            );
        }
    }

    /// Cancel one or more background jobs without stopping the lead turn.
    /// `job_ids` omit/empty = every background job in this conversation.
    /// Host/UI path: runs as the lead, so it sees every job.
    pub fn cancel_background_jobs(
        &self,
        conversation_id: &str,
        job_ids: Option<&[String]>,
    ) -> Vec<String> {
        let outcome = self.jobs.cancel_ids(
            conversation_id,
            job_ids,
            crate::chat_service::job_supervisor::JobCaller::Lead,
        );
        let cancelled = outcome.cancelled.clone();
        if !outcome.denied.is_empty() {
            log::warn!(
                "app_state: cancel_background_jobs ignored foreign ids conversation_id={conversation_id} denied={:?}",
                outcome.denied
            );
        }
        if !cancelled.is_empty() {
            log::info!(
                "app_state: cancel_background_jobs conversation_id={conversation_id} count={} ids={cancelled:?}",
                cancelled.len()
            );
            crate::chat_service::run_subagent_delegation::finalize_cancelled_job_hosts(
                &outcome.hosts,
            );
            crate::chat_service::run_subagent_delegation::publish_background_jobs(
                conversation_id,
                &self.jobs,
            );
        }
        cancelled
    }

    /// Resolve a pending IM `ask_user` from free-text. Returns:
    /// - `Ok(true)` resolved
    /// - `Ok(false)` no pending
    /// - `Err(hint)` pending but text could not be parsed (still waiting)
    pub fn try_resolve_im_ask_user(
        &self,
        base_conversation_id: &str,
        user_text: &str,
    ) -> Result<bool, String> {
        let Some(pending) = self.im_ask_user.peek(base_conversation_id) else {
            return Ok(false);
        };
        let selected = crate::im_ask_user::parse_im_ask_user_reply(&pending.args, user_text)?;
        let Some(pending) = self.im_ask_user.take(base_conversation_id) else {
            return Ok(false);
        };
        if self.submit_ask_user(
            base_conversation_id,
            &pending.tool_call_id,
            crate::tools::ask_user::AskUserSubmission {
                selected,
                files: Vec::new(),
            },
        ) {
            log::info!(
                "im_ask_user: resolved base_conv={base_conversation_id} tool={}",
                pending.tool_call_id
            );
            Ok(true)
        } else {
            log::warn!(
                "im_ask_user: oneshot missing for tool={} base_conv={base_conversation_id}",
                pending.tool_call_id
            );
            Err("选项已过期，请重新发起提问。".into())
        }
    }

    /// Kill the subprocess for a **`terminal`** tool invocation.
    /// When `tool_call_id` is set, only that invocation is aborted; otherwise all terminals in the conversation.
    /// Does **not** cancel the LLM stream or the rest of the turn. Returns **true** if at least one run was registered.
    pub fn abort_terminal_command(
        &self,
        conversation_id: &str,
        tool_call_id: Option<&str>,
    ) -> bool {
        let runs = self.terminal_run_abort.lock();
        let mut any = false;
        let mut matched = 0usize;
        for (scope, flag) in runs.iter() {
            if scope.conversation_id == conversation_id
                && tool_call_id.is_none_or(|id| scope.tool_call_id == id)
            {
                flag.store(true, Ordering::SeqCst);
                any = true;
                matched += 1;
                log::info!("terminal: abort requested {}", scope.log_fields());
            }
        }
        // Callers can only target a terminal by (conversation, tool_call_id); the
        // per-instance agent scope is not part of that public contract. Tool call ids
        // are randomized per stream so concurrent self-forks should never collide.
        // If they somehow do, aborting one id would kill multiple instances' terminals,
        // so surface it instead of silently over-aborting.
        if tool_call_id.is_some() && matched > 1 {
            log::warn!(
                "terminal: abort by tool_call_id matched {matched} scopes conversation_id={conversation_id} tool_call_id={:?}; possible cross-instance collision",
                tool_call_id
            );
        }
        any
    }

    pub fn register_terminal_abort_flag(&self, scope: ToolExecutionScope, flag: Arc<AtomicBool>) {
        log::info!("terminal: registered abort scope {}", scope.log_fields());
        self.terminal_run_abort.lock().insert(scope, flag);
    }

    pub fn clear_terminal_abort_flag(&self, scope: &ToolExecutionScope) {
        if self.terminal_run_abort.lock().remove(scope).is_none() {
            log::warn!(
                "terminal: abort scope missing during cleanup {}",
                scope.log_fields()
            );
        }
    }

    pub fn approve_tool_call(&self, conversation_id: &str, tool_call_id: &str, approved: bool) -> bool {
        if let Some(tx) = take_scoped_waiter(&mut self.approvals.lock(), conversation_id, tool_call_id)
        {
            let _ = tx.send(approved);
            true
        } else {
            false
        }
    }

    pub fn submit_ask_user(
        &self,
        conversation_id: &str,
        tool_call_id: &str,
        submission: crate::tools::ask_user::AskUserSubmission,
    ) -> bool {
        if let Some(tx) = take_scoped_waiter(
            &mut self.ask_user_pending.lock(),
            conversation_id,
            tool_call_id,
        ) {
            let _ = tx.send(submission);
            true
        } else {
            false
        }
    }

    pub fn confirm_computer_monitor_pick(&self, conversation_id: &str) -> bool {
        if let Some(tx) = self.monitor_picks.lock().remove(&wait_scope(conversation_id)) {
            let _ = tx.send(Ok(()));
            true
        } else {
            false
        }
    }

    pub fn cancel_computer_monitor_pick(&self, conversation_id: &str) -> bool {
        if let Some(tx) = self.monitor_picks.lock().remove(&wait_scope(conversation_id)) {
            let _ = tx.send(Err("屏幕选择已取消".into()));
            true
        } else {
            false
        }
    }

    pub fn register_terminal_input_wait(
        &self,
        scope: ToolExecutionScope,
        request_id: String,
        tx: std::sync::mpsc::Sender<crate::tools::terminal::TerminalInputResolution>,
    ) {
        let key = TerminalPendingInputKey { scope, request_id };
        if self
            .terminal_input_pending
            .lock()
            .insert(key.clone(), tx)
            .is_some()
        {
            log::warn!(
                "terminal: replaced pending input request_id={} {}",
                key.request_id,
                key.scope.log_fields()
            );
        }
    }

    pub fn clear_terminal_input_wait(&self, scope: &ToolExecutionScope, request_id: &str) {
        let key = TerminalPendingInputKey {
            scope: scope.clone(),
            request_id: request_id.to_string(),
        };
        self.terminal_input_pending.lock().remove(&key);
    }

    pub fn submit_terminal_input(&self, request_id: &str, text: String) -> bool {
        let tx = remove_terminal_input_by_request_id(
            &mut self.terminal_input_pending.lock(),
            request_id,
        );
        if let Some(tx) = tx {
            let _ = tx.send(crate::tools::terminal::TerminalInputResolution::Submit(
                text,
            ));
            true
        } else {
            false
        }
    }

    pub fn dismiss_terminal_input(&self, request_id: &str) -> bool {
        let tx = remove_terminal_input_by_request_id(
            &mut self.terminal_input_pending.lock(),
            request_id,
        );
        if let Some(tx) = tx {
            let _ = tx.send(crate::tools::terminal::TerminalInputResolution::Dismiss);
            true
        } else {
            false
        }
    }

    pub fn set_main_task_board_binding(
        &self,
        conversation_id: &str,
        store_key: &str,
        anchor_message_id: &str,
    ) {
        if conversation_id.trim().is_empty()
            || store_key.trim().is_empty()
            || anchor_message_id.trim().is_empty()
        {
            log::warn!(
                "task_board_binding: invalid args conversation_id={} store_key={} anchor_message_id={}",
                conversation_id,
                store_key,
                anchor_message_id
            );
            return;
        }
        let mut map = self.task_board_anchor_by_store_key.lock();
        map.entry(conversation_id.to_string())
            .or_default()
            .insert(store_key.to_string(), anchor_message_id.to_string());
    }

    pub fn get_main_task_board_anchor(
        &self,
        conversation_id: &str,
        store_key: &str,
    ) -> Option<String> {
        self.task_board_anchor_by_store_key
            .lock()
            .get(conversation_id)
            .and_then(|m| m.get(store_key).cloned())
            .or_else(|| crate::task_board::anchor_message_id_from_main_turn_key(store_key))
    }

    pub fn clear_active_main_task_board_key(&self, conversation_id: &str) {
        if conversation_id.trim().is_empty() {
            return;
        }
        self.active_main_task_boards.lock().remove(conversation_id);
    }

    pub fn set_active_main_task_board_key(&self, conversation_id: &str, store_key: &str) {
        if conversation_id.trim().is_empty() || store_key.trim().is_empty() {
            return;
        }
        if crate::task_board::is_child_store_key(store_key) {
            log::warn!(
                "task_board_main_key: reject_child_active conversation_id={} store_key={}",
                conversation_id,
                store_key
            );
            return;
        }
        self.active_main_task_boards
            .lock()
            .insert(conversation_id.to_string(), store_key.to_string());
    }

    pub fn get_active_main_task_board_key(&self, conversation_id: &str) -> Option<String> {
        // A turn claims its board key *before* the agent writes anything into it
        // (`task_board_main_key: new_turn`). Until the first write that key
        // resolves to an empty document, and `get_task_board_snapshot` hands it
        // back verbatim — the UI then has nothing to paint, so the conversation
        // looks board-less even though earlier turns finished real boards.
        // Treat an empty board as "no board" everywhere below.
        let has_content = |k: &str| !self.task_board_store.document(k).board_is_empty();
        {
            let mut active = self.active_main_task_boards.lock();
            if let Some(k) = active.get(conversation_id).cloned() {
                if !crate::task_board::is_child_store_key(&k) && has_content(&k) {
                    return Some(k);
                }
                log::warn!(
                    "task_board_main_key: drop_invalid_active conversation_id={} store_key={} reason={}",
                    conversation_id,
                    k,
                    if crate::task_board::is_child_store_key(&k) {
                        "child_key"
                    } else {
                        "empty_board"
                    }
                );
                active.remove(conversation_id);
            }
        }
        let prefix = format!(
            "{}{}",
            conversation_id.trim(),
            crate::task_board::coordination::main_turn::MAIN_TURN_KEY_SEP
        );
        let mut keys = self.task_board_store.list_store_keys_by_prefix(&prefix);
        keys.retain(|k| !crate::task_board::is_child_store_key(k));
        if !keys.is_empty() {
            // Prefer a live board; otherwise the most recent one that actually
            // has content (keys arrive newest-first), so a placeholder key from
            // a later turn cannot shadow the finished board above it.
            let pick = keys
                .iter()
                .find(|k| {
                    let doc = self.task_board_store.document(k);
                    !doc.board_is_empty()
                        && !matches!(
                            doc.meta.status,
                            crate::task_board::MetaStatus::Completed
                                | crate::task_board::MetaStatus::Failed
                        )
                })
                .cloned()
                .or_else(|| keys.iter().find(|k| has_content(k)).cloned());
            if let Some(pick) = pick {
                self.active_main_task_boards
                    .lock()
                    .insert(conversation_id.to_string(), pick.clone());
                return Some(pick);
            }
        }
        let legacy = self.task_board_store.document(conversation_id);
        if !legacy.board_is_empty() || !legacy.meta.goal.trim().is_empty() {
            return Some(conversation_id.to_string());
        }
        None
    }
}

#[cfg(test)]
mod active_main_task_board_tests {
    use super::{
        bound_plugin_scope, insert_scoped_waiter, wait_scope, AppState, FileWriteLockManager,
        ToolExecutionScope,
    };
    use crate::models::{DebugSessionSettings, UserSettings};
    use crate::platform_auth::{PlatformSession, PlatformUserSummary};
    use crate::task_board::{
        main_turn_task_board_store_key, sub_agent_task_board_store_key, BoardDocument,
    };
    use crate::test_support::isolate_app_data_dir;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// 文件锁的路径规范化要显式 ctx（生产入口由分发点构造）。
    fn lock_ctx(dir: &std::path::Path) -> crate::session_ctx::SessionCtx {
        let session =
            crate::env::SessionEnv::open_roots("test", dir, dir, dir).expect("session");
        crate::session_ctx::SessionCtx::new(session.environment(), "test", "", dir)
    }

    fn seed_running_child_board(state: &AppState, conv: &str, turn: &str, task_id: &str) -> String {
        let parent = main_turn_task_board_store_key(conv, turn);
        let child = sub_agent_task_board_store_key(&parent, task_id);
        state
            .task_board_store
            .apply(
                &child,
                "init",
                &json!({
                    "goal": "child goal",
                    "items": [{"id": "m1", "title": "S", "status": "pending"}]
                }),
            )
            .expect("init child");
        child
    }

    /// 会话库打不开时必须构造失败：不降级临时库，也不退内存库。
    #[test]
    fn try_new_fails_when_conversation_store_unavailable() {
        let _guard = isolate_app_data_dir();
        let _unavailable = crate::conversation_store::TestStoreUnavailable::set();
        let err = match AppState::try_new() {
            Ok(_) => panic!("会话库不可用必须让构造失败"),
            Err(err) => err,
        };
        let text = format!("{err:#}");
        assert!(text.contains("会话库不可用"), "{text}");
    }

    /// 把插件主目录指向临时目录（防测试污染真实 `~/.pointer/plugins`）。
    ///
    /// 用 guard 持有临时目录、锁与恢复记录：POINTER_HOME 是进程级全局，
    /// 只设不恢复会泄漏给并行跑的技能用例（它们按 `$HOME/.pointer` 找文件）。
    ///
    /// 顺带绑定「当前用户的执行环境 + 身份」：插件目录与用户设置读写从阶段 2 起
    /// 一律 fail-closed，没有身份就没有可比对的归属。
    struct PluginsHomeGuard {
        _tmp: tempfile::TempDir,
        _home: crate::storage::TestPointerHome,
        _env: crate::env::EnvironmentGuard,
        _user: crate::session_user_env::SessionUserIdGuard,
    }

    fn isolate_plugins_home() -> PluginsHomeGuard {
        let tmp = tempfile::tempdir().expect("temp plugins home");
        // 注入 pointer home：不再改写进程级 POINTER_HOME。
        // 传的是 `~/.pointer` 本身，home 就是 `tmp.path()`（与 `bind_user_home` 一致），
        // local 档位的数据根因此留在这个临时目录里。
        let home = crate::storage::TestPointerHome::set(tmp.path().join(".pointer"));
        let canonical = tmp.path().canonicalize().expect("canonical plugins home");
        let (env, user) = crate::test_support::bind_user_home(
            crate::platform_auth::LOCAL_USER_ID,
            &canonical,
        );
        PluginsHomeGuard {
            _tmp: tmp,
            _home: home,
            _env: env,
            _user: user,
        }
    }

    /// 只隔离 `POINTER_HOME`，**不绑定**执行环境：用来复现「回合外入口」的线程状态。
    struct PointerHomeOnly {
        root: std::path::PathBuf,
        _tmp: tempfile::TempDir,
        _home: crate::storage::TestPointerHome,
    }

    fn isolate_pointer_home_only() -> PointerHomeOnly {
        let tmp = tempfile::tempdir().expect("temp plugins home");
        let root = tmp.path().canonicalize().expect("canonical plugins home");
        let home = crate::storage::TestPointerHome::set(root.join(".pointer"));
        PointerHomeOnly {
            root,
            _tmp: tmp,
            _home: home,
        }
    }

    /// 摘掉按用户缓存的环境：`UserCtx` 是进程级缓存，不清理会泄漏给并行用例。
    struct UserCtxEvict(&'static str);

    impl Drop for UserCtxEvict {
        fn drop(&mut self) {
            crate::user_ctx::evict(self.0);
        }
    }

    /// 回合外入口：线程上没有绑定环境时，`plugin_enable` 也要能取到作用域。
    ///
    /// 真实链路是「设置页列插件（`plugin_list` 绑定环境后扫描）→ 用户点启用」，
    /// 启用走的是另一个请求，线程上没有环境。以前 `PluginRegistry::get()` 自己查
    /// 线程绑定，拿不到作用域 → 直接报「插件 {id} 不存在」。
    /// 现在入口按 `user_ctx::get_or_create` 取该用户的环境并绑定。
    #[test]
    fn plugin_enable_binds_user_ctx_when_no_session_is_bound() {
        let _guard = isolate_app_data_dir();
        let home = isolate_pointer_home_only();
        let uid = crate::platform_auth::LOCAL_USER_ID;
        let _evict = UserCtxEvict(uid);
        // 身份由入口层显式给出（`SessionUserIdGuard`）；环境**故意不绑**。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let plugin_id = "com.example.offturn";
        crate::plugins::activation::write_example_plugin(
            &home.root.join(".pointer/plugins/user"),
            plugin_id,
        )
        .expect("write example plugin");
        // 3A 的登录预热：把该用户的环境登记进按用户索引（生产由 warm / 会话创建完成）。
        crate::env::session_env::remember_user_env_for_test(
            uid,
            &home.root,
            &home.root.join(".pointer-test-data"),
            &home.root,
        );
        let state = AppState::new();

        // 1) 设置页：绑定环境后扫描（等价 `plugin_list`）
        {
            let (_env, _user) = crate::test_support::bind_user_home(uid, &home.root);
            state.plugins.scan_bound().expect("scan");
            assert!(
                state.plugins.get(&bound_plugin_scope(), plugin_id).is_some(),
                "扫描后应能看到插件"
            );
        }
        // 2) 另一个请求：线程上没有环境，直接启用
        assert!(
            crate::env::current_env().is_none(),
            "用例前提：进入 enable 前没有绑定环境"
        );
        state
            .plugin_enable(plugin_id)
            .expect("无绑定环境下 enable 必须成功");
        assert!(state.skills().get("demo-skill").is_some());
    }

    /// 重启后装配：插件已启用（授权 / 启用状态在用户树里），新实例只做「绑定环境」
    /// 这一步（登录 / 会话环境绑定），不点「启用」——工具 / 技能 / 钩子都必须回到注册表。
    #[test]
    fn enabled_plugins_assemble_when_env_binds_after_restart() {
        let _guard = isolate_app_data_dir();
        let home = isolate_pointer_home_only();
        let uid = crate::platform_auth::LOCAL_USER_ID;
        let _evict = UserCtxEvict(uid);
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let plugin_id = "com.example.restart";
        let dir = crate::plugins::activation::write_example_plugin(
            &home.root.join(".pointer/plugins/user"),
            plugin_id,
        )
        .expect("write example plugin");
        // 插件声明的钩子：装配后必须出现在注册表里（只解析清单，不执行命令）。
        let io = crate::env::process_io();
        io.create_dir_all(&dir.join("hooks")).expect("hooks dir");
        io.write_file(
            &dir.join("hooks/hooks.json"),
            br#"{"hooks":{"PreToolUse":[{"matcher":"*","command":"bin/guard.sh"}]}}"#,
        )
        .expect("hooks.json");

        // 1) 首次启用：能力进注册表，授权 / 启用状态落盘（`plugin-auth.json`）。
        {
            let state = AppState::new();
            let (_env, _user) = crate::test_support::bind_user_home(uid, &home.root);
            state.plugins.scan_bound().expect("scan");
            state.plugin_enable(plugin_id).expect("enable");
            assert!(state.tools.get_def("demo_hello").is_some(), "启用后应有工具");
        }

        // 2) 重启：新实例注册表是空的；只绑定环境（登录出口），不重新启用。
        let state = AppState::new();
        assert!(
            state.tools.get_def("demo_hello").is_none(),
            "用例前提：重启后注册表应为空"
        );
        let (_env, _user) = crate::test_support::bind_user_home(uid, &home.root);
        // 旧行为复现：回合里只 `scan_bound`，扫描本身不装配 → 能力仍然缺失。
        state.plugins.scan_bound().expect("scan");
        assert!(
            state.tools.get_def("demo_hello").is_none(),
            "只扫描不应装配工具（这正是重启后能力缺失的原因）"
        );
        state
            .apply_plugins_for_user(uid)
            .expect("环境绑定后必须装配已启用插件");
        assert!(
            state.tools.get_def("demo_hello").is_some(),
            "已启用插件的工具未装配"
        );
        assert!(
            state.skills_for(uid).get("demo-skill").is_some(),
            "已启用插件的技能未装配"
        );
        assert_eq!(
            state
                .hooks
                .remove_pre_tool_call_by_prefix(&format!("plugin:{plugin_id}:hooks:pre")),
            1,
            "已启用插件的钩子未装配"
        );
    }

    /// dispatcher 与 `AppState` 共享同一个 `HookRegistry`（`Arc`，不是深拷贝快照）：
    /// 启用插件之后注册的 SessionStart / SessionEnd 必须能被 dispatcher 侧看到。
    /// 不依赖真容器：直接往注册表加一条 Run 级钩子，再从 dispatcher 侧摘出来。
    #[tokio::test]
    async fn dispatcher_shares_hook_registry_with_app_state() {
        let _guard = isolate_app_data_dir();
        let state = Arc::new(AppState::new());
        let dispatcher = state.build_dispatcher();
        assert!(
            std::ptr::eq(dispatcher.hooks(), &*state.hooks),
            "dispatcher 必须共享 AppState 的 HookRegistry"
        );
        // 模拟「插件在 dispatcher 建好之后启用」。
        state
            .hooks
            .register_on_run_started(Arc::new(SharedHookProbe));
        assert_eq!(
            dispatcher
                .hooks()
                .remove_on_run_started_by_prefix("test:shared"),
            1,
            "dispatcher 看不到后注册的 Run 级钩子"
        );
    }

    struct SharedHookProbe;

    impl crate::dispatcher::HookIdentity for SharedHookProbe {
        fn override_key(&self) -> std::borrow::Cow<'static, str> {
            std::borrow::Cow::Borrowed("test:shared:start")
        }
        fn sort_key(&self) -> std::borrow::Cow<'static, str> {
            std::borrow::Cow::Borrowed("_99_test")
        }
    }

    #[async_trait::async_trait]
    impl crate::dispatcher::OnRunStartedHook for SharedHookProbe {
        async fn execute(
            &self,
            _ctx: &crate::dispatcher::RunStartedContext,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    /// `plugin_enable` / `plugin_disable` 直接返回更新后的记录：调用方不必二次 `get`。
    ///
    /// 复现真实链路：回合外入口（线程上没有绑定环境）→ 方法内部临时绑定环境 →
    /// 方法返回时 guard 已 drop。旧调用方在这之后 `plugins.get(&plugin_scope(), id)`
    /// 拿到 `None`，直接报「插件不存在」。现在记录随返回值带出。
    #[test]
    fn plugin_enable_disable_return_updated_record() {
        let _guard = isolate_app_data_dir();
        let home = isolate_pointer_home_only();
        let uid = crate::platform_auth::LOCAL_USER_ID;
        let _evict = UserCtxEvict(uid);
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let plugin_id = "com.example.offturn";
        crate::plugins::activation::write_example_plugin(
            &home.root.join(".pointer/plugins/user"),
            plugin_id,
        )
        .expect("write example plugin");
        crate::env::session_env::remember_user_env_for_test(
            uid,
            &home.root,
            &home.root.join(".pointer-test-data"),
            &home.root,
        );
        let state = AppState::new();
        // 设置页：绑定环境后扫描（等价 `plugin_list`）
        {
            let (_env, _user) = crate::test_support::bind_user_home(uid, &home.root);
            state.plugins.scan_bound().expect("scan");
        }

        // 1) enable 的返回值里直接有记录（无需二次 get）
        let enabled = state.plugin_enable(plugin_id).expect("enable");
        assert_eq!(enabled.id, plugin_id);
        assert_eq!(
            enabled.status,
            crate::plugins::registry::PluginStatus::Enabled,
            "返回值应是启用后的记录"
        );
        assert!(enabled.enabled, "返回值应标记 enabled");

        // 2) 返回后环境已解绑：旧调用方那条「二次 get」必然取不到记录
        assert!(
            crate::env::current_env().is_none(),
            "用例前提：enable 返回后不应残留绑定"
        );
        assert!(
            state.plugins.get(&state.plugin_scope(), plugin_id).is_none(),
            "二次 get 取不到记录（这正是旧调用点报「插件不存在」的原因）"
        );

        // 3) disable 同样返回更新后的记录
        let disabled = state.plugin_disable(plugin_id).expect("disable");
        assert_eq!(disabled.id, plugin_id);
        assert_eq!(
            disabled.status,
            crate::plugins::registry::PluginStatus::Disabled,
            "返回值应是禁用后的记录"
        );
        assert!(!disabled.enabled, "返回值应标记未启用");
    }

    /// 会话召唤读写：按会话隔离，规范化去重，空召唤等价清除。
    #[test]
    fn session_summons_roundtrip_is_per_conversation() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        assert!(state.session_summons("conv-1").is_empty());

        let saved = state.set_session_summons(
            "conv-1",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some("  demo.expert  ".into()),
                skill_ids: vec![" b ".into(), "a".into(), "a".into(), "".into()],
            },
        );
        assert_eq!(saved.expert_id.as_deref(), Some("demo.expert"));
        assert_eq!(saved.skill_ids, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(state.session_summons("conv-1"), saved);
        assert!(state.session_summons("conv-2").is_empty());

        // 空召唤等价清除。
        state.set_session_summons(
            "conv-1",
            crate::chat_service::app_state::SessionSummons::default(),
        );
        assert!(state.session_summons("conv-1").is_empty());

        state.set_session_summons("conv-1", saved);
        state.clear_session_summons("conv-1");
        assert!(state.session_summons("conv-1").is_empty());
    }

    /// 技能引用是一次性的：回合开始取出后清空，专家选择保留。
    #[test]
    fn session_summons_skill_ids_are_consumed_once() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        state.set_session_summons(
            "conv-once",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some("demo.expert".into()),
                skill_ids: vec!["teaching-design-toolkit".into()],
            },
        );
        assert_eq!(
            state.take_session_skill_ids("conv-once"),
            vec!["teaching-design-toolkit".to_string()]
        );
        let left = state.session_summons("conv-once");
        assert!(left.skill_ids.is_empty(), "技能引用应只消费一次");
        assert_eq!(left.expert_id.as_deref(), Some("demo.expert"));
        assert!(state.take_session_skill_ids("conv-once").is_empty());
    }

    /// 会话召唤专家插件：skills/agents 只进本回合 fork 出来的注册表，全局基表
    /// 和插件启用状态不变；`skill_read` 的会话 overlay 只在被召唤的会话可见。
    #[test]
    fn session_summons_loads_expert_catalog_into_turn_registries_only() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugins_dir = crate::plugins::user_plugins_dir(env.as_ref()).expect("plugins dir");
        let plugin_id = "com.example.session-expert";
        let dir = crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id)
            .expect("write example plugin");
        // 标成专家插件：lead 解析只在专家插件上生效（非专家不猜 lead）。
        let manifest_path = dir.join("pointer-plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path)
            .expect("read manifest")
            .replace(
                "description = \"P1 验收示例插件\"",
                "description = \"P1 验收示例插件\"\n\n[metadata]\nexpertType = \"agent\"",
            );
        std::fs::write(&manifest_path, manifest).expect("write expert manifest");
        state.plugins.scan_bound().expect("scan");
        // 未启用：全局注册表里没有该插件的技能 / agent。
        assert!(state.skills().get("demo-skill").is_none());
        assert!(state.agents().get("demo-agent").is_none());

        state.set_session_summons(
            "conv-expert",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec!["extra-skill".to_string()],
            },
        );
        let base_skills = state.skills();
        let base_agents = state.agents();
        let applied = state.apply_session_summons(
            "conv-expert",
            crate::platform_auth::LOCAL_USER_ID,
            base_skills.clone(),
            base_agents.clone(),
            &env,
            None,
        );

        // 专家默认继承 general：lead 是 base id，其下是「base + 专家层」lead 视图。
        assert_eq!(applied.lead_agent_id.as_deref(), Some("general"));
        assert_eq!(applied.expert_id.as_deref(), Some(plugin_id));
        assert_eq!(applied.expert_name.as_deref(), Some("Demo Agent"));
        let expert_skill = applied.skills.get("demo-skill").expect("expert skill loaded");
        assert_eq!(expert_skill.plugin_id.as_deref(), Some(plugin_id));
        // 专家自身 def 仍以专家 id 注册，并记录它继承的 base。
        let expert_agent = applied.agents.get("demo-agent").expect("expert agent loaded");
        assert_eq!(expert_agent.def().plugin_id.as_deref(), Some(plugin_id));
        assert_eq!(expert_agent.def().base_agent_id.as_deref(), Some("general"));
        // lead 视图（id = base id）带专家名 / 插件 / 继承提示词；基表里的内置 base 未被改。
        let lead_view = applied.agents.get("general").expect("lead view under base id");
        let lead_def = lead_view.def();
        assert_eq!(lead_def.name, "Demo Agent");
        assert_eq!(lead_def.profile, crate::agents::AgentProfile::General);
        assert_eq!(lead_def.plugin_id.as_deref(), Some(plugin_id));
        assert!(lead_def.base_agent_id.is_none());
        assert_eq!(
            lead_def.ui.composer_label.as_deref(),
            Some("Demo Agent"),
            "lead 视图 composerLabel 应为专家名"
        );
        assert!(lead_view.system_prompt().contains("You are a demo agent."));
        let builtin_general = base_agents.get("general").expect("builtin general");
        assert_eq!(builtin_general.def().name, "general-assistant");
        assert!(builtin_general.def().base_agent_id.is_none());
        assert!(!builtin_general.system_prompt().contains("You are a demo agent."));
        assert!(applied.skill_ids.contains(&"demo-skill".to_string()));
        // 用户显式引用的技能只进 explicit_skill_ids（注入正文 + 启用工具），不进技能索引开关。
        assert!(
            !applied.skill_ids.contains(&"extra-skill".to_string()),
            "explicit skill 不应写进 skill_ids: {:?}",
            applied.skill_ids
        );
        assert!(applied
            .explicit_skill_ids
            .contains(&"extra-skill".to_string()));

        // 全局基表未被污染，插件也没有被自动启用。
        assert!(base_skills.get("demo-skill").is_none());
        assert!(base_agents.get("demo-agent").is_none());
        assert!(state.plugins.get(&state.plugin_scope(), plugin_id).is_some());
        assert!(!state.plugin_list().iter().any(|p| p.id == plugin_id && p.enabled));

        // skill_read 的会话 overlay：只有被召唤的会话能读到专家技能。
        let uid = crate::platform_auth::LOCAL_USER_ID;
        assert!(state
            .skill_store
            .for_conversation(uid, "conv-expert")
            .get("demo-skill")
            .is_some());
        assert!(state
            .skill_store
            .for_conversation(uid, "conv-other")
            .get("demo-skill")
            .is_none());

        // build_plan：base lead 视图作为本回合 lead，召唤技能进入 resolved_skill_ids。
        let mut agent_skill_state = crate::models::AgentSkillState::new();
        applied.apply_skill_toggles(&mut agent_skill_state, applied.lead_agent_id.as_deref());
        let plan = crate::agents::AgentOrchestrator::build_plan(
            &applied.agents,
            &applied.skills,
            env.as_ref(),
            &state.tools,
            &[],
            &agent_skill_state,
            applied.lead_agent_id.as_deref(),
            crate::models::ComputerDelegation::Confirm,
        );
        assert_eq!(plan.lead_agent_id, "general");
        assert_eq!(plan.lead_agent_name, "Demo Agent");
        assert_eq!(plan.active_def.name, "Demo Agent");
        assert!(
            plan.resolved_skill_ids.contains(&"demo-skill".to_string()),
            "resolved={:?}",
            plan.resolved_skill_ids
        );
        // 召唤即加载插件 sidecar 工具，且专家 lead 的 plan 同时含默认基线工具与自带工具。
        assert!(
            state.tools.get_def("demo_hello").is_some(),
            "召唤专家应注册其 sidecar 工具"
        );
        for expected in ["file_read", "terminal", "run_subagent", "demo_hello"] {
            assert!(
                plan.allowed_tool_names.contains(&expected.to_string()),
                "plan 缺 {expected}: {:?}",
                plan.allowed_tool_names
            );
        }

        // 下一回合不再召唤 → overlay 清掉，注册表回到基表。
        state.clear_session_summons("conv-expert");
        let applied = state.apply_session_summons(
            "conv-expert",
            crate::platform_auth::LOCAL_USER_ID,
            base_skills.clone(),
            base_agents.clone(),
            &env,
            None,
        );
        assert!(applied.lead_agent_id.is_none());
        assert!(applied.expert_id.is_none());
        assert!(applied.expert_name.is_none());
        assert!(applied.skills.get("demo-skill").is_none());
        assert!(state
            .skill_store
            .for_conversation(uid, "conv-expert")
            .get("demo-skill")
            .is_none());
        // 插件未全局启用且无人召唤 → 召唤时注册的工具被注销。
        assert!(
            state.tools.get_def("demo_hello").is_none(),
            "无人召唤且未全局启用时应注销 sidecar 工具"
        );
    }

    /// 专家召唤的持久化：新 AppState 实例（模拟重启）从会话库懒加载回专家 id。
    #[test]
    fn session_summons_expert_id_persists_across_app_state_instances() {
        let _guard = isolate_app_data_dir();
        let conv = "conv-summon-persist";
        {
            let state = AppState::new();
            state.set_session_summons(
                conv,
                crate::chat_service::app_state::SessionSummons {
                    expert_id: Some("demo.persist".into()),
                    skill_ids: vec![],
                },
            );
        }
        // 新实例：内存里没有该会话，必须从会话库读回专家 id。
        let restored = AppState::new();
        assert_eq!(
            restored.session_summons(conv).expert_id.as_deref(),
            Some("demo.persist")
        );

        restored.clear_session_summons(conv);
        let after_clear = AppState::new();
        assert!(
            after_clear.session_summons(conv).expert_id.is_none(),
            "清除后重启不应恢复专家选择"
        );
    }

    /// 会话库不可用时：内存读写不 panic，也不影响其它会话。
    #[test]
    fn session_summons_memory_fallback_when_store_unavailable() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        let _unavailable = crate::conversation_store::TestStoreUnavailable::set();
        state.set_session_summons(
            "conv-mem",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some("demo.mem".into()),
                skill_ids: vec![],
            },
        );
        assert_eq!(
            state.session_summons("conv-mem").expert_id.as_deref(),
            Some("demo.mem")
        );
        state.clear_session_summons("conv-mem");
        assert!(state.session_summons("conv-mem").is_empty());
    }

    /// 插件全局启用时：清掉会话召唤不应注销它的工具（全局拥有运行时）。
    #[test]
    fn clear_session_summons_keeps_tools_when_plugin_globally_enabled() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugins_dir = crate::plugins::user_plugins_dir(env.as_ref()).expect("plugins dir");
        let plugin_id = "com.example.expert-global";
        let dir = crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id)
            .expect("write example plugin");
        let manifest_path = dir.join("pointer-plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path)
            .expect("read manifest")
            .replace(
                "description = \"P1 验收示例插件\"",
                "description = \"P1 验收示例插件\"\n\n[metadata]\nexpertType = \"agent\"",
            );
        std::fs::write(&manifest_path, manifest).expect("write expert manifest");
        state.plugins.scan_bound().expect("scan");
        state.plugin_enable(plugin_id).expect("enable");
        assert!(state.tools.get_def("demo_hello").is_some());

        state.set_session_summons(
            "conv-expert-global",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec![],
            },
        );
        state.clear_session_summons("conv-expert-global");
        assert!(
            state.tools.get_def("demo_hello").is_some(),
            "全局启用插件的工具不应被召唤清理注销"
        );
    }

    #[test]
    fn plugin_enable_expert_keeps_skill_out_of_base_and_general_overrides() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugins_dir = crate::plugins::user_plugins_dir(env.as_ref()).expect("plugins dir");
        let plugin_id = "com.example.expert-enable";
        let dir = crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id)
            .expect("write example plugin");
        let manifest_path = dir.join("pointer-plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path)
            .expect("read manifest")
            .replace(
                "description = \"P1 验收示例插件\"",
                "description = \"P1 验收示例插件\"\n\n[metadata]\nexpertType = \"agent\"",
            );
        std::fs::write(&manifest_path, manifest).expect("write expert manifest");

        state.plugins.scan_bound().expect("scan");
        let record = state.plugin_enable(plugin_id).expect("enable");
        assert!(record.is_expert());
        assert!(
            state.skills().get("demo-skill").is_none(),
            "专家启用后技能不能进全局常规技能集合"
        );
        let user = state.load_user_settings();
        let general = user
            .agent_skill_state
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert!(
            !general.contains_key("demo-skill"),
            "专家技能不能自动写进 general: {general:?}"
        );

        let view = state.plugin_view(plugin_id, &record);
        assert_eq!(view.skills.len(), 1);
        assert_eq!(view.skills[0].id, "demo-skill");

        state.set_session_summons(
            "conv-expert-enable",
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec![],
            },
        );
        let applied = state.apply_session_summons(
            "conv-expert-enable",
            crate::platform_auth::LOCAL_USER_ID,
            state.skills(),
            state.agents(),
            &env,
            None,
        );
        assert!(applied.skills.get("demo-skill").is_some());
        assert!(applied.skill_ids.contains(&"demo-skill".to_string()));
    }

    /// 插件启用后：其技能自动加入 general 的 agentSkillState（落盘），
    /// 且来源标注带 plugin_id（前端据此显示「插件 · superpowers」）。
    #[test]
    fn plugin_enable_auto_enables_plugin_skills() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();

        // 构造示例插件（含 skills/demo-skill）到用户插件目录
        let plugins_dir = crate::plugins::user_plugins_dir(crate::env::require_session().expect("bound session").environment().as_ref()).expect("plugins dir");
        let plugin_id = "com.example.auto";
        crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id).expect("write");

        state.plugins.scan_bound().expect("scan");
        state.plugin_enable(plugin_id).expect("enable");

        // 技能已注册且带 plugin_id
        let skill = state
            .skills()
            .get("demo-skill")
            .expect("plugin skill registered");
        assert_eq!(skill.plugin_id.as_deref(), Some(plugin_id));
        assert_eq!(skill.provenance, "external");

        // 自动加入 general 启用列表并落盘
        let user = state.load_user_settings();
        let general = user
            .agent_skill_state
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            general.get("demo-skill"),
            Some(&crate::models::SkillToggle::On),
            "general={general:?}"
        );

        // 再次 enable 幂等（BTreeMap 天然去重）
        state.plugin_enable(plugin_id).expect("enable again");
        let user2 = state.load_user_settings();
        let general2 = user2
            .agent_skill_state
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            general2.get("demo-skill"),
            Some(&crate::models::SkillToggle::On),
            "idempotent: general2={general2:?}"
        );
    }

    /// 禁用后重新启用：技能再次注册回 registry，且仍处于启用状态（幂等恢复）。
    #[test]
    fn plugin_disable_then_enable_restores_skills() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();

        let plugins_dir = crate::plugins::user_plugins_dir(crate::env::require_session().expect("bound session").environment().as_ref()).expect("plugins dir");
        let plugin_id = "com.example.auto";
        crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id).expect("write");

        state.plugins.scan_bound().expect("scan");
        state.plugin_enable(plugin_id).expect("enable");
        assert!(state.skills().get("demo-skill").is_some());
        assert_eq!(
            state
                .load_user_settings()
                .agent_skill_state
                .get("general")
                .and_then(|toggles| toggles.get("demo-skill")),
            Some(&crate::models::SkillToggle::On)
        );

        // 禁用：技能从 registry 注销；开关表保留（设计：禁用不清理）
        state.plugin_disable(plugin_id).expect("disable");
        assert!(state.skills().get("demo-skill").is_none());
        assert_eq!(
            state
                .load_user_settings()
                .agent_skill_state
                .get("general")
                .and_then(|toggles| toggles.get("demo-skill")),
            Some(&crate::models::SkillToggle::On)
        );

        // 重新启用：技能恢复注册 + 仍在开关表（幂等）
        state.plugin_enable(plugin_id).expect("enable again");
        assert!(state.skills().get("demo-skill").is_some());
        let general = state
            .load_user_settings()
            .agent_skill_state
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            general.get("demo-skill"),
            Some(&crate::models::SkillToggle::On),
            "general={general:?}"
        );
    }

    /// 卸载插件后：其技能从所有 agent 的 agentSkillState 移除（落盘），
    /// 技能 registry 注销；重新安装启用可再次自动加入。
    #[test]
    fn plugin_uninstall_org_plugin_clears_download_cache() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let plugin_id = "com.example.org-expert";
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let org_root = crate::plugins::org_plugins_dir(env.as_ref()).expect("org bucket");
        let user_dir =
            crate::plugins::activation::write_example_plugin(&org_root, plugin_id)
                .expect("write org plugin");
        let cache_root =
            crate::skills::org_sync::org_plugins_cache_dir().expect("org plugin cache root");
        let cache_dir =
            crate::plugins::activation::write_example_plugin(&cache_root, plugin_id)
                .expect("write cached org plugin");

        state.plugins.scan_bound().expect("scan");
        assert!(
            state.plugins.get(&state.plugin_scope(), plugin_id).is_some(),
            "org 桶插件应被扫描到"
        );

        state.plugin_uninstall(plugin_id).expect("uninstall");
        assert!(!user_dir.exists(), "用户树里的 org 插件副本应被删除");
        assert!(!cache_dir.exists(), "org-plugins 下载缓存应一起删除");

        let copied = crate::skills::org_sync::materialize_org_for_user(
            env.as_ref(),
            crate::platform_auth::LOCAL_USER_ID,
            crate::skills::org_sync::PackageKind::Plugin,
        )
        .expect("materialize");
        assert_eq!(copied, 0, "缓存清掉后不应再拷回任何插件");
        assert!(!user_dir.exists(), "卸载后刷新设置页不应把插件拷回来");
    }

    #[test]
    fn plugin_uninstall_removes_plugin_skills_from_overrides() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();

        let plugins_dir = crate::plugins::user_plugins_dir(crate::env::require_session().expect("bound session").environment().as_ref()).expect("plugins dir");
        let plugin_id = "com.example.auto";
        crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id).expect("write");

        state.plugins.scan_bound().expect("scan");
        state.plugin_enable(plugin_id).expect("enable");

        // 预置：general 已有 demo-skill；给 coder 也手动加一个
        {
            let mut user = state.load_user_settings();
            let general = user
                .agent_skill_state
                .entry("general".to_string())
                .or_default();
            general.insert("demo-skill".to_string(), crate::models::SkillToggle::On);
            let coder = user
                .agent_skill_state
                .entry("coder".to_string())
                .or_default();
            coder.insert("demo-skill".to_string(), crate::models::SkillToggle::On);
            coder.insert("other-skill".to_string(), crate::models::SkillToggle::On);
            state.save_user_settings(&user).expect("save");
        }

        state.plugin_uninstall(plugin_id).expect("uninstall");

        // 技能注册已注销
        assert!(state.skills().get("demo-skill").is_none());

        // general / coder 中 demo-skill 均被移除，非插件技能保留
        let user = state.load_user_settings();
        let general = user
            .agent_skill_state
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert!(
            !general.contains_key("demo-skill"),
            "general={general:?}"
        );
        let coder = user
            .agent_skill_state
            .get("coder")
            .cloned()
            .unwrap_or_default();
        assert!(
            !coder.contains_key("demo-skill"),
            "coder={coder:?}"
        );
        assert!(coder.contains_key("other-skill"), "coder={coder:?}");
    }

    #[test]
    fn app_state_loads_cached_platform_catalog_without_persisting_user_settings() {
        let _guard = isolate_app_data_dir();
        let catalog = HashMap::from([("aliyun_qwen".to_string(), vec!["qwen-cached".to_string()])]);
        let providers = vec![crate::platform_auth::PlatformProviderTemplate {
            id: "qwen".into(),
            name: "千问".into(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            models: vec![crate::platform_auth::PlatformProviderModel {
                name: "qwen-cached".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        crate::storage::save_platform_model_catalog_cache_full(
            &catalog,
            &providers,
            &serde_json::Value::Null,
            None,
        )
        .expect("cache catalog");

        let state = AppState::new();
        let qwen = state
            .platform_config
            .read()
            .providers
            .iter()
            .find(|provider| provider.id == "qwen")
            .expect("qwen provider")
            .clone();
        assert_eq!(qwen.models, vec!["qwen-cached"]);
        assert_eq!(state.platform_config.read().model_catalog, catalog);
        assert!(!crate::storage::app_data_dir()
            .expect("data dir")
            .join("user_settings.json")
            .exists());
    }

    #[test]
    fn update_user_settings_preserves_encrypted_user_key_on_masked_roundtrip() {
        let _guard = isolate_app_data_dir();
        // 桌面端入口的等价写法：操作者由入口显式赋值，库内不再回落 "local"。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            crate::platform_auth::LOCAL_USER_ID.to_string(),
        );
        let state = AppState::new();
        // 1. User types a key → encrypted into provider_keys.enc.
        let mut user = state.load_user_settings();
        user.providers
            .push(provider_fixture("custom-a", "", Some("user")));
        user.providers[0].api_key = "sk-user-typed".into();
        state.update_user_settings(user).expect("save typed key");
        assert_eq!(
            state.load_user_settings().providers[0].api_key,
            "sk-user-typed"
        );
        // 2. WEB non-admin GET redacts apiKey to "****"; PUT round-trip must not
        //    wipe the encrypted key (update_user_settings re-attaches existing).
        let mut masked = state.load_user_settings();
        for provider in &mut masked.providers {
            provider.api_key = "****".into();
        }
        state.update_user_settings(masked).expect("save masked");
        assert_eq!(
            state.load_user_settings().providers[0].api_key,
            "sk-user-typed"
        );
    }

    #[test]
    fn update_user_settings_empty_key_keeps_existing_encrypted_key() {
        let _guard = isolate_app_data_dir();
        // 桌面端入口的等价写法：操作者由入口显式赋值，库内不再回落 "local"。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            crate::platform_auth::LOCAL_USER_ID.to_string(),
        );
        let state = AppState::new();
        let mut user = state.load_user_settings();
        user.providers
            .push(provider_fixture("custom-a", "", Some("user")));
        user.providers[0].api_key = "sk-user-typed".into();
        state.update_user_settings(user).expect("save typed key");
        // Empty apiKey (client did not edit) keeps the previously encrypted key.
        let mut blank = state.load_user_settings();
        for provider in &mut blank.providers {
            provider.api_key.clear();
        }
        state.update_user_settings(blank).expect("save blank");
        assert_eq!(
            state.load_user_settings().providers[0].api_key,
            "sk-user-typed"
        );
    }

    fn provider_fixture(
        id: &str,
        key: &str,
        source: Option<&str>,
    ) -> crate::models::ProviderConfig {
        crate::models::ProviderConfig {
            id: id.into(),
            name: id.into(),
            base_url: format!("https://{id}.example.com/v1"),
            api_key: key.into(),
            models: vec!["m1".into()],
            model_configs: Default::default(),
            reasoning_in_messages: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            context_budget_tokens: None,
            enable_thinking: None,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_protocol: None,
            thinking_intensity: None,
            extra_body: None,
            source: source.map(str::to_string),
        }
    }

    #[test]
    fn custom_provider_key_survives_blank_resave() {
        let _guard = isolate_app_data_dir();
        // 桌面端入口的等价写法：操作者由入口显式赋值，库内不再回落 "local"。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            crate::platform_auth::LOCAL_USER_ID.to_string(),
        );
        let state = AppState::new();
        // 1. First save: custom provider with key.
        let mut user = state.load_user_settings();
        user.providers
            .push(provider_fixture("custom-a", "sk-custom-a", Some("user")));
        state.update_user_settings(user).expect("save custom key");
        // 2. Re-edit without typing key → front-end sends empty apiKey; backend
        //    re-attaches from its in-memory key pool (persisted json → memory).
        let mut blank = state.load_user_settings();
        for p in &mut blank.providers {
            if p.id == "custom-a" {
                p.api_key.clear();
            }
        }
        state.update_user_settings(blank).expect("save blank");
        let after = state.load_user_settings();
        let key = after
            .providers
            .iter()
            .find(|p| p.id == "custom-a")
            .unwrap()
            .api_key
            .clone();
        assert_eq!(
            key, "sk-custom-a",
            "user-layer custom key must survive blank resave"
        );
    }

    #[test]
    fn platform_injected_provider_key_survives_blank_resave() {
        let _guard = isolate_app_data_dir();
        // 桌面端入口的等价写法：操作者由入口显式赋值，库内不再回落 "local"。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            crate::platform_auth::LOCAL_USER_ID.to_string(),
        );
        let state = AppState::new();
        // Server.toml custom provider injected into platform (in-memory).
        state
            .platform_config
            .write()
            .providers
            .push(provider_fixture("vllm-local", "sk-vllm", Some("platform")));
        // Front-end merged view shows vllm-local (source=platform); user edits
        // models only, sends blank key.
        let mut user = state.load_user_settings();
        user.providers
            .push(provider_fixture("vllm-local", "", Some("platform")));
        state.update_user_settings(user).expect("save blank key");
        // Platform-injected key must not be persisted into user layer…
        let persisted = state.load_user_settings();
        assert!(
            !persisted.providers.iter().any(|p| p.id == "vllm-local"),
            "platform-only provider must not be written into user layer"
        );
        // …but the merged/effective view must still expose it from platform memory.
        let merged_key = state
            .effective_settings()
            .providers
            .iter()
            .find(|p| p.id == "vllm-local")
            .unwrap()
            .api_key
            .clone();
        assert_eq!(
            merged_key, "sk-vllm",
            "platform-injected key should survive blank resave"
        );
    }

    #[test]
    fn platform_provider_copy_never_persists_to_user_layer() {
        let _guard = isolate_app_data_dir();
        // 桌面端入口的等价写法：操作者由入口显式赋值，库内不再回落 "local"。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            crate::platform_auth::LOCAL_USER_ID.to_string(),
        );
        let state = AppState::new();
        // Server.toml custom provider injected into platform (in-memory).
        state
            .platform_config
            .write()
            .providers
            .push(provider_fixture("vllm-local", "sk-vllm", Some("platform")));
        // 用户改平台服务商并重填 key：前端标成 source=user 提交。
        let mut user = state.load_user_settings();
        user.providers
            .push(provider_fixture("vllm-local", "sk-user-new", Some("user")));
        // 同时新增一个平台没有的服务商 —— 它才是「真正的自建」。
        user.providers
            .push(provider_fixture("my-own", "sk-mine", Some("user")));
        state.update_user_settings(user).expect("save fork");

        let persisted = state.load_user_settings();
        // 新判据：与平台同 id 的副本不落用户层（平台层才是权威），哪怕它带着用户 key。
        assert!(
            !persisted.providers.iter().any(|p| p.id == "vllm-local"),
            "平台同 id 的服务商不得留在用户层: {:?}",
            persisted
                .providers
                .iter()
                .map(|p| p.id.clone())
                .collect::<Vec<_>>()
        );
        // 平台没有的自建服务商照常持久化。
        let own = persisted
            .providers
            .iter()
            .find(|p| p.id == "my-own")
            .expect("自建服务商必须保留");
        assert_eq!(own.api_key, "sk-mine");
    }

    /// 旧 share 里的服务商必须并入用户层，且对所有用户可见。
    ///
    /// 现场故障（老语义）：provider / 密钥属于共享层（`share_settings.json`），
    /// 用户层只存个人偏好。新语义下服务商属于平台层或用户层，share 只管组织策略，
    /// 所以旧 share 里的服务商在首次加载时**迁移**进用户层，不能丢。
    ///
    /// 这个用例不依赖人工起服务：共享层写一份老形状 provider，用户层为空，
    /// 断言迁移后有效设置（含合并后的模型设置）里拿得到 provider 与 key。
    #[test]
    fn legacy_share_provider_migrates_into_user_layer() {
        let _guard = isolate_app_data_dir();
        // 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        // 旧共享层：org 配好 deepseek + 密钥（落盘时加密，读回解密）。
        let mut share = UserSettings {
            providers: vec![provider_fixture("deepseek", "sk-share-org", None)],
            ..Default::default()
        };
        share.active_provider_id = "deepseek".into();
        share.model = "deepseek-chat".into();
        crate::storage::save_share_settings(&share).expect("save share settings");
        // 直接写盘模拟「迁移前」的老文件（save_share_settings 已经按新口径剥离）。
        std::fs::write(
            crate::storage::share_settings_path().expect("share path"),
            serde_json::json!({
                "providers": [{
                    "id": "deepseek",
                    "name": "deepseek",
                    "baseUrl": "https://deepseek.example.com/v1",
                    "apiKey": "sk-share-org",
                    "models": ["deepseek-chat"]
                }],
                "activeProviderId": "deepseek",
                "model": "deepseek-chat"
            })
            .to_string(),
        )
        .expect("write legacy share");

        let state = AppState::new();
        // 旧 share 里的服务商是一次性交权：第一个加载的用户继承，之后 share 已清空。
        // 组织级下发从此走平台层（单一权威），不再靠共享层复制给每个用户。
        let owner = "portal:admin";
        let view = state.effective_settings_view_for(Some(owner));
        assert_eq!(
            view.user.providers.len(),
            1,
            "{owner}: 旧共享层 provider 必须迁移进用户层"
        );
        assert_eq!(view.user.providers[0].id, "deepseek");
        assert_eq!(
            view.user.providers[0].api_key, "sk-share-org",
            "{owner}: 迁移后密钥必须解密后可见"
        );

        // run 实际用的合并设置同样要带 key（这是「尚未配置 API Key」的判定点）。
        let merged = state.effective_settings_for(Some(owner));
        assert_eq!(
            merged.active_provider_id, "deepseek",
            "{owner}: active provider 必须来自迁移后的用户层"
        );
        assert_eq!(
            merged.api_key, "sk-share-org",
            "{owner}: run 拿到的有效设置必须含迁移过来的密钥"
        );

        // 迁移后 share 不再持有服务商 / 模型。
        let after = crate::storage::load_share_settings();
        assert!(after.providers.is_empty(), "迁移后 share 不得再有服务商");
        assert!(after.model.is_empty());

        // 第二个用户不会再从 share 继承（旧值已经交给第一个用户，share 已清空）。
        let other = state.effective_settings_view_for(Some("portal:fanwei1"));
        assert!(
            other.user.providers.is_empty(),
            "交权只发生一次；组织级下发走平台层"
        );
    }

    /// 必测 5：文件级迁移幂等 —— 跑两次结果一致，第二次不再改动。
    #[test]
    fn legacy_share_ownership_migration_is_idempotent() {
        let _guard = isolate_app_data_dir();
        let uid = "portal:admin";
        std::fs::write(
            crate::storage::share_settings_path().expect("share path"),
            serde_json::json!({
                "providers": [{
                    "id": "deepseek",
                    "name": "deepseek",
                    "baseUrl": "https://deepseek.example.com/v1",
                    "apiKey": "sk-legacy",
                    "models": ["deepseek-chat"]
                }],
                "activeProviderId": "deepseek",
                "model": "deepseek-chat",
                "userCodingRules": "org-rule"
            })
            .to_string(),
        )
        .expect("write legacy share");

        assert!(
            crate::storage::migrate_legacy_share_ownership(uid),
            "第一次必须迁移"
        );
        let share_after_first = std::fs::read_to_string(
            crate::storage::share_settings_path().expect("share path"),
        )
        .expect("read share");
        let user_after_first = crate::storage::load_user_settings_for(uid).expect("load user");
        assert_eq!(user_after_first.providers.len(), 1);
        assert_eq!(user_after_first.providers[0].api_key, "sk-legacy");
        assert_eq!(user_after_first.model, "deepseek-chat");
        assert!(share_after_first.contains("org-rule"), "组织策略要留住");
        assert!(
            !share_after_first.contains("sk-legacy"),
            "服务商不得再留在 share"
        );

        // 第二次：marker 短路，什么都没动。
        assert!(
            !crate::storage::migrate_legacy_share_ownership(uid),
            "第二次不得再迁移"
        );
        let share_after_second = std::fs::read_to_string(
            crate::storage::share_settings_path().expect("share path"),
        )
        .expect("read share");
        let user_after_second = crate::storage::load_user_settings_for(uid).expect("load user");
        assert_eq!(share_after_second, share_after_first);
        assert_eq!(
            serde_json::to_value(&user_after_second).unwrap(),
            serde_json::to_value(&user_after_first).unwrap()
        );
    }

    /// 守卫：迁移只并入平台没有的服务商；存量里的平台副本一次清掉、再跑不变。
    #[test]
    fn migration_drops_platform_copies_and_cleanup_is_idempotent() {
        let _guard = isolate_app_data_dir();
        let uid = "portal:admin";
        let platform_ids: std::collections::HashSet<String> =
            ["deepseek", "qwen"].iter().map(|id| id.to_string()).collect();

        // 旧 share：两条平台数据的老快照 + 一条真正的自建。
        std::fs::write(
            crate::storage::share_settings_path().expect("share path"),
            serde_json::json!({
                "providers": [
                    {
                        "id": "deepseek",
                        "name": "deepseek",
                        "baseUrl": "https://old.example.com/v1",
                        "apiKey": "sk-old",
                        "models": ["deepseek-chat"]
                    },
                    {
                        "id": "qwen",
                        "name": "qwen",
                        "baseUrl": "https://old.example.com/v1",
                        "apiKey": "sk-old",
                        "models": ["qwen-plus"]
                    },
                    {
                        "id": "my-own",
                        "name": "my-own",
                        "baseUrl": "https://mine.example.com/v1",
                        "apiKey": "sk-mine",
                        "models": ["m1"]
                    }
                ],
                "activeProviderId": "deepseek",
                "model": "deepseek-chat"
            })
            .to_string(),
        )
        .expect("write legacy share");

        assert!(crate::storage::migrate_legacy_share_ownership_with(
            uid,
            &platform_ids
        ));

        let user = crate::storage::load_user_settings_for(uid).expect("load user");
        assert!(
            user.providers.iter().all(|p| !platform_ids.contains(p.id.as_str())),
            "迁移后用户层不得含任何平台 id: {:?}",
            user.providers.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        );
        assert_eq!(user.providers.len(), 1, "只保留自建的那条");
        assert_eq!(user.providers[0].id, "my-own");
        assert_eq!(user.providers[0].api_key, "sk-mine");

        // 存量清理：再塞一条平台副本进来，清一次即删，第二次不变。
        let mut polluted = user;
        polluted
            .providers
            .push(provider_fixture("qwen", "sk-old", Some("user")));
        let removed =
            crate::share_settings::purge_platform_provider_copies(&mut polluted, &platform_ids);
        assert_eq!(removed, vec!["qwen".to_string()]);
        let after_first = serde_json::to_value(&polluted).unwrap();
        assert!(crate::share_settings::purge_platform_provider_copies(
            &mut polluted,
            &platform_ids
        )
        .is_empty());
        assert_eq!(serde_json::to_value(&polluted).unwrap(), after_first);
        assert_eq!(polluted.providers.len(), 1);
        assert_eq!(polluted.providers[0].id, "my-own");
    }

    /// 管理员部分字段保存（`PUT {"theme":"dark"}`）不得清空组织策略。
    ///
    /// 现场故障：脚本/客户端只发部分字段时，反序列化后的 `incoming` 里
    /// 组织字段都是默认值，旧实现整段覆盖 `share_settings.json`。
    /// 现在按 payload 的**字段存在性**合并：没出现的键保留，显式空值才清空。
    /// 服务商则一律不进共享层（属于平台层 / 用户层）。
    #[test]
    fn admin_partial_settings_payload_keeps_org_policy() {
        let _guard = isolate_app_data_dir();
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(
            "ops-partial-save-1".to_string(),
        );
        let state = AppState::new();
        state
            .platform_auth
            .set_session(admin_scope_session("ops-partial-save-1", true));
        assert!(state.is_admin_session(), "用例要求管理员会话");

        let mut share = UserSettings {
            user_coding_rules: "org-rule".into(),
            ..Default::default()
        };
        share.temperature = 0.3;
        crate::storage::save_share_settings(&share).expect("seed share settings");

        // 1. 只带 theme：组织策略必须原样保留。
        state
            .update_user_settings_from_json(&serde_json::json!({ "theme": "dark" }))
            .expect("partial save");
        let kept = crate::storage::load_share_settings();
        assert_eq!(kept.user_coding_rules, "org-rule", "只带 theme 不得清空组织策略");
        assert_eq!(kept.temperature, 0.3);
        assert_eq!(state.load_user_settings().theme, "dark");

        // 2. payload 带 providers / model：共享层一律忽略（服务商不归 share）。
        state
            .update_user_settings_from_json(&serde_json::json!({
                "providers": [{
                    "id": "qwen",
                    "name": "qwen",
                    "baseUrl": "https://qwen.example.com/v1",
                    "apiKey": "sk-qwen",
                    "models": ["qwen-plus"]
                }],
                "activeProviderId": "qwen",
                "model": "qwen-plus"
            }))
            .expect("save with providers");
        let after = crate::storage::load_share_settings();
        assert!(after.providers.is_empty(), "共享层不得存服务商");
        assert!(after.model.is_empty());
        assert_eq!(after.user_coding_rules, "org-rule", "组织策略仍保留");
    }

    /// 「默认收缩执行过程」是共享层字段，保存后必须落盘，重启后回读仍生效。
    #[test]
    fn collapse_process_by_default_persists_across_restart() {
        let _guard = isolate_app_data_dir();
        let uid = "ops-collapse-persist-1";
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let state = AppState::new();
        state
            .platform_auth
            .set_session(admin_scope_session(uid, true));
        assert!(state.is_admin_session(), "用例要求管理员会话");

        // 桌面端入口：前端发完整 UserSettings 快照。
        state
            .update_user_settings(UserSettings {
                collapse_process_by_default: true,
                ..Default::default()
            })
            .expect("save collapse setting");
        assert!(crate::storage::load_share_settings().collapse_process_by_default);
        let path = crate::storage::share_settings_path().expect("share path");
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read share file"))
                .expect("parse share file");
        assert_eq!(raw["collapseProcessByDefault"], serde_json::json!(true));

        // 新实例模拟重启：不依赖旧 AppState 的内存状态。
        let restarted = AppState::new();
        assert!(
            restarted
                .load_user_settings_for(Some(uid))
                .collapse_process_by_default,
            "重启后应从 share_settings.json 回读到 true"
        );

        // Web 端入口：只带该字段的部分 payload；显式关闭也必须落盘
        //（默认值也是 false，不能靠默认值假通过）。
        restarted
            .platform_auth
            .set_session(admin_scope_session(uid, true));
        restarted
            .update_user_settings_from_json(&serde_json::json!({ "collapseProcessByDefault": false }))
            .expect("save collapse off");
        assert!(!crate::storage::load_share_settings().collapse_process_by_default);
        let restarted_again = AppState::new();
        assert!(
            !restarted_again
                .load_user_settings_for(Some(uid))
                .collapse_process_by_default
        );
    }

    /// 用户层（个人字段）同样按 payload 的**键存在性**合并。
    ///
    /// 现场故障：`PUT {"theme":"light"}` 让 `uiLocale` / `agentSkillState` /
    /// `globalMcpServers` 全部回落到默认值（技能被重置、语言偏好被清）。现在只替换
    /// payload 出现的键，显式 `[]` 仍然能清空。
    #[test]
    fn partial_settings_payload_keeps_personal_fields() {
        let _guard = isolate_app_data_dir();
        let uid = "portal:fanwei-partial-2";
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let state = AppState::new();
        state
            .platform_auth
            .set_session(admin_scope_session(uid, false));
        assert!(!state.is_admin_session(), "用例要求非管理员会话");

        let mut seed = UserSettings {
            theme: "dark".into(),
            ..Default::default()
        };
        seed.ui_locale = "zh-CN".into();
        seed.user_nickname = Some("阿伟".into());
        seed.play_sound_on_finish = true;
        seed.agent_skill_state.insert(
            "general".into(),
            std::collections::BTreeMap::from([(
                "docx".into(),
                crate::models::SkillToggle::On,
            )]),
        );
        seed.global_mcp_servers = vec![crate::plugins::manifest::McpServerDecl {
            name: "local-db".into(),
            transport: "stdio".into(),
            command: "db-mcp".into(),
            args: Vec::new(),
            env: Default::default(),
            url: None,
            headers: None,
            ..Default::default()
        }];
        state
            .save_user_settings_for(Some(uid), &seed)
            .expect("seed personal settings");

        // 1. 只带 theme：主题更新，其余个人字段原样保留（uiLocale 不回落 system，
        //    也不该打「uiLocale empty」告警——那条只在显式空值时触发）。
        state
            .update_user_settings_from_json(&serde_json::json!({ "theme": "light" }))
            .expect("partial save");
        let after = state.load_user_settings_for(Some(uid));
        assert_eq!(after.theme, "light");
        assert_eq!(
            after.ui_locale, "zh-CN",
            "未提供 uiLocale 必须保留现值，不得回落 system"
        );
        assert_eq!(after.user_nickname.as_deref(), Some("阿伟"));
        assert!(after.play_sound_on_finish);
        assert_eq!(
            after
                .agent_skill_state
                .get("general")
                .and_then(|toggles| toggles.get("docx")),
            Some(&crate::models::SkillToggle::On)
        );
        assert_eq!(after.global_mcp_servers.len(), 1);
        assert_eq!(after.global_mcp_servers[0].name, "local-db");

        // 2. 显式 `"agentSkillState": {}` 是主动清空 —— 只清这一个字段。
        state
            .update_user_settings_from_json(&serde_json::json!({ "agentSkillState": {} }))
            .expect("clear agent skill state");
        let cleared = state.load_user_settings_for(Some(uid));
        assert!(
            cleared.agent_skill_state.is_empty(),
            "显式空对象必须能清空"
        );
        assert_eq!(cleared.theme, "light");
        assert_eq!(cleared.ui_locale, "zh-CN");
        assert_eq!(cleared.global_mcp_servers.len(), 1);

        // 3. 完整个人字段 payload：正常替换。
        state
            .update_user_settings_from_json(&serde_json::json!({
                "theme": "dark",
                "uiLocale": "en",
                "userNickname": "Bob",
                "playSoundOnFinish": false,
                "agentSkillState": { "general": { "pdf": "on" } },
                "globalMcpServers": []
            }))
            .expect("full personal save");
        let replaced = state.load_user_settings_for(Some(uid));
        assert_eq!(replaced.theme, "dark");
        assert_eq!(replaced.ui_locale, "en");
        assert_eq!(replaced.user_nickname.as_deref(), Some("Bob"));
        assert!(!replaced.play_sound_on_finish);
        assert_eq!(
            replaced
                .agent_skill_state
                .get("general")
                .and_then(|toggles| toggles.get("pdf")),
            Some(&crate::models::SkillToggle::On)
        );
        assert!(
            replaced.global_mcp_servers.is_empty(),
            "显式空数组必须能清空"
        );
    }

    /// 禁用平台技能 → 只改启用集合，**不删本地包**：注册表立即不再列出它，
    /// 缓存里的包留着给再次启用直接复用（不重新下载）。
    #[test]
    fn disabling_platform_skill_keeps_cached_package() {
        use crate::skills::org_sync::{Catalog, RemoteSkill};

        let _guard = isolate_app_data_dir();
        let uid = "portal:org-disable-1";
        let _operator = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let state = AppState::new();
        state
            .platform_auth
            .set_session(admin_scope_session(uid, false));

        // 目录缓存 + 已下载的包 = 平台技能 `travel`。
        let cache = crate::skills::external::org_skills_cache_dir().expect("cache dir");
        let pkg = cache.join("travel");
        std::fs::create_dir_all(&pkg).expect("pkg dir");
        std::fs::write(
            pkg.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\nbody\n",
        )
        .expect("skill md");
        let catalog = Catalog {
            skills: vec![RemoteSkill {
                slug: "travel".into(),
                name: "travel".into(),
                description: String::new(),
                plugin_id: None,
                version: "1.0.0".into(),
                hash: "h1".into(),
                size_bytes: 1,
                activation: "optional".into(),
                library: "org".into(),
                url: "/auth/partner/skills/travel/1.0.0/download".into(),
                avatar_url: String::new(),
                categories: Vec::new(),
                preview: None,
            }],
            catalog_hash: "c1".into(),
            recommended: Vec::new(),
        };
        std::fs::write(
            cache.join(".org_catalog.json"),
            serde_json::to_vec(&catalog).expect("catalog json"),
        )
        .expect("catalog cache");

        let mut seed = UserSettings::default();
        seed.agent_skill_state.insert(
            "general".into(),
            std::collections::BTreeMap::from([(
                "travel".into(),
                crate::models::SkillToggle::On,
            )]),
        );
        state
            .save_user_settings_for(Some(uid), &seed)
            .expect("seed settings");

        // 启用态下注册表里应有这个技能（停用后要能被重扫去掉）。
        let registry = state.skills_for(uid);
        {
            let session = crate::env::SessionEnv::open_local(uid, "org-disable-test")
                .expect("session env");
            let env = session.environment();
            let _bound = crate::env::EnvironmentGuard::enter(session);
            registry.reload_meta_for(uid, env.as_ref()).expect("reload");
        }
        assert!(
            registry.get("travel").is_some(),
            "启用中的平台技能应进注册表"
        );

        // 取消勾选：差集驱动后台重扫注册表，但包不删。
        let mut cleared = seed.clone();
        cleared
            .agent_skill_state
            .insert("general".into(), std::collections::BTreeMap::new());
        state
            .update_user_settings_for_payload(Some(uid), cleared, None)
            .expect("save without the skill");

        let mut dropped = false;
        for _ in 0..150 {
            if registry.get("travel").is_none() {
                dropped = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(dropped, "禁用后注册表不应再列出该平台技能");
        assert!(
            pkg.join("SKILL.md").is_file(),
            "禁用只改启用集合：缓存里的包必须保留（再次启用直接复用）"
        );
    }

    /// 放进 `[auth] admins` 名单的测试账号（独占 uid，避免撞上并发测试）。
    const LISTED_ADMIN: &str = "ops-listed-1";

    /// 临时把某个账号写进 `POINTER_SERVER_ADMIN_ACCOUNTS`，退出作用域时恢复原值。
    ///
    /// 管理员名单每次判定都从环境变量读（无缓存），所以这里改的就是真实生效值。
    struct AdminAccountsEnvGuard {
        prev: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn with_admin_accounts(raw: &str) -> AdminAccountsEnvGuard {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let lock = LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::env::var("POINTER_SERVER_ADMIN_ACCOUNTS").ok();
        std::env::set_var("POINTER_SERVER_ADMIN_ACCOUNTS", raw);
        AdminAccountsEnvGuard { prev, _lock: lock }
    }

    impl Drop for AdminAccountsEnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(value) => std::env::set_var("POINTER_SERVER_ADMIN_ACCOUNTS", value),
                None => std::env::remove_var("POINTER_SERVER_ADMIN_ACCOUNTS"),
            }
        }
    }

    fn admin_scope_session(user_id: &str, is_admin: bool) -> PlatformSession {
        PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: user_id.into(),
                nickname: Some(user_id.into()),
                is_platform_admin: is_admin,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        }
    }

    /// 两个管理员身份各自的回归：平台管理员只跟票走，本地管理员看入口 / 名单 /
    /// standalone 运维会话。
    ///
    /// 同时锁定「收敛」：会话列表、设置视图、平台设置写入、调试设置写入四个调用点
    /// 必须给出同一个答案——这正是修复前会漏掉的组合（能进设置页但看不到别人会话、
    /// 或能进设置页但保存被拒）。
    #[test]
    fn admin_session_converges_across_all_call_sites() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        let standalone = crate::deployment_mode::is_standalone();
        let payload = debug_payload(&state);
        assert_eq!(state.entry, crate::process_entry::ProcessEntry::Server);

        // SSO 会话：`federated_user_id` = provider:subject，票里非管理员。
        state
            .platform_auth
            .set_session(admin_scope_session("dingtalk:union-1", false));
        assert_admin_sites(&state, &payload, false, false, "SSO 会话");

        // 本地密码登录会话：`local_auth` 建会话时票里就是管理员。
        state.platform_auth.set_session(admin_scope_session(
            crate::local_auth::local_user_id(),
            true,
        ));
        assert_admin_sites(
            &state,
            &payload,
            standalone,
            true,
            "本地密码登录（票管理员）",
        );

        // 本地运维会话但票里没标记：standalone 由「本地运维」规则放行，
        // 平台模式不认本地运维会话。
        state.platform_auth.set_session(admin_scope_session(
            crate::local_auth::local_user_id(),
            false,
        ));
        assert_admin_sites(
            &state,
            &payload,
            standalone,
            false,
            "本地运维会话（票非管理员）",
        );

        // `[auth] admins` 名单命中：两种部署模式都算本地管理员，但都不是平台管理员。
        {
            let _env = with_admin_accounts(LISTED_ADMIN);
            state
                .platform_auth
                .set_session(admin_scope_session(LISTED_ADMIN, false));
            assert_admin_sites(&state, &payload, true, false, "名单命中的会话");
        }

        // 票管理员（不在名单里）：平台管理员，服务端壳上不是本地管理员。
        state
            .platform_auth
            .set_session(admin_scope_session("u-1001", true));
        assert_admin_sites(&state, &payload, false, true, "票管理员");

        // 桌面客户端：没有 Web 会话，standalone 下由机主自持；平台模式仍看票。
        // 放在最后：`clear_session` 之后同一管理器不再接受新会话。
        state.platform_auth.clear_session();
        assert_admin_sites(&state, &payload, standalone, false, "桌面端无 Web 会话");
    }

    /// 四个管理员判定调用点必须同时给出同一个答案。
    fn assert_admin_sites(
        state: &AppState,
        payload: &DebugSessionSettings,
        expect_local: bool,
        expect_platform: bool,
        ctx: &str,
    ) {
        let expected = expect_local || expect_platform;
        let uid = state
            .active_platform_auth()
            .platform_user_id()
            .unwrap_or_default();

        // 1. 会话列表可见范围（server / 桌面端 `platform_list_scope` 的表达式）。
        assert_eq!(
            state.is_admin_session(),
            expected,
            "is_admin_session: {ctx}"
        );
        assert_eq!(
            state.is_platform_admin_session(),
            expect_platform,
            "is_platform_admin_session: {ctx}"
        );
        assert_eq!(
            state.is_local_admin_session(),
            expect_local,
            "is_local_admin_session: {ctx}"
        );
        let scope =
            crate::conversation_store::ListScope::from_viewer(state.is_admin_session(), &uid);
        let want_scope = if expected {
            crate::conversation_store::ListScope::All
        } else {
            crate::conversation_store::ListScope::User(uid.clone())
        };
        assert_eq!(scope, want_scope, "会话列表可见范围: {ctx}");

        // 2. 设置视图的两个布尔与写入闸门。
        let view = state.effective_settings_view();
        assert_eq!(
            view.is_platform_admin, expect_platform,
            "is_platform_admin: {ctx}"
        );
        assert_eq!(view.is_local_admin, expect_local, "is_local_admin: {ctx}");
        assert_eq!(view.can_edit_platform, expected, "can_edit_platform: {ctx}");

        // 3. 平台设置写入。
        assert_eq!(
            state
                .update_platform_settings(crate::models::PlatformSettings::default())
                .is_ok(),
            expected,
            "平台设置写入: {ctx}"
        );

        // 4. 调试设置写入。
        assert_eq!(
            state.update_debug_session_settings(payload.clone()).is_ok(),
            expected,
            "调试设置写入: {ctx}"
        );
    }

    /// 真实入口路径：桌面壳声明入口后构造的 `AppState` 默认就是本地管理员，
    /// 不需要任何名单，也不是平台管理员。
    ///
    /// 这里走的是 `AppState::new()` → `process_entry::current()` 的真实装配，
    /// 而不是给实例注入入口；判定读的是进程标记本身。
    #[test]
    fn desktop_process_entry_defaults_to_local_admin() {
        let _guard = isolate_app_data_dir();
        let prev = crate::process_entry::current();
        crate::process_entry::set(crate::process_entry::ProcessEntry::Desktop);
        let state = AppState::new();
        crate::process_entry::set(prev);

        let view = state.effective_settings_view();
        println!(
            "desktop entry (no allowlist): isLocalAdmin={} isPlatformAdmin={} canEditPlatform={}",
            view.is_local_admin, view.is_platform_admin, view.can_edit_platform
        );
        assert!(view.is_local_admin, "桌面壳默认即本地管理员");
        assert!(!view.is_platform_admin, "桌面壳不是平台管理员");
        assert!(view.can_edit_platform, "写入闸门取两者之或");
    }

    /// 设置视图的两个布尔必须分开：桌面壳是本地管理员但不是平台管理员；
    /// 服务端壳的普通用户两者皆 false。
    #[test]
    fn effective_settings_view_separates_platform_and_local_admin() {
        let _guard = isolate_app_data_dir();

        let mut desktop = AppState::new();
        desktop.entry = crate::process_entry::ProcessEntry::Desktop;
        desktop.platform_auth.clear_session();
        let view = desktop.effective_settings_view();
        assert!(view.is_local_admin, "桌面端默认即本地管理员");
        assert!(!view.is_platform_admin, "桌面壳不是平台管理员");
        assert!(view.can_edit_platform, "写入闸门取两者之或");

        let server = AppState::new();
        server
            .platform_auth
            .set_session(admin_scope_session("u-plain-1", false));
        let view = server.effective_settings_view();
        assert!(!view.is_local_admin, "服务端普通用户不是本地管理员");
        assert!(!view.is_platform_admin, "服务端普通用户不是平台管理员");
        assert!(!view.can_edit_platform);
    }

    /// 会话级调试设置的最小可用负载（provider/model 自洽，能过校验）。
    fn debug_payload(state: &AppState) -> DebugSessionSettings {
        let mut debug = DebugSessionSettings::from(&state.effective_settings());
        if debug.providers.is_empty() {
            debug
                .providers
                .push(provider_fixture("qwen", "", Some("user")));
        }
        let mut provider = debug.providers[0].clone();
        provider.id = "session-provider".into();
        provider.name = "Session Provider".into();
        provider.models = vec!["session-chat".into(), "session-worker".into()];
        provider.api_key = "session-secret".into();
        debug.providers = vec![provider];
        debug.active_provider_id = "session-provider".into();
        debug.model = "session-chat".into();
        debug
    }

    #[test]
    fn debug_session_settings_replace_runtime_model_configuration() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        let mut debug = debug_payload(&state);
        debug.temperature = 0.42;
        debug.max_tokens = 4321;
        for modes in debug.agent_mode_llm.values_mut() {
            for config in modes.values_mut() {
                config.provider_id = "session-provider".into();
                config.model = "session-worker".into();
            }
        }
        for config in debug.media_understanding.values_mut() {
            config.provider_id = "session-provider".into();
            config.model = "session-worker".into();
        }
        debug.computer_pipeline_llm.decision = "session-worker".into();
        debug.computer_pipeline_llm.position = "session-worker".into();
        debug.computer_pipeline_llm.verify = "session-worker".into();

        // 非管理员会话（SSO：票非管理员，且不在 `[auth] admins` 名单）必须被拒。
        state
            .platform_auth
            .set_session(admin_scope_session("dingtalk:union-1", false));
        let denied = state
            .update_debug_session_settings(debug.clone())
            .expect_err("non-admin update must be rejected");
        assert!(denied.to_string().contains("platform admins"));
        state.platform_auth.set_session(PlatformSession {
            access_token: "test-admin".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: "test-agent".into(),
            user: PlatformUserSummary {
                id: "test-admin".into(),
                nickname: Some("Test Admin".into()),
                is_platform_admin: true,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        let view = state
            .update_debug_session_settings(debug.clone())
            .expect("debug session update");

        // 会话级调试只更新 platform 内存 providers，不写入 user_settings.json。
        assert_eq!(
            state.platform_config.read().providers[0].id,
            "session-provider"
        );
        assert_eq!(state.platform_config.read().providers.len(), 1);
        // merged 仍来自持久化 user 层（平台默认），未被调试覆盖。
        assert_ne!(view.merged.active_provider_id, "session-provider");
        assert_ne!(view.merged.model, "session-chat");
        // 持久化 user_settings 未被污染：本地默认不再内置平台服务商。
        let persisted = state.load_user_settings();
        assert_eq!(persisted.providers.len(), 0);
        assert!(!persisted
            .providers
            .iter()
            .any(|p| p.id == "session-provider"));
        assert_ne!(persisted.active_provider_id, "session-provider");
    }

    #[test]
    fn get_active_main_task_board_key_skips_child_from_prefix_scan() {
        let state = AppState::new();
        let conv = "conv-active-child";
        seed_running_child_board(&state, conv, "user-1", "sub_task_x");
        assert_eq!(state.get_active_main_task_board_key(conv), None);
    }

    /// Regression: a turn claims its main-board key at `new_turn` and only writes
    /// the board when the agent calls `task_board_init`. If it never does, that
    /// placeholder key used to be returned verbatim, the snapshot came back
    /// empty, and the whole conversation rendered without a board — even with
    /// finished boards sitting in the store (observed on a 17k-message chat).
    #[test]
    fn placeholder_active_key_without_board_falls_back_to_real_board() {
        let state = AppState::new();
        let conv = "conv-placeholder-active";
        let finished = main_turn_task_board_store_key(conv, "user-1");
        state
            .task_board_store
            .apply(
                &finished,
                "init",
                &json!({
                    "goal": "finished board",
                    "items": [{"id": "m1", "title": "A", "status": "done"}]
                }),
            )
            .expect("init finished board");
        let placeholder = main_turn_task_board_store_key(conv, "user-2");
        state.set_active_main_task_board_key(conv, &placeholder);

        assert_eq!(
            state.get_active_main_task_board_key(conv).as_deref(),
            Some(finished.as_str()),
            "an empty placeholder key must not shadow the real board"
        );
    }

    #[test]
    fn prefix_scan_ignores_empty_board_document() {
        let state = AppState::new();
        let conv = "conv-empty-in-scan";
        let real = main_turn_task_board_store_key(conv, "user-1");
        state
            .task_board_store
            .apply(
                &real,
                "init",
                &json!({
                    "goal": "real board",
                    "items": [{"id": "m1", "title": "A", "status": "pending"}]
                }),
            )
            .expect("init real board");
        let empty = main_turn_task_board_store_key(conv, "user-2");
        state
            .task_board_store
            .save_document(&empty, BoardDocument::empty_for_store_key(&empty));

        assert_eq!(
            state.get_active_main_task_board_key(conv).as_deref(),
            Some(real.as_str()),
            "a persisted but empty board must be skipped"
        );
    }

    #[test]
    fn get_active_main_task_board_key_prefers_unfinished_parent_over_child() {
        let state = AppState::new();
        let conv = "conv-parent-wins";
        let turn = "user-1";
        let parent = main_turn_task_board_store_key(conv, turn);
        state
            .task_board_store
            .apply(
                &parent,
                "init",
                &json!({
                    "goal": "parent",
                    "items": [{"id": "m1", "title": "P", "status": "pending"}]
                }),
            )
            .expect("init parent");
        let child = seed_running_child_board(&state, conv, turn, "sub_task_y");
        assert_eq!(
            state.get_active_main_task_board_key(conv).as_deref(),
            Some(parent.as_str())
        );
        assert_ne!(
            state.get_active_main_task_board_key(conv).as_deref(),
            Some(child.as_str())
        );
    }

    #[test]
    fn set_active_main_task_board_key_rejects_child() {
        let state = AppState::new();
        let conv = "conv-reject-child";
        let parent = main_turn_task_board_store_key(conv, "user-1");
        let child = sub_agent_task_board_store_key(&parent, "sub1");
        state.set_active_main_task_board_key(conv, &child);
        assert_eq!(state.get_active_main_task_board_key(conv), None);
    }

    #[test]
    fn terminal_scope_keys_isolate_same_conversation_and_tool_call() {
        let first =
            ToolExecutionScope::new("conv-shared", Some("fork-instance-a"), "tool-call-shared");
        let second =
            ToolExecutionScope::new("conv-shared", Some("fork-instance-b"), "tool-call-shared");

        assert_ne!(first.abort_key(), second.abort_key());
        assert_ne!(first.output_trace_key(), second.output_trace_key());
        assert_ne!(
            first.pending_input_key("request-shared"),
            second.pending_input_key("request-shared")
        );
    }

    #[test]
    fn tool_execution_scope_prefers_sub_then_lead_then_legacy() {
        let from_sub = ToolExecutionScope::from_agent_contexts(
            "conv",
            Some("lead-instance"),
            Some("sub-instance"),
            "tc-1",
        );
        let from_lead =
            ToolExecutionScope::from_agent_contexts("conv", Some("lead-instance"), None, "tc-1");
        let legacy = ToolExecutionScope::from_agent_contexts("conv", None, None, "tc-1");

        assert!(from_sub.abort_key().contains("sub-instance"));
        assert!(!from_sub.abort_key().contains("lead-instance"));
        assert!(from_lead.abort_key().contains("lead-instance"));
        assert!(!from_lead.abort_key().contains("legacy"));
        assert!(legacy.abort_key().contains("legacy"));
        assert_ne!(from_lead.abort_key(), legacy.abort_key());
    }

    #[test]
    fn conversation_cancel_clears_pending_terminal_inputs_for_all_scopes() {
        let state = AppState::new();
        let first = ToolExecutionScope::new("conv-inputs", Some("fork-a"), "tc-a");
        let second = ToolExecutionScope::new("conv-inputs", Some("fork-b"), "tc-b");
        let other = ToolExecutionScope::new("conv-other", Some("fork-a"), "tc-a");
        let (tx_a, rx_a) = std::sync::mpsc::channel();
        let (tx_b, rx_b) = std::sync::mpsc::channel();
        let (tx_other, rx_other) = std::sync::mpsc::channel();

        state.register_terminal_input_wait(first, "req-a".into(), tx_a);
        state.register_terminal_input_wait(second, "req-b".into(), tx_b);
        state.register_terminal_input_wait(other, "req-other".into(), tx_other);

        state.cancel("conv-inputs");

        assert!(matches!(
            rx_a.try_recv(),
            Ok(crate::tools::terminal::TerminalInputResolution::Cancelled)
        ));
        assert!(matches!(
            rx_b.try_recv(),
            Ok(crate::tools::terminal::TerminalInputResolution::Cancelled)
        ));
        assert!(rx_other.try_recv().is_err());
    }

    #[test]
    fn conversation_cancel_aborts_every_terminal_scope() {
        let state = AppState::new();
        let first = ToolExecutionScope::new("conv-cancel", Some("fork-a"), "tool-call");
        let second = ToolExecutionScope::new("conv-cancel", Some("fork-b"), "tool-call");
        let unrelated = ToolExecutionScope::new("conv-other", Some("fork-a"), "tool-call");
        let first_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let second_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let unrelated_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

        state.register_terminal_abort_flag(first, first_flag.clone());
        state.register_terminal_abort_flag(second, second_flag.clone());
        state.register_terminal_abort_flag(unrelated, unrelated_flag.clone());

        assert!(state.abort_terminal_command("conv-cancel", None));
        assert!(first_flag.load(Ordering::SeqCst));
        assert!(second_flag.load(Ordering::SeqCst));
        assert!(!unrelated_flag.load(Ordering::SeqCst));
    }

    #[test]
    fn soft_cancel_keeps_background_jobs_and_skips_terminal_abort() {
        use crate::chat_service::job_supervisor::{JobCaller, JobKind, JobKindSubagent, JobStatus};
        use tokio_util::sync::CancellationToken;

        let state = AppState::new();
        let conv = "conv-soft";
        let job_token = CancellationToken::new();
        let job_id = state.jobs.register(
            conv,
            JobKind::Subagent(JobKindSubagent {
                tool_call_id: "tc".into(),
                message_id: "m".into(),
                agent_id: "explore".into(),
                title: "t".into(),
                agent_instance_id: "inst".into(),
            }),
            job_token.clone(),
            "run-soft",
            Vec::new(),
        );
        state.jobs.mark_running(&job_id);

        let scope = ToolExecutionScope::new(conv, None, "tc-term");
        let abort_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        state.register_terminal_abort_flag(scope, abort_flag.clone());

        state.cancel_with_options(conv, false);

        assert!(!job_token.is_cancelled());
        assert!(!abort_flag.load(Ordering::SeqCst));
        assert_eq!(state.jobs.running_count_for_conversation(conv), 1);
        assert_eq!(
            state.jobs.list(conv, false, JobCaller::Lead)[0].status,
            JobStatus::Running.as_str()
        );

        state.cancel_with_options(conv, true);
        assert!(job_token.is_cancelled());
        assert!(abort_flag.load(Ordering::SeqCst));
    }

    /// 取消一次运行只能释放**自己会话**的等待者。
    ///
    /// 回归：三张等待表曾经是扁平 map + 整表 `drain()`，停 A 会话会把 B 会话正在
    /// 等的 ask_user 判成「已取消」、把 B 的审批弹窗判成拒绝、把 B 的屏幕选择判成
    /// 已停止生成。
    #[tokio::test]
    async fn cancel_releases_only_its_own_conversation_waiters() {
        use tokio::sync::oneshot::error::TryRecvError;

        let state = AppState::new();

        let (a_ask_tx, mut a_ask_rx) = tokio::sync::oneshot::channel();
        insert_scoped_waiter(&mut state.ask_user_pending.lock(), "conv-a", "tc-a", a_ask_tx);
        let (b_ask_tx, mut b_ask_rx) = tokio::sync::oneshot::channel();
        insert_scoped_waiter(&mut state.ask_user_pending.lock(), "conv-b", "tc-b", b_ask_tx);

        let (a_approve_tx, mut a_approve_rx) = tokio::sync::oneshot::channel();
        insert_scoped_waiter(&mut state.approvals.lock(), "conv-a", "tc-a", a_approve_tx);
        let (b_approve_tx, mut b_approve_rx) = tokio::sync::oneshot::channel();
        insert_scoped_waiter(&mut state.approvals.lock(), "conv-b", "tc-b", b_approve_tx);

        let (a_pick_tx, mut a_pick_rx) = tokio::sync::oneshot::channel();
        state.monitor_picks.lock().insert(wait_scope("conv-a"), a_pick_tx);
        let (b_pick_tx, mut b_pick_rx) = tokio::sync::oneshot::channel();
        state.monitor_picks.lock().insert(wait_scope("conv-b"), b_pick_tx);

        state.cancel_with_options("conv-a", false);

        // A 会话：三个等待者都被释放（ask_user 的 sender 被丢弃、审批判拒绝、屏幕选择判停止）。
        assert!(matches!(a_ask_rx.try_recv(), Err(TryRecvError::Closed)));
        assert_eq!(a_approve_rx.try_recv(), Ok(false));
        assert!(a_pick_rx.try_recv().is_ok(), "A 会话的屏幕选择应被释放");

        // B 会话：一个都不许动。
        assert!(
            matches!(b_ask_rx.try_recv(), Err(TryRecvError::Empty)),
            "B 会话的 ask_user 不该被 A 的取消摘掉"
        );
        assert!(
            matches!(b_approve_rx.try_recv(), Err(TryRecvError::Empty)),
            "B 会话的审批不该被 A 的取消判成拒绝"
        );
        assert!(
            matches!(b_pick_rx.try_recv(), Err(TryRecvError::Empty)),
            "B 会话的屏幕选择不该被 A 的取消摘掉"
        );
    }

    #[tokio::test]
    async fn file_write_locks_serialize_same_canonical_path() {        let manager = Arc::new(FileWriteLockManager::default());
        let tmp = tempfile::tempdir().expect("tmp");
        let path = tmp.path().join("same.txt");
        std::fs::write(&path, "seed").expect("seed");
        let aliases = [path.clone(), tmp.path().join(".").join("same.txt")];
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        let ctx = lock_ctx(tmp.path());

        for path in aliases {
            let manager = manager.clone();
            let active = active.clone();
            let peak = peak.clone();
            let ctx = ctx.clone();
            tasks.push(tokio::spawn(async move {
                let (_guard, _, _) = manager.lock_path(&ctx, &path).await.expect("lock");
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for task in tasks {
            task.await.expect("task");
        }

        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn file_write_lock_normalizes_missing_target_from_canonical_parent() {
        let manager = FileWriteLockManager::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let direct = tmp.path().join("future.txt");
        let alias = tmp.path().join(".").join("future.txt");
        let ctx = lock_ctx(tmp.path());

        let (first_guard, _, first_key) = manager
            .lock_path(&ctx, &direct)
            .await
            .expect("first lock");
        drop(first_guard);
        let (_second_guard, _, second_key) = manager
            .lock_path(&ctx, &alias)
            .await
            .expect("second lock");

        assert_eq!(first_key, second_key);
        assert!(first_key.is_absolute());
        assert!(first_key.ends_with("future.txt"));
    }

    #[tokio::test]
    async fn file_write_lock_rejects_parent_dir_components_for_missing_target() {
        let manager = FileWriteLockManager::default();
        let tmp = tempfile::tempdir().expect("tmp");
        let nested = tmp.path().join("nested");
        std::fs::create_dir_all(&nested).expect("nested");
        let sneaky = nested.join("..").join("..").join("outside.txt");
        let ctx = lock_ctx(tmp.path());

        let err = manager
            .lock_path(&ctx, &sneaky)
            .await
            .expect_err("parent components must not bypass lock normalization");
        let message = format!("{err:#}");
        assert!(
            message.contains("非法组件") || message.contains("无法"),
            "unexpected error: {message}"
        );
    }

    #[tokio::test]
    async fn file_write_locks_allow_different_canonical_paths_to_overlap() {
        let manager = Arc::new(FileWriteLockManager::default());
        let tmp = tempfile::tempdir().expect("tmp");
        let paths = [tmp.path().join("first.txt"), tmp.path().join("second.txt")];
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        let ctx = lock_ctx(tmp.path());

        for path in paths {
            let manager = manager.clone();
            let active = active.clone();
            let peak = peak.clone();
            let barrier = barrier.clone();
            let ctx = ctx.clone();
            tasks.push(tokio::spawn(async move {
                let (_guard, _, _) = manager.lock_path(&ctx, &path).await.expect("lock");
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                barrier.wait().await;
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for task in tasks {
            task.await.expect("task");
        }

        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    /// 同一文件的两种写法在会话环境里必须算出同一把锁。
    ///
    /// 容器档位下锁键是环境命名空间里的路径：存库形态 `data:workspaces/x/a.txt`
    /// 与绝对路径 `<data_root>/workspaces/x/a.txt` 指向同一个文件。按宿主
    /// `exists()` / `canonicalize()` 算键时 guest 路径在宿主上不存在，两种写法会
    /// 各走一条父目录回退路径，算成两把锁——并发写同一个文件就不互斥。
    #[tokio::test]
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    async fn file_write_lock_keys_stored_and_absolute_spellings_together() {
        let manager = FileWriteLockManager::default();
        let root = tempfile::tempdir().expect("tmp");
        let home = root.path().join("home");
        let data = root.path().join("data");
        let workspace = data.join("workspaces").join("x");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let session =
            crate::env::SessionEnv::open_roots("test", &home, &data, &workspace).expect("session");
        let ctx =
            crate::session_ctx::SessionCtx::new(session.environment(), "test", "", &workspace);
        let absolute = workspace.join("a.txt");
        std::fs::write(&absolute, "seed").expect("seed");

        let (_, _, from_stored) = manager
            .lock_path(&ctx, std::path::Path::new("data:workspaces/x/a.txt"))
            .await
            .expect("stored spelling");
        let (_, _, from_absolute) = manager
            .lock_path(&ctx, &absolute)
            .await
            .expect("absolute spelling");
        assert_eq!(
            from_stored, from_absolute,
            "同一文件的两种写法必须落到同一把锁"
        );
        assert!(from_stored.is_absolute(), "{}", from_stored.display());
    }

    /// 准备一个专家插件（含 demo-skill / demo-agent / demo_hello 工具）并扫描。
    fn write_expert_plugin_fixture(state: &AppState, env: &Arc<dyn crate::env::Environment>, plugin_id: &str) {
        let plugins_dir = crate::plugins::user_plugins_dir(env.as_ref()).expect("plugins dir");
        let dir = crate::plugins::activation::write_example_plugin(&plugins_dir, plugin_id)
            .expect("write example plugin");
        let manifest_path = dir.join("pointer-plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path)
            .expect("read manifest")
            .replace(
                "description = \"P1 验收示例插件\"",
                "description = \"P1 验收示例插件\"\n\n[metadata]\nexpertType = \"agent\"",
            );
        std::fs::write(&manifest_path, manifest).expect("write expert manifest");
        state.plugins.scan_bound().expect("scan");
    }

    /// 回合级 override（cron 任务配置）是唯一事实源：不读 / 不消费 / 不写会话
    /// summons；override 专家临时登记进 `summoned_expert_ids`；回合结束还原
    /// overlay 并释放运行时。
    #[test]
    fn turn_summons_override_does_not_pollute_session_summons() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugin_id = "com.example.turn-override-expert";
        write_expert_plugin_fixture(&state, &env, plugin_id);

        let conv = "conv-turn-override";
        state.set_session_summons(
            conv,
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some("session.expert".into()),
                skill_ids: vec!["session-skill".into()],
            },
        );
        let applied = state.apply_session_summons(
            conv,
            crate::platform_auth::LOCAL_USER_ID,
            state.skills(),
            state.agents(),
            &env,
            Some(&crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec![" job-skill ".into(), "job-skill".into()],
            }),
        );

        // override 生效：专家来自任务配置，显式技能来自 override（规范化去重）。
        assert_eq!(applied.expert_id.as_deref(), Some(plugin_id));
        assert_eq!(applied.lead_agent_id.as_deref(), Some("general"));
        assert_eq!(applied.explicit_skill_ids, vec!["job-skill".to_string()]);
        assert!(applied.skills.get("demo-skill").is_some());
        assert!(applied.skill_ids.contains(&"demo-skill".to_string()));
        // 临时登记：summoned_expert_ids 同时含 override 专家与会话召唤专家。
        let summoned = state.summoned_expert_ids();
        assert!(summoned.contains(plugin_id));
        assert!(summoned.contains("session.expert"));
        // 会话 summons 未被读取 / 消费 / 改写。
        let session = state.session_summons(conv);
        assert_eq!(session.expert_id.as_deref(), Some("session.expert"));
        assert_eq!(session.skill_ids, vec!["session-skill".to_string()]);
        // overlay 写入的是 override 专家的技能。
        let uid = crate::platform_auth::LOCAL_USER_ID;
        assert!(state
            .skill_store
            .for_conversation(uid, conv)
            .get("demo-skill")
            .is_some());
        // 召唤即加载 override 专家的 sidecar 工具。
        assert!(state.tools.get_def("demo_hello").is_some());

        // 回合结束：还原 overlay + 注销临时登记 + 释放专家运行时。
        let snapshot = applied.override_snapshot.expect("override snapshot");
        state.restore_turn_summons_override(snapshot);
        assert!(state.skill_store.conversation_overlay(conv).is_none());
        assert!(state.agent_store.conversation_overlay(conv).is_none());
        assert!(state.turn_summons_overrides.lock().is_empty());
        assert!(!state.summoned_expert_ids().contains(plugin_id));
        assert!(state.summoned_expert_ids().contains("session.expert"));
        assert!(
            state.tools.get_def("demo_hello").is_none(),
            "override 专家运行时应在回合结束后释放"
        );
        // 会话 summons 仍未被消费。
        let session = state.session_summons(conv);
        assert_eq!(session.expert_id.as_deref(), Some("session.expert"));
        assert_eq!(session.skill_ids, vec!["session-skill".to_string()]);
    }

    /// 空 override：不召唤专家（即使会话 summon 了专家），也不读取 / 消费会话 summons。
    #[test]
    fn turn_summons_override_empty_ignores_session_summons() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = AppState::new();
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugin_id = "com.example.turn-empty-expert";
        write_expert_plugin_fixture(&state, &env, plugin_id);

        let conv = "conv-turn-empty";
        state.set_session_summons(
            conv,
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec!["session-skill".into()],
            },
        );
        let applied = state.apply_session_summons(
            conv,
            crate::platform_auth::LOCAL_USER_ID,
            state.skills(),
            state.agents(),
            &env,
            Some(&crate::chat_service::app_state::SessionSummons::default()),
        );
        assert!(applied.expert_id.is_none());
        assert!(applied.lead_agent_id.is_none());
        assert!(applied.explicit_skill_ids.is_empty());
        assert!(applied.skills.get("demo-skill").is_none());
        assert!(applied.override_snapshot.is_some());
        assert!(state.skill_store.conversation_overlay(conv).is_none());
        assert!(state.agent_store.conversation_overlay(conv).is_none());
        assert!(
            state.tools.get_def("demo_hello").is_none(),
            "空 override 不应激活专家运行时"
        );
        assert!(
            state.turn_summons_overrides.lock().is_empty(),
            "空 override 不登记临时召唤"
        );
        // 会话 summons 原样保留（专家选择 + 一次性技能引用都未被消费）。
        let session = state.session_summons(conv);
        assert_eq!(session.expert_id.as_deref(), Some(plugin_id));
        assert_eq!(session.skill_ids, vec!["session-skill".to_string()]);
    }

    /// 回合结束（guard Drop）恢复进入 override 前的会话 overlay。
    #[test]
    fn turn_summons_override_guard_restores_previous_overlay() {
        let _guard = isolate_app_data_dir();
        let _plugins_home = isolate_plugins_home();
        let state = std::sync::Arc::new(AppState::new());
        let env = crate::env::require_session()
            .expect("bound session")
            .environment();
        let plugin_id = "com.example.turn-guard-expert";
        write_expert_plugin_fixture(&state, &env, plugin_id);

        let conv = "conv-turn-guard";
        state.set_session_summons(
            conv,
            crate::chat_service::app_state::SessionSummons {
                expert_id: Some(plugin_id.to_string()),
                skill_ids: vec![],
            },
        );
        let session_applied = state.apply_session_summons(
            conv,
            crate::platform_auth::LOCAL_USER_ID,
            state.skills(),
            state.agents(),
            &env,
            None,
        );
        let session_overlay = state
            .skill_store
            .conversation_overlay(conv)
            .expect("session overlay installed");
        assert!(std::sync::Arc::ptr_eq(
            &session_overlay,
            &session_applied.skills
        ));

        // override 回合（空 override）→ 回合内 overlay 被清。
        let applied = state.apply_session_summons(
            conv,
            crate::platform_auth::LOCAL_USER_ID,
            state.skills(),
            state.agents(),
            &env,
            Some(&crate::chat_service::app_state::SessionSummons::default()),
        );
        assert!(state.skill_store.conversation_overlay(conv).is_none());
        assert!(state.agent_store.conversation_overlay(conv).is_none());

        // guard Drop = 回合结束（成功 / 错误 / 取消都走这里）：恢复原 overlay。
        let guard = crate::chat_service::app_state::TurnSummonsOverrideGuard::new(
            state.clone(),
            applied.override_snapshot.expect("override snapshot"),
        );
        drop(guard);
        let restored = state
            .skill_store
            .conversation_overlay(conv)
            .expect("session overlay restored");
        assert!(std::sync::Arc::ptr_eq(&restored, &session_overlay));
        assert!(state
            .agent_store
            .conversation_overlay(conv)
            .is_some());
        assert!(state.turn_summons_overrides.lock().is_empty());
    }
}

#[cfg(test)]
mod automation_execution_auth_tests {
    use super::AppState;
    use crate::local_auth::{create_local_auth_manager, empty_local_credentials};
    use crate::platform_auth::PlatformLoginCredentials;
    use crate::test_support::isolate_app_data_dir;
    use crate::web_request_auth::{WebSessionAuth, WebSessionAuthKind};

    #[test]
    fn automation_execution_auth_returns_local_session_without_platform_llm_keys() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        let auth = create_local_auth_manager();
        let creds = empty_local_credentials();
        assert!(!crate::platform_auth::credentials_have_llm_keys(&creds));
        state.set_automation_web_session(Some(WebSessionAuth {
            kind: WebSessionAuthKind::Local,
            auth,
            creds,
        }));
        let got = state
            .automation_execution_auth()
            .expect("local session should be usable for headless runs");
        assert_eq!(got.kind, WebSessionAuthKind::Local);
    }

    #[test]
    fn automation_execution_auth_skips_platform_session_without_llm_keys() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        state.set_automation_web_session(Some(WebSessionAuth {
            kind: WebSessionAuthKind::Platform,
            auth: state.platform_auth.clone(),
            creds: PlatformLoginCredentials::default(),
        }));
        assert!(state.automation_execution_auth().is_none());
    }
}

/// 用户级运行时设置（终端环境 / 并行上限）的读写同源回归测试。
///
/// 桌面端没有线程内会话用户（Web 请求才有），身份来自平台登录态；
/// 这些用例不进入 `SessionUserIdGuard`，等价于桌面端 `get_settings` /
/// `update_user_settings` 的调用现场。
#[cfg(test)]
mod user_runtime_settings_tests {
    use super::AppState;
    use crate::models::{UserRuntimeOverlay, UserSettings};
    use crate::platform_auth::{PlatformSession, PlatformUserSummary};
    use crate::test_support::isolate_app_data_dir;

    /// 桌面端等价现场：进程级平台登录态已就绪，但没有线程内会话用户。
    fn desktop_state(user_id: &str) -> AppState {
        let state = AppState::new();
        state.platform_auth.set_session(PlatformSession {
            access_token: "test-access".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: "test-agent".into(),
            user: PlatformUserSummary {
                id: user_id.into(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        state
    }

    fn user_settings_json(uid: &str) -> serde_json::Value {
        let path = crate::user_tree::UserTree::open(uid, "")
            .expect("user tree")
            .path_in_home(std::path::Path::new(".pointer/settings.json"))
            .expect("settings path");
        let raw = std::fs::read_to_string(&path).expect("user settings");
        serde_json::from_str(&raw).expect("user settings json")
    }

    /// 读取侧：桌面端（无线程内会话用户）也要读回自己那份覆盖，
    /// 而不是全局文件里被清空后的默认值。
    #[test]
    fn settings_view_reads_overlay_without_session_thread_local() {
        let _guard = isolate_app_data_dir();
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let state = desktop_state("desk-user");
        crate::storage::save_user_runtime_overlay(
            "desk-user",
            &UserRuntimeOverlay {
                terminal_env_overrides: Some(
                    [("POINTER_TEST".to_string(), "1".to_string())]
                        .into_iter()
                        .collect(),
                ),
                max_parallel_tool_calls: Some(3),
                max_parallel_sub_agents: Some(2),
            },
        )
        .expect("save overlay");

        // 无 thread-local：身份由入口层解析后**显式传入**（库内不再回落身份）。
        let view = state.effective_settings_view_for(Some("desk-user"));
        assert_eq!(view.user.max_parallel_tool_calls, Some(3));
        assert_eq!(view.user.max_parallel_sub_agents, Some(2));
        assert_eq!(
            view.user.terminal_env_overrides.get("POINTER_TEST"),
            Some(&"1".to_string())
        );
        // 合并后的运行时设置同样带上覆盖值（终端/并行实际取这里）。
        assert_eq!(view.merged.max_parallel_tool_calls, Some(3));
        assert_eq!(view.merged.max_parallel_sub_agents, Some(2));
        let overlay_path = crate::user_tree::UserTree::open("desk-user", "")
            .expect("user tree")
            .path_in_home(std::path::Path::new(".pointer/runtime.json"))
            .expect("overlay path");
        assert!(overlay_path.is_file(), "{}", overlay_path.display());
    }

    /// 写入侧：桌面端保存落到该用户 `home/.pointer/runtime.json`，全局文件不再保存这些项，
    /// 并且立刻能读回（保存不再静默丢失）。
    ///
    /// 桌面端的正常现场是**本地管理员**：特权运行时设置（终端环境变量）与共享层
    /// 字段（并行上限）都只有管理员能写。这里不塞票管理员标记，靠桌面壳本身拿到
    /// 管理员身份——正是本轮拆分的口径。
    #[test]
    fn desktop_save_writes_user_overlay_and_reads_back() {
        let guard = isolate_app_data_dir();
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        // 桌面端入口的等价写法：操作者由入口显式赋值（库内不再回落进程级登录态）。
        let _operator = crate::session_user_env::SessionUserIdGuard::enter("desk-user".to_string());
        let mut state = desktop_state("desk-user");
        state.entry = crate::process_entry::ProcessEntry::Desktop;
        assert!(state.is_local_admin_session(), "桌面端本机管理员现场");
        assert!(
            !state.is_platform_admin_session(),
            "桌面壳不是平台管理员"
        );

        let mut incoming = UserSettings::default();
        incoming
            .terminal_env_overrides
            .insert("POINTER_TEST".into(), "1".into());
        incoming.max_parallel_tool_calls = Some(3);
        incoming.max_parallel_sub_agents = Some(2);

        let view = state.update_user_settings(incoming).expect("save settings");
        assert_eq!(
            view.user.terminal_env_overrides.get("POINTER_TEST"),
            Some(&"1".to_string())
        );
        // 并行上限归共享层：用户文件里不再有它，读回的视图从共享层合并出来。
        assert_eq!(view.user.max_parallel_tool_calls, Some(3));
        assert_eq!(view.user.max_parallel_sub_agents, Some(2));
        assert_eq!(view.merged.max_parallel_tool_calls, Some(3));
        assert_eq!(view.merged.max_parallel_sub_agents, Some(2));

        // 覆盖文件按用户落盘：终端环境变量写进 runtime.json，并行上限不写
        let overlay = crate::storage::load_user_runtime_overlay("desk-user");
        assert_eq!(
            overlay
                .terminal_env_overrides
                .as_ref()
                .and_then(|m| m.get("POINTER_TEST")),
            Some(&"1".to_string())
        );
        assert_eq!(overlay.max_parallel_tool_calls, None);
        assert_eq!(overlay.max_parallel_sub_agents, None);

        // 该用户的 settings.json 不含这三项，系统目录也不再写这份文件
        let doc = user_settings_json("desk-user");
        assert!(!guard.dir().join("user_settings.json").exists());
        assert!(
            doc.get("maxParallelToolCalls").is_none(),
            "global file must not keep maxParallelToolCalls: {doc}"
        );
        assert!(
            doc.get("maxParallelSubAgents").is_none(),
            "global file must not keep maxParallelSubAgents: {doc}"
        );
        let env_overrides = doc
            .get("terminalEnvOverrides")
            .and_then(|v| v.as_object())
            .map(|o| o.len())
            .unwrap_or(0);
        assert_eq!(env_overrides, 0, "global file must not keep env overrides");

        // 再读一次（等价 get_settings）仍然读得回终端覆盖；
        // 并行上限从共享层合并进来。
        let reread = state.effective_settings_view();
        assert_eq!(
            reread.user.terminal_env_overrides.get("POINTER_TEST"),
            Some(&"1".to_string())
        );
        assert_eq!(reread.merged.max_parallel_tool_calls, Some(3));
    }

    /// 系统目录里的旧 `user_settings.json` 不再被读进来，也不会变成该用户的覆盖。
    #[test]
    fn desktop_read_ignores_system_user_settings() {
        let guard = isolate_app_data_dir();
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let state = desktop_state("desk-user");

        let mut legacy = UserSettings::default();
        legacy
            .terminal_env_overrides
            .insert("POINTER_TEST".into(), "legacy".into());
        legacy.max_parallel_tool_calls = Some(5);
        std::fs::write(
            guard.dir().join("user_settings.json"),
            serde_json::to_vec_pretty(&legacy).expect("legacy json"),
        )
        .expect("write legacy system settings");

        let view = state.effective_settings_view();
        assert_eq!(view.user.max_parallel_tool_calls, None);
        assert!(!view
            .user
            .terminal_env_overrides.contains_key("POINTER_TEST"));

        let overlay = crate::storage::load_user_runtime_overlay("desk-user");
        assert_eq!(overlay.max_parallel_tool_calls, None);
        let overlay_path = crate::user_tree::UserTree::open("desk-user", "")
            .expect("user tree")
            .path_in_home(std::path::Path::new(".pointer/runtime.json"))
            .expect("overlay path");
        assert!(!overlay_path.is_file(), "{}", overlay_path.display());
    }

    /// 消费侧：显式传 uid 时拿到该用户的运行时覆盖；不传时与 `effective_settings()`
    /// 完全一致（后台线程不传 uid 的旧行为不变）。
    #[test]
    fn effective_settings_for_applies_explicit_user_overlay() {
        let _guard = isolate_app_data_dir();
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let state = desktop_state("desk-user");
        crate::storage::save_user_runtime_overlay(
            "conv-user",
            &UserRuntimeOverlay {
                terminal_env_overrides: Some(
                    [("POINTER_CONV_USER".to_string(), "1".to_string())]
                        .into_iter()
                        .collect(),
                ),
                max_parallel_tool_calls: Some(3),
                max_parallel_sub_agents: Some(2),
            },
        )
        .expect("save overlay");

        let for_user = state.effective_settings_for(Some("conv-user"));
        assert_eq!(for_user.max_parallel_tool_calls, Some(3));
        assert_eq!(for_user.max_parallel_sub_agents, Some(2));
        assert_eq!(
            for_user.terminal_env_overrides.get("POINTER_CONV_USER"),
            Some(&"1".to_string())
        );
        // 消费侧（并行上限）取到的就是这份
        let limits = crate::tools::parallel::ParallelLimits::from_settings(&for_user);
        assert_eq!(limits.max_parallel_sub_agents, 2);

        // 别的用户拿不到
        let other = state.effective_settings_for(Some("someone-else"));
        assert!(!other
            .terminal_env_overrides.contains_key("POINTER_CONV_USER"));

        // 无 uid：与 effective_settings() 逐字段一致（行为不变）
        let without = state.effective_settings_for(None);
        assert_eq!(
            serde_json::to_value(&without).expect("json"),
            serde_json::to_value(state.effective_settings()).expect("json")
        );
    }

    /// 会话级解析：uid 从会话行取，不依赖 thread-local（阻塞线程上为空）。
    #[test]
    fn effective_settings_for_session_uses_conversation_owner() {
        let _guard = isolate_app_data_dir();
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let state = desktop_state("desk-user");
        crate::storage::save_user_runtime_overlay(
            "conv-owner",
            &UserRuntimeOverlay {
                terminal_env_overrides: Some(
                    [("POINTER_CONV_OWNER".to_string(), "1".to_string())]
                        .into_iter()
                        .collect(),
                ),
                max_parallel_tool_calls: Some(4),
                max_parallel_sub_agents: Some(6),
            },
        )
        .expect("save overlay");

        let conversation_id = "conv-runtime-uid-test";
        state
            .session_index
            .set_session_user_id(conversation_id, "conv-owner")
            .expect("set session user");

        let settings = state.effective_settings_for_session(conversation_id);
        assert_eq!(settings.max_parallel_tool_calls, Some(4));
        assert_eq!(settings.max_parallel_sub_agents, Some(6));
        assert_eq!(
            settings.terminal_env_overrides.get("POINTER_CONV_OWNER"),
            Some(&"1".to_string())
        );
    }

    /// 空身份 fail-closed：没有归属时读设置只拿默认值，写设置直接报错。
    /// 桌面端由入口层显式赋值（`SessionUserIdGuard`），库内不再回落「本地操作者」。
    #[test]
    fn settings_fail_closed_without_owner() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        assert_eq!(
            state.runtime_settings_user_id(),
            None,
            "没有显式身份时不得猜一个归属用户"
        );

        let view = state.effective_settings_view_for(None);
        assert!(view.user.providers.is_empty());

        assert!(
            state
                .save_user_settings_for(None, &UserSettings::default())
                .is_err(),
            "save without owner must fail"
        );
        assert!(
            state
                .update_user_settings_for(None, UserSettings::default())
                .is_err(),
            "update without owner must fail"
        );
    }
}

#[cfg(test)]
mod skills_ui_bind_tests {
    use super::AppState;
    use crate::platform_auth::{PlatformSession, PlatformUserSummary};
    use crate::test_support::isolate_app_data_dir;

    /// 撤掉本模块设置的进程级 `POINTER_SERVER_SKILLS_DIR`（app data 的隔离由
    /// `isolate_app_data_dir` 负责）。
    struct ServerSkillsDirEnvGuard;

    impl Drop for ServerSkillsDirEnvGuard {
        fn drop(&mut self) {
            std::env::remove_var("POINTER_SERVER_SKILLS_DIR");
        }
    }

    fn desktop_state(user_id: &str) -> AppState {
        let state = AppState::new();
        state.platform_auth.set_session(PlatformSession {
            access_token: "test-access".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: "test-agent".into(),
            user: PlatformUserSummary {
                id: user_id.into(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        state
    }

    fn write_minimal_skill(root: &std::path::Path, name: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("skill dir");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: ui bind test\n---\n\nbody\n"),
        )
        .expect("skill md");
    }

    #[test]
    fn skills_for_ui_lists_system_skills_after_bind() {
        let _env = ServerSkillsDirEnvGuard;
        let guard = isolate_app_data_dir();
        let install = guard.dir().join("install-skills");
        write_minimal_skill(&install, "ui-bind-demo");
        // SAFETY: test-only; `ServerSkillsDirEnvGuard` removes it on drop.
        unsafe {
            std::env::set_var("POINTER_SERVER_SKILLS_DIR", &install);
        }
        // Same path as pointer-server boot: sync install tree → `{app_data}/skills`.
        crate::skills::external::install_deploy_bundled_skills()
            .expect("sync install skills into app_data");

        let state = desktop_state("skills-ui-user");
        // Boot-time reload has no user env → demo skill not in registry yet.
        assert!(
            state.skills().get("ui-bind-demo").is_none(),
            "boot registry must not see install skills without user env"
        );

        let listed = state
            .skills_for_ui(true)
            .expect("settings skills list after bind");
        assert!(
            listed.iter().any(|s| s.id == "ui-bind-demo"),
            "expected ui-bind-demo in {listed:?}"
        );
    }

    /// 设置页的「读」必须和「写」落在同一个用户上。
    ///
    /// 桌面 IPC 线程没有 `SessionUserIdGuard`：读侧若回落到空身份，就会拿
    /// `UserSettings::default()`，写进去的 `agentSkillState` 永远看不到——
    /// 表现就是「点启用没反应」。
    #[test]
    fn skills_for_ui_false_reads_cache_true_rescans() {
        let _env = ServerSkillsDirEnvGuard;
        let guard = isolate_app_data_dir();
        let install = guard.dir().join("install-skills-cache");
        write_minimal_skill(&install, "cache-a");
        // SAFETY: test-only; `ServerSkillsDirEnvGuard` removes it on drop.
        unsafe {
            std::env::set_var("POINTER_SERVER_SKILLS_DIR", &install);
        }
        crate::skills::external::install_deploy_bundled_skills()
            .expect("sync install skills into app_data");

        let state = desktop_state("skills-ui-cache-user");
        let first = state.skills_for_ui(false).expect("initial list");
        assert!(first.iter().any(|s| s.id == "cache-a"), "{first:?}");

        let system_dir = crate::skills::external::system_skills_dir().expect("system dir");
        write_minimal_skill(&system_dir, "cache-b");

        let cached = state.skills_for_ui(false).expect("cached list");
        assert!(
            !cached.iter().any(|s| s.id == "cache-b"),
            "false 应直接读缓存: {cached:?}"
        );
        let forced = state.skills_for_ui(true).expect("forced list");
        assert!(
            forced.iter().any(|s| s.id == "cache-b"),
            "true 应强制重扫看到新技能: {forced:?}"
        );
    }

    #[test]
    fn plugin_views_use_host_settings_env_for_container_tier() {
        let _guard = isolate_app_data_dir();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let uid = "plugin-views-host-env-user";
        let state = desktop_state(uid);
        let layout = crate::user_data_paths::ensure_user_layout(
            uid,
            "settings",
            crate::env::skill_bucket_mode_for_user(uid),
        )
        .expect("user layout");
        let dir = layout
            .home
            .join(".pointer/plugins/user/com.example.views-expert");
        std::fs::create_dir_all(dir.join("skills/demo-skill")).expect("plugin dir");
        std::fs::write(
            dir.join("pointer-plugin.toml"),
            r#"[plugin]
id = "com.example.views-expert"
name = "Views Expert"
version = "1.0.0"
api_version = "v1"

[skills]
path = "skills/"

[metadata]
expertType = "agent"
"#,
        )
        .expect("manifest");
        std::fs::write(
            dir.join("skills/demo-skill/SKILL.md"),
            "---\nname: demo-skill\ndescription: 专家技能描述\n---\n\n正文\n",
        )
        .expect("skill md");

        let view = state
            .plugin_list_views()
            .into_iter()
            .find(|v| v.plugin_id == "com.example.views-expert")
            .expect("expert view");
        assert_eq!(view.skills.len(), 1, "{view:?}");
        assert_eq!(view.skills[0].id, "demo-skill");
    }

    #[test]
    fn effective_skill_ids_for_ui_reads_logged_in_user_settings() {
        let _guard = isolate_app_data_dir();
        let uid = "ui-effective-skills-user";
        let state = desktop_state(uid);
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "pptx".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        // 模拟 Tauri IPC 线程：本线程没有任何身份绑定。
        assert!(
            crate::session_user_env::current_identity().is_none(),
            "test must run without a thread-bound identity"
        );

        let effective = state
            .effective_skill_ids_for_ui("general")
            .expect("effective skill ids for ui");
        assert!(
            effective.ids.iter().any(|id| id == "pptx"),
            "agentSkillState 里的 pptx 必须进有效列表: {:?}",
            effective.ids
        );
    }

    /// IPC 与 build_plan 必须同源：UI 显示的启用列表 = 运行时实际注入的列表。
    #[test]
    fn effective_skill_ids_match_build_plan() {
        let _guard = isolate_app_data_dir();
        let uid = "effective-skills-user";
        let state = desktop_state(uid);
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([
                ("pdf".to_string(), crate::models::SkillToggle::On),
                ("docx".to_string(), crate::models::SkillToggle::On),
            ]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        let effective = state
            .effective_skill_ids_for(uid, "general")
            .expect("effective skill ids");
        assert_eq!(effective.agent_id, "general");
        // 开关只加不减：general 自带的默认技能仍在，pdf/docx 作为 `on` 追加。
        assert!(effective.ids.iter().any(|id| id == "pdf"));
        assert!(effective.ids.iter().any(|id| id == "docx"));
        assert!(effective.ids.iter().any(|id| id == "skill-manager"));

        let agents = state.agents_for(uid);
        let skills = state.skills_for(uid);
        let tools = crate::tools::ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);
        let plan = crate::agents::AgentOrchestrator::build_plan(
            &agents,
            &skills,
            crate::env::process_io().as_ref(),
            &tools,
            &[],
            &user.agent_skill_state,
            Some("general"),
            crate::models::ComputerDelegation::Confirm,
        );
        assert_eq!(
            effective.ids, plan.resolved_skill_ids,
            "IPC 与 build_plan 必须给出同一份启用列表"
        );
    }

    #[test]
    fn available_org_skills_for_ui_empty_catalog_is_empty() {
        let _guard = isolate_app_data_dir();
        let state = desktop_state("available-skills-user");
        // 目录缓存为空（没同步过 / 企业没下发技能）→ 空列表，不报错。
        let listed = state
            .available_org_skills_for_ui()
            .expect("available org skills list");
        assert!(listed.is_empty(), "expected empty, got {listed:?}");
    }

    #[test]
    fn list_org_plugins_for_ui_reads_catalog_cache_and_maps_fields() {
        let _guard = isolate_app_data_dir();
        let _mode = crate::deployment_mode::TestModeGuard::enter(
            crate::deployment_mode::DeploymentMode::Platform,
        );
        let state = desktop_state("org-plugins-user");
        // 空缓存 → 空列表。
        assert!(state.list_org_plugins_for_ui().is_empty());

        let cache = crate::skills::org_sync::org_plugins_cache_dir().expect("org plugins cache");
        std::fs::write(
            cache.join(".org_catalog.json"),
            r#"{
                "plugins": [{
                    "slug": "demo.remote",
                    "name": "远程专家",
                    "pluginId": "demo.remote",
                    "description": "  远程简介  ",
                    "version": "1.2.3",
                    "hash": "h1",
                    "sizeBytes": 4096,
                    "activation": "optional",
                    "url": "/x",
                    "avatarUrl": "  /auth/partner/plugins/demo.remote/1.2.3/avatar  "
                }],
                "recommended": ["demo.remote"]
            }"#,
        )
        .expect("write catalog");

        let listed = state.list_org_plugins_for_ui();
        assert_eq!(listed.len(), 1, "expected one plugin, got {listed:?}");
        let view = &listed[0];
        assert_eq!(view.slug, "demo.remote");
        assert_eq!(view.plugin_id.as_deref(), Some("demo.remote"));
        assert_eq!(view.description, "远程简介");
        assert_eq!(view.size_bytes, 4096);
        assert_eq!(view.activation, "optional");
        assert!(!view.installed, "未安装到本地时 installed 应为 false");
        assert_eq!(
            view.avatar_url,
            "/auth/partner/plugins/demo.remote/1.2.3/avatar"
        );
        // platform 模式下推荐位正常透传。
        let (skills, experts) = state.org_recommendations_for_ui();
        assert!(skills.is_empty());
        assert_eq!(experts, vec!["demo.remote".to_string()]);
    }

    /// standalone 没有控制面：即使残留旧目录缓存，企业专家 / 可启用技能 / 推荐位都返回空。
    #[test]
    fn standalone_hides_org_catalog_lists_and_recommendations() {
        let _guard = isolate_app_data_dir();
        let _mode = crate::deployment_mode::TestModeGuard::enter(
            crate::deployment_mode::DeploymentMode::Standalone,
        );
        let state = desktop_state("standalone-org-user");

        let plugin_cache = crate::skills::org_sync::org_plugins_cache_dir().expect("plugin cache");
        std::fs::write(
            plugin_cache.join(".org_catalog.json"),
            r#"{"plugins":[{"slug":"demo.remote","name":"远程专家","pluginId":"demo.remote","version":"1.0.0"}],"recommended":["demo.remote"]}"#,
        )
        .expect("write plugin catalog");
        let skill_cache = crate::skills::external::org_skills_cache_dir().expect("skill cache");
        std::fs::write(
            skill_cache.join(".org_catalog.json"),
            r#"{"skills":[{"slug":"travel","name":"travel","version":"1.0.0","hash":"h1","url":"/x"}],"recommended":["travel"]}"#,
        )
        .expect("write skill catalog");

        assert!(
            state.list_org_plugins_for_ui().is_empty(),
            "standalone 不得露出旧缓存里的企业专家"
        );
        assert!(
            state
                .available_org_skills_for_ui()
                .expect("available org skills")
                .is_empty(),
            "standalone 不得露出旧缓存里的可启用平台技能"
        );
        let (skills, experts) = state.org_recommendations_for_ui();
        assert!(skills.is_empty(), "standalone 技能推荐位必须为空: {skills:?}");
        assert!(
            experts.is_empty(),
            "standalone 专家推荐位必须为空: {experts:?}"
        );
    }

    /// Web platform 的登录态在请求作用域里；启用平台技能后的后台下载必须带
    /// 作用域 auth（全局 `platform_auth` 在 web 请求线程里是未登录）。
    #[tokio::test]
    async fn enabling_platform_skill_downloads_with_request_scoped_auth() {
        use std::sync::Arc;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = isolate_app_data_dir();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pkg.zip"))
            .and(header("authorization", "Bearer scoped-token"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let cache = crate::skills::external::org_skills_cache_dir().expect("org cache");
        std::fs::write(
            cache.join(".org_catalog.json"),
            r#"{"skills":[{"slug":"travel","name":"travel","version":"1.0.0","hash":"h1","url":"/pkg.zip"}]}"#,
        )
        .expect("write catalog");

        let state = AppState::new();
        assert!(
            state.platform_auth.access_token().is_none(),
            "全局 auth 未登录，模拟 web 请求线程"
        );

        let scoped = Arc::new(crate::platform_auth::PlatformAuthManager::new());
        scoped.set_request_base_for_test(server.uri());
        scoped.set_session(PlatformSession {
            access_token: "scoped-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: "agent-1".into(),
            user: PlatformUserSummary {
                id: "scoped-user".into(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });

        let mut incoming = crate::models::UserSettings::default();
        incoming.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "travel".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::web_request_auth::run_scoped(
            scoped,
            crate::platform_auth::PlatformLoginCredentials::default(),
            crate::web_request_auth::WebSessionAuthKind::Platform,
            || async {
                state
                    .update_user_settings_for(Some("scoped-user"), incoming)
                    .expect("save settings");
            },
        )
        .await;

        let mut seen = false;
        for _ in 0..100 {
            let requests = server.received_requests().await.unwrap_or_default();
            if requests.iter().any(|req| {
                req.url.path() == "/pkg.zip"
                    && req
                        .headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        == Some("Bearer scoped-token")
            }) {
                seen = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            seen,
            "启用平台技能的下载必须带请求作用域登录态，而不是全局未登录 auth"
        );
    }

    #[test]
    fn org_skill_install_status_matches_registry_id_directly() {
        let _guard = isolate_app_data_dir();
        let uid = "install-status-user";
        let state = desktop_state(uid);
        // 目录缓存：slug `travel` 的显示名是「Travel 差旅」。
        let cache = crate::skills::external::org_skills_cache_dir().expect("org cache");
        std::fs::write(
            cache.join(".org_catalog.json"),
            r#"{"skills":[{"slug":"travel","name":"Travel 差旅","version":"1.0.0","hash":"h1","url":"/x"}]}"#,
        )
        .expect("write catalog");
        // 只注册进内存注册表（source 目录并不存在）：若实现偷偷全量重扫，这条会被扫掉。
        state.skills_for(uid).register(crate::models::SkillDef {
            id: "travel".into(),
            name: "travel".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some("/nonexistent/org-skills/travel".into()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });

        let statuses = state
            .org_skill_install_status_for_ui(&[
                "travel".into(),
                "Travel 差旅".into(),
                "travel-canonical".into(),
                "missing".into(),
                "travel".into(),
                "  ".into(),
            ])
            .expect("install status");

        // 重复键去重、空键忽略，顺序按首次出现。
        assert_eq!(
            statuses.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(),
            vec!["travel", "Travel 差旅", "travel-canonical", "missing"]
        );
        assert!(statuses[0].installed, "id 直接匹配: {statuses:?}");
        assert_eq!(
            statuses[0].skill.as_ref().map(|s| s.id.as_str()),
            Some("travel")
        );
        for status in &statuses[1..] {
            assert!(!status.installed, "显示名 / 未知 id 不再解析: {status:?}");
            assert!(status.skill.is_none());
        }
    }

    /// 详情正文：已安装走注册表；未安装 / 已停用读企业缓存；都没有给空正文不报错。
    #[test]
    fn skill_detail_content_reads_registry_cache_and_missing() {
        let _guard = isolate_app_data_dir();
        let uid = "skill-detail-user";
        let state = desktop_state(uid);
        let cache = crate::skills::external::org_skills_cache_dir().expect("org cache");
        let pkg = cache.join("travel");
        std::fs::create_dir_all(&pkg).expect("pkg dir");
        std::fs::write(
            pkg.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\n\n# 差旅正文\n\n读 `{baseDir}/ref.md`\n",
        )
        .expect("skill md");
        std::fs::write(
            cache.join(".org_catalog.json"),
            r#"{"skills":[{"slug":"travel","name":"Travel 差旅","version":"1.0.0","hash":"h1","url":"/x"}]}"#,
        )
        .expect("write catalog");

        // 未安装：读缓存包正文，`{baseDir}` 换成缓存包目录。
        let cached = state
            .skill_detail_content_for_ui("travel")
            .expect("cached detail");
        assert!(cached.body.contains("# 差旅正文"), "body={}", cached.body);
        assert!(
            cached.body.contains(&pkg.to_string_lossy().to_string()),
            "baseDir 应替换成缓存包目录: {}",
            cached.body
        );
        assert_eq!(
            cached.path.as_deref(),
            Some(pkg.join("SKILL.md").to_string_lossy().as_ref())
        );
        // 目录显示名也能定位到同一个包。
        assert_eq!(
            state
                .skill_detail_content_for_ui("Travel 差旅")
                .expect("display name detail")
                .body,
            cached.body
        );

        // 已安装：注册表优先（source 指向包目录）。
        state.skills_for(uid).register(crate::models::SkillDef {
            id: "travel-canonical".into(),
            name: "travel".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(pkg.to_string_lossy().into_owned()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let installed = state
            .skill_detail_content_for_ui("travel-canonical")
            .expect("installed detail");
        assert!(
            installed.body.contains("# 差旅正文"),
            "installed body={}",
            installed.body
        );
        assert!(installed.path.is_some());

        // 未安装且无缓存 / 空键：空正文，不报错。
        for key in ["ghost", "  ", ""] {
            let empty = state.skill_detail_content_for_ui(key).expect("empty detail");
            assert!(empty.body.is_empty(), "key={key:?} body={}", empty.body);
            assert!(empty.path.is_none(), "key={key:?}");
        }
    }

    /// 临时把进程档位切成沙箱档位（`headless` 等价 Docker 现场），`Drop` 时恢复。
    ///
    /// 档位决定用户树里 `skills/{system,org}` 是软链还是容器挂载点，所以必须在建
    /// 布局之前设好；用完还原，别把档位漏给并行跑的其它用例。
    struct SandboxTierEnvGuard(Option<std::ffi::OsString>);

    impl SandboxTierEnvGuard {
        const KEY: &'static str = "POINTER_SERVER_ENVIRONMENT_PROVIDER";

        fn enter(tier: &str) -> Self {
            let previous = std::env::var_os(Self::KEY);
            std::env::set_var(Self::KEY, tier);
            Self(previous)
        }
    }

    impl Drop for SandboxTierEnvGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(previous) => std::env::set_var(Self::KEY, previous),
                None => std::env::remove_var(Self::KEY),
            }
        }
    }

    /// 沙箱档位现场（Docker / remote）：用户树里的 `skills/org` 是**空真实目录**
    /// （容器挂载点），包只在共享缓存 `{app_data}/org-skills` 里。
    ///
    /// 这种视图下「已落盘」只看注册表就够了：`LocalEnv::for_user` 的 overlay 把共享
    /// 缓存盖到挂载点上，`list_dir` / `read_to_string` 先过 `PathMap`，注册表读到的
    /// 是缓存里的真内容。所以它不该再出现在「可启用」区——不需要额外的缓存判据。
    #[test]
    fn mount_point_view_lists_shared_package_through_overlay() {
        let _guard = isolate_app_data_dir();
        let _mode = crate::deployment_mode::TestModeGuard::enter(
            crate::deployment_mode::DeploymentMode::Platform,
        );
        let _tier = SandboxTierEnvGuard::enter("headless");
        let uid = "mount-point-overlay-user";

        // 控制面目录：一条技能 travel；包本体落在共享缓存里。
        let cache = crate::skills::external::org_skills_cache_dir().expect("org cache");
        std::fs::write(
            cache.join(".org_catalog.json"),
            r#"{"skills":[{"slug":"travel","name":"travel","version":"1.0.0","hash":"h1","url":"/x"}]}"#,
        )
        .expect("write catalog");
        let package = cache.join("travel");
        std::fs::create_dir_all(&package).expect("package dir");
        std::fs::write(
            package.join("SKILL.md"),
            "---\nname: travel\ndescription: 企业差旅\n---\n\nbody\n",
        )
        .expect("skill md");

        // 员工勾选过它：平台技能未启用就不进注册表（与运行时同一口径）。
        let mut user = crate::models::UserSettings::default();
        user.agent_skill_state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([(
                "travel".to_string(),
                crate::models::SkillToggle::On,
            )]),
        );
        crate::storage::save_user_settings_for(uid, &user).expect("save settings");

        // 先按沙箱档位建布局：宿主侧的桶必须是**空真实目录**，否则这条用例测不到 overlay。
        let layout = crate::user_data_paths::ensure_user_layout(
            uid,
            "settings",
            crate::env::SkillBucketMode::MountPoint,
        )
        .expect("user layout");
        let host_bucket = layout.home.join(".pointer").join("skills").join("org");
        let meta = std::fs::symlink_metadata(&host_bucket).expect("host org bucket");
        assert!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "沙箱档位下 skills/org 应是真实目录（挂载点）: {}",
            host_bucket.display()
        );
        assert!(
            std::fs::read_dir(&host_bucket)
                .expect("read host bucket")
                .next()
                .is_none(),
            "宿主侧挂载点必须是空目录，内容只能来自 overlay"
        );

        let state = desktop_state(uid);
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let listed = state.skills_for_ui(true).expect("settings skills list");
        assert!(
            listed.iter().any(|s| s.id == "travel"),
            "overlay 应把共享缓存里的包读进注册表: {listed:?}"
        );

        let available = state
            .available_org_skills_for_ui()
            .expect("available org skills list");
        assert!(
            !available.iter().any(|item| item.slug == "travel"),
            "注册表里已有（已落盘）→ 不该再列成未下载: {available:?}"
        );

        // 反方向：包真没了 → 回到「可启用」。证明上一条断言不是恒真。
        std::fs::remove_dir_all(&package).expect("remove package");
        let available = state
            .available_org_skills_for_ui()
            .expect("available org skills list");
        assert!(
            available.iter().any(|item| item.slug == "travel"),
            "共享缓存里没有包时必须列出来: {available:?}"
        );
    }

    #[test]
    fn reload_meta_without_env_does_not_wipe_external_skills() {
        let _guard = isolate_app_data_dir();
        let state = desktop_state("keep-skills-user");
        state.skills().register(crate::models::SkillDef {
            id: "kept-org".into(),
            name: "kept-org".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some("/tmp/kept-org".into()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        assert!(crate::env::current_env().is_none());
        let kept = state.skills().reload_meta(None).expect("skip wipe");
        assert_eq!(kept, 1);
        assert!(
            state.skills().get("kept-org").is_some(),
            "no-env reload_meta must keep external skills"
        );
    }
}

#[cfg(test)]
mod connector_tests {
    use super::AppState;
    use crate::connectors::credentials::ConnectorCredentialsStore;
    use crate::connectors::oauth::{self, OAuthClient, OAuthMeta, OAuthToken};
    use crate::platform_auth::LOCAL_USER_ID;
    use crate::test_support::isolate_app_data_dir;
    use std::io::{Read as _, Write as _};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_connector(root: &std::path::Path, id: &str, mcp_url: &str, skill_name: Option<&str>) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mcp = serde_json::json!({
            "mcpServers": { id: { "type": "streamableHttp", "url": mcp_url } }
        });
        std::fs::write(dir.join("mcp.json"), mcp.to_string()).unwrap();
        if let Some(name) = skill_name {
            let sdir = dir.join("skills").join(name);
            std::fs::create_dir_all(&sdir).unwrap();
            std::fs::write(
                sdir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: demo skill\n---\n\n# {name}\n"),
            )
            .unwrap();
        }
    }

    /// 写一个系统 `pointer-admin` 连接器包：`mcp.json`（`preAuth: "cli"` + stdio）、
    /// `cli.json`（status 恒不匹配）与 `skills/pointer-admin/SKILL.md`。
    fn write_token_connector(root: &std::path::Path, id: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mcp = serde_json::json!({
            "mcpServers": {
                id: {
                    "type": "streamableHttp",
                    "url": "http://127.0.0.1:1/mcp?key=${DEMO_TOKEN}",
                    "headers": { "Authorization": "Bearer ${DEMO_TOKEN}" }
                }
            }
        });
        std::fs::write(dir.join("mcp.json"), mcp.to_string()).unwrap();
        let schema = serde_json::json!({
            "title": "Demo Token",
            "fields": [
                {
                    "key": "DEMO_TOKEN",
                    "label": "API Key",
                    "type": "password",
                    "required": true
                },
                {
                    "key": "DEMO_OPTIONAL",
                    "label": "Optional",
                    "type": "text",
                    "required": false
                }
            ]
        });
        std::fs::write(dir.join("token-schema.json"), schema.to_string()).unwrap();
    }

    fn write_pointer_admin_package(root: &std::path::Path) {
        let dir = root.join("pointer-admin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("mcp.json"),
            serde_json::json!({
                "preAuth": "cli",
                "mcpServers": {
                    "pointer-admin": {
                        "type": "stdio",
                        "command": "python3",
                        "commandByPlatform": { "darwin": "python3", "linux": "python3", "win32": "py -3" },
                        "args": ["${CONNECTOR_DIR}/server.py", "mcp"],
                        "tools": {
                            "admin_help": { "approvalMode": "auto", "riskLevel": "low" },
                            "admin_api": { "approvalMode": "prompt", "riskLevel": "high" }
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("cli.json"),
            serde_json::json!({
                "auth": { "darwin": "echo auth", "linux": "echo auth", "win32": "echo auth" },
                "status": {
                    "darwin": "echo disconnected",
                    "linux": "echo disconnected",
                    "win32": "echo disconnected"
                },
                "unAuth": { "darwin": "echo out", "linux": "echo out", "win32": "echo out" },
                "statusMatch": "^connected$",
                "authWaitForExit": true
            })
            .to_string(),
        )
        .unwrap();
        let sdir = dir.join("skills").join("pointer-admin");
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(
            sdir.join("SKILL.md"),
            "---\nname: pointer-admin\ndescription: Pointer Admin 技能\n---\n\n# pointer-admin\n",
        )
        .unwrap();
    }

    /// 写一个 server-side（带静态请求头）的 HTTP MCP 连接器，分类为 `McpServerSide`。
    fn write_server_side_connector(root: &std::path::Path, id: &str, mcp_url: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let mcp = serde_json::json!({
            "mcpServers": { id: {
                "type": "streamableHttp",
                "url": mcp_url,
                "staticHeaders": { "X-Test-Source": id }
            } }
        });
        std::fs::write(dir.join("mcp.json"), mcp.to_string()).unwrap();
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// 最小 token 端点 mock：接受一次 POST，返回新的 access_token。
    fn spawn_token_mock(access_token: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = serde_json::json!({
                    "access_token": access_token,
                    "token_type": "Bearer",
                    "expires_in": 3600
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/token")
    }

    #[test]
    fn rescan_discovers_packages_imported_after_startup() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root.clone()));
        assert_eq!(state.connector_rescan(LOCAL_USER_ID).unwrap(), 0);
        assert!(state.connector_views(LOCAL_USER_ID).unwrap().is_empty());

        // 运行期间新导入的包：重扫前缓存为空，重扫后立即可见。
        write_connector(&root, "demo-oauth", "http://127.0.0.1:1/mcp", None);
        assert_eq!(state.connector_rescan(LOCAL_USER_ID).unwrap(), 1);
        let views = state.connector_views(LOCAL_USER_ID).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].connector_id, "demo-oauth");
    }

    /// 元数据 / 状态读写走宿主 settings 布局（容器档位也落到该用户树），
    /// 不依赖 `user_ctx` 的沙箱数据面。
    #[test]
    fn metadata_and_state_use_host_settings_layout_for_container_tier() {
        let _guard = isolate_app_data_dir();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let state = AppState::new();
        let uid = LOCAL_USER_ID;
        let layout = crate::user_data_paths::ensure_user_layout(
            uid,
            "settings",
            crate::env::skill_bucket_mode_for_user(uid),
        )
        .unwrap();
        let user_bucket = layout.home.join(".pointer/connectors/user");
        write_connector(&user_bucket, "demo-host", "http://127.0.0.1:1/mcp", None);

        assert_eq!(state.connector_rescan(uid).unwrap(), 1);
        let views = state.connector_views(uid).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].connector_id, "demo-host");

        let store = state.connector_state_store(uid).unwrap();
        store.set_enabled("demo-host", true).unwrap();
        assert!(layout
            .home
            .join(".pointer/connectors/connector-states.json")
            .is_file());
    }

    #[test]
    fn connector_views_expose_avatar_path() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "with-avatar", "http://127.0.0.1:1/mcp", None);
        write_connector(&root, "plain", "http://127.0.0.1:2/mcp", None);
        let avatar_dir = root.join("with-avatar/avatars");
        std::fs::create_dir_all(&avatar_dir).unwrap();
        std::fs::write(avatar_dir.join("icon.png"), b"png").unwrap();

        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root.clone()));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let views = state.connector_views(uid).unwrap();
        let with_avatar = views
            .iter()
            .find(|v| v.connector_id == "with-avatar")
            .unwrap();
        let expected = root.join("with-avatar/avatars/icon.png");
        assert_eq!(
            with_avatar.avatar.as_deref(),
            Some(expected.to_str().unwrap())
        );
        let plain = views.iter().find(|v| v.connector_id == "plain").unwrap();
        assert_eq!(plain.avatar, None);
        assert_eq!(
            state.connector_avatar_path(uid, "with-avatar").unwrap(),
            Some(expected)
        );
        assert_eq!(state.connector_avatar_path(uid, "plain").unwrap(), None);
        assert!(state.connector_avatar_path(uid, "missing").unwrap().is_none());
    }

    #[test]
    fn enable_loads_skills_and_disable_unregisters_them() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(
            &root,
            "demo-oauth",
            "http://127.0.0.1:1/mcp",
            Some("demo-skill"),
        );
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let views = state.connector_views(uid).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].connector_id, "demo-oauth");
        assert!(!views[0].enabled);
        assert_eq!(views[0].status, "disabled");
        assert_eq!(views[0].auth_mode, "oauth");
        assert!(views[0].skills.is_empty(), "列表只返回元数据，不带技能名");
        let detail = state.connector_view(uid, "demo-oauth").unwrap();
        assert_eq!(detail.skills, vec!["demo-skill".to_string()]);

        state
            .connector_set_enabled(uid, "demo-oauth", true)
            .unwrap();
        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert!(view.enabled);
        assert_eq!(view.status, "needs-auth");
        let skill = state
            .skills_for(uid)
            .get("demo-skill")
            .expect("启用后应加载连接器技能");
        assert_eq!(skill.plugin_id.as_deref(), Some("connector:demo-oauth"));
        assert_eq!(skill.provenance, "external");
        assert!(skill.default_enabled, "启用连接器后技能应自动生效");
        assert!(state
            .skills_for(uid)
            .default_enabled_ids()
            .contains(&"demo-skill".to_string()));

        state
            .connector_set_enabled(uid, "demo-oauth", false)
            .unwrap();
        assert!(
            state.skills_for(uid).get("demo-skill").is_none(),
            "禁用后应注销连接器技能"
        );
        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert!(!view.enabled);
        assert_eq!(view.status, "disabled");
        assert!(state.connector_set_enabled(uid, "missing", true).is_err());
    }

    #[test]
    fn no_auth_connector_enabled_reports_enabled_not_needs_auth() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "demo-open", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let store = state.connector_state_store(uid).unwrap();
        store.set_no_auth("demo-open", true).unwrap();
        state.connector_set_enabled(uid, "demo-open", true).unwrap();
        let view = state.connector_view(uid, "demo-open").unwrap();
        assert!(view.enabled);
        assert_eq!(view.status, "enabled", "免 OAuth 端点启用后不应再显示待授权");
    }

    #[test]
    fn server_side_http_connector_reports_oauth_status() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_server_side_connector(&root, "demo-server-side", "http://127.0.0.1:1/mcp");
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        state
            .connector_set_enabled(uid, "demo-server-side", true)
            .unwrap();
        let view = state.connector_view(uid, "demo-server-side").unwrap();
        assert_eq!(view.kind, "mcp-server-side");
        assert_eq!(view.auth_mode, "server-side");
        assert_eq!(view.status, "needs-auth", "无 token 的 server-side 应显示待授权");

        let creds = ConnectorCredentialsStore::for_env(state.connector_user_env(uid).unwrap());
        oauth::save_token(
            &creds,
            "demo-server-side",
            &OAuthToken {
                access_token: "at-1".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let view = state.connector_view(uid, "demo-server-side").unwrap();
        assert_eq!(view.status, "authorized", "有 token 的 server-side 应显示已授权");
    }

    #[test]
    fn oauth_connector_with_token_stays_authorized_after_disable() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "demo-oauth", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let creds = ConnectorCredentialsStore::for_env(state.connector_user_env(uid).unwrap());
        oauth::save_token(
            &creds,
            "demo-oauth",
            &OAuthToken {
                access_token: "at-1".into(),
                ..Default::default()
            },
        )
        .unwrap();

        state
            .connector_set_enabled(uid, "demo-oauth", true)
            .unwrap();
        assert_eq!(
            state.connector_view(uid, "demo-oauth").unwrap().status,
            "authorized"
        );

        // 禁用后仍保留 authorized：已授权但未启用，不被 disabled 覆盖。
        state
            .connector_set_enabled(uid, "demo-oauth", false)
            .unwrap();
        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert!(!view.enabled);
        assert_eq!(view.status, "authorized");

        // 说明：local 档位是单机单用户（所有账号共用宿主家目录，见 user_data_paths
        // 的 local_tier_shares_one_host_home_across_accounts），跨用户隔离由独立环境
        // （容器档位 / 各自 home_root）保证，见 connectors::registry / credentials 的
        // `*_is_isolated_between_envs` 与 `connector_tool_names_for` 测试。
    }

    #[test]
    fn unbind_clears_oauth_credentials_and_disables_connector() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "demo-oauth", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let creds = ConnectorCredentialsStore::for_env(state.connector_user_env(uid).unwrap());
        oauth::save_token(
            &creds,
            "demo-oauth",
            &OAuthToken {
                access_token: "at-1".into(),
                refresh_token: Some("rt-1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        oauth::save_client(
            &creds,
            "demo-oauth",
            &OAuthClient {
                client_id: "cid".into(),
                client_secret: Some("secret".into()),
                ..Default::default()
            },
        )
        .unwrap();
        oauth::save_meta(
            &creds,
            "demo-oauth",
            &OAuthMeta {
                token_endpoint: "http://127.0.0.1:1/token".into(),
                resource: None,
                revocation_endpoint: Some("http://127.0.0.1:1/revoke".into()),
            },
        )
        .unwrap();
        state
            .connector_set_enabled(uid, "demo-oauth", true)
            .unwrap();

        state.connector_unbind(uid, "demo-oauth").unwrap();

        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert!(!view.enabled);
        assert_eq!(view.status, "disabled");
        assert!(oauth::load_token(&creds, "demo-oauth").unwrap().is_none());
        assert!(oauth::load_client(&creds, "demo-oauth").unwrap().is_none());
        assert!(oauth::load_meta(&creds, "demo-oauth").unwrap().is_none());
    }

    #[test]
    fn token_connector_saves_credentials_resolves_placeholders_and_unbinds() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_token_connector(&root, "demo-token");
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let view = state.connector_view(uid, "demo-token").unwrap();
        assert_eq!(view.kind, "mcp-token");
        assert_eq!(view.auth_mode, "token");
        assert_eq!(view.status, "disabled");
        assert!(view.token_schema.is_some());
        assert!(view.token_configured.is_empty());

        let mut values = std::collections::HashMap::new();
        assert!(state.connector_save_token(uid, "demo-token", &values).is_err());

        values.insert("UNKNOWN".to_string(), "x".to_string());
        assert!(state.connector_save_token(uid, "demo-token", &values).is_err());
        values.clear();

        values.insert("DEMO_TOKEN".to_string(), "secret-token".to_string());
        state
            .connector_save_token(uid, "demo-token", &values)
            .unwrap();

        let view = state.connector_view(uid, "demo-token").unwrap();
        assert!(view.enabled);
        assert_eq!(view.status, "authorized");
        assert_eq!(view.token_configured, vec!["DEMO_TOKEN".to_string()]);
        let scope = crate::connectors::runtime::connector_secret_scope("demo-token");
        assert_eq!(
            crate::secret_store::get_secret(uid, &scope, "DEMO_TOKEN")
                .unwrap()
                .as_deref(),
            Some("secret-token")
        );
        let (url, headers) = state.connector_mcp_http_target(uid, "demo-token").unwrap();
        assert_eq!(url, "http://127.0.0.1:1/mcp?key=secret-token");
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer secret-token")
        );

        let mut optional = std::collections::HashMap::new();
        optional.insert("DEMO_OPTIONAL".to_string(), "opt".to_string());
        state
            .connector_save_token(uid, "demo-token", &optional)
            .unwrap();
        assert!(
            crate::secret_store::get_secret(uid, &scope, "DEMO_OPTIONAL")
                .unwrap()
                .is_some()
        );
        let mut clear_optional = std::collections::HashMap::new();
        clear_optional.insert("DEMO_OPTIONAL".to_string(), String::new());
        state
            .connector_save_token(uid, "demo-token", &clear_optional)
            .unwrap();
        assert!(
            crate::secret_store::get_secret(uid, &scope, "DEMO_OPTIONAL")
                .unwrap()
                .is_none()
        );

        state.connector_unbind(uid, "demo-token").unwrap();
        let view = state.connector_view(uid, "demo-token").unwrap();
        assert!(!view.enabled);
        assert_eq!(view.status, "disabled");
        assert!(view.token_configured.is_empty());
        assert!(
            crate::secret_store::get_secret(uid, &scope, "DEMO_TOKEN")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn authorization_success_enables_connector_automatically() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "demo-oauth", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let creds = ConnectorCredentialsStore::for_env(state.connector_user_env(uid).unwrap());
        oauth::save_token(
            &creds,
            "demo-oauth",
            &OAuthToken {
                access_token: "at-1".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            !state.connector_view(uid, "demo-oauth").unwrap().enabled,
            "授权前未启用"
        );

        // 授权成功后的收尾：自动启用 + 同步会话。
        state
            .apply_authorized_connector(uid, "demo-oauth")
            .unwrap();
        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert!(view.enabled, "授权成功后应自动启用");
        assert_eq!(view.status, "authorized");
    }

    #[test]
    fn sync_refreshes_expired_token_before_activation() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_connector(&root, "demo-oauth", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        let uid = LOCAL_USER_ID;

        let token_endpoint = spawn_token_mock("at-new");
        let creds = ConnectorCredentialsStore::for_env(state.connector_user_env(uid).unwrap());
        oauth::save_token(
            &creds,
            "demo-oauth",
            &OAuthToken {
                access_token: "at-old".into(),
                refresh_token: Some("rt-1".into()),
                expires_at: Some(now_secs().saturating_sub(10)),
                ..Default::default()
            },
        )
        .unwrap();
        oauth::save_client(
            &creds,
            "demo-oauth",
            &OAuthClient {
                client_id: "cid".into(),
                ..Default::default()
            },
        )
        .unwrap();
        oauth::save_meta(
            &creds,
            "demo-oauth",
            &OAuthMeta {
                token_endpoint,
                resource: Some("http://127.0.0.1:1/mcp".into()),
                revocation_endpoint: None,
            },
        )
        .unwrap();

        state
            .connector_set_enabled(uid, "demo-oauth", true)
            .unwrap();
        let saved = oauth::load_token(&creds, "demo-oauth")
            .unwrap()
            .expect("token 应存在");
        assert_eq!(saved.access_token, "at-new", "过期 token 应被自动刷新并落盘");
        assert_eq!(saved.refresh_token.as_deref(), Some("rt-1"));
        let view = state.connector_view(uid, "demo-oauth").unwrap();
        assert_eq!(view.status, "authorized");
    }

    fn write_cli_connector(root: &std::path::Path, id: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let platform = crate::connectors::cli::current_platform();
        let cli = format!(
            r#"{{
                "init": {{"{platform}": "echo installed"}},
                "versionCheck": {{"command": {{"{platform}": "echo 1.2.3"}}, "minVersion": "1.0.0"}},
                "status": {{"{platform}": "echo Authenticated"}},
                "statusMatch": "Authenticated",
                "auth": {{"{platform}": "echo auth-ok"}},
                "unAuth": {{"{platform}": "echo logged-out"}}
            }}"#
        );
        std::fs::write(dir.join("cli.json"), cli).unwrap();
    }

    #[test]
    fn cli_status_and_logout_return_expected_shapes() {
        if crate::env::skip_test_without_posix_shell("connector cli status/logout") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_cli_connector(&root, "demo-cli");
        write_connector(&root, "demo-mcp", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        let view = state.connector_cli_status(LOCAL_USER_ID, "demo-cli").unwrap();
        assert_eq!(view.status, "connected");
        assert_eq!(view.version_ok, Some(true));

        let out = state.connector_cli_logout(LOCAL_USER_ID, "demo-cli").unwrap();
        assert!(out.success, "{out:?}");
        assert!(out.stdout.contains("logged-out"), "{out:?}");

        // 没有 CLI 配置 / 不存在的连接器 → 报错。
        assert!(state.connector_cli_status(LOCAL_USER_ID, "demo-mcp").is_err());
        assert!(state.connector_cli_status(LOCAL_USER_ID, "missing").is_err());
        assert!(state.connector_cli_logout(LOCAL_USER_ID, "demo-mcp").is_err());
    }

    #[tokio::test]
    async fn cli_install_and_auth_spawn_start_background_tasks() {
        if crate::env::skip_test_without_posix_shell("connector cli install/auth") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_cli_connector(&root, "demo-cli");
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        let started = state.connector_cli_install_spawn(LOCAL_USER_ID, "demo-cli").unwrap();
        assert!(started.started);
        let started = state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-cli")
            .unwrap();
        assert!(started.started);
        // 让后台 mock 命令跑完（echo）。
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        assert!(state.connector_cli_install_spawn(LOCAL_USER_ID, "missing").is_err());
        assert!(state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "missing")
            .is_err());
    }

    fn write_cli_raw(root: &std::path::Path, id: &str, cli_json: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cli.json"), cli_json).unwrap();
    }

    async fn wait_cli_view<F>(
        state: &AppState,
        id: &str,
        mut pred: F,
    ) -> crate::connectors::cli::CliStatusView
    where
        F: FnMut(&crate::connectors::cli::CliStatusView) -> bool,
    {
        for _ in 0..120 {
            let view = state.connector_cli_status(LOCAL_USER_ID, id).unwrap();
            if pred(&view) {
                return view;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!(
            "等待 CLI 状态超时: {:?}",
            state.connector_cli_status(LOCAL_USER_ID, id).unwrap()
        );
    }

    #[tokio::test]
    async fn cli_auth_streams_url_and_reaches_succeeded() {
        if crate::env::skip_test_without_posix_shell("connector cli auth streaming") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = "echo 'https://open.feishu.cn/page/cli?code=1'";
        write_cli_raw(
            &root,
            "demo-auth",
            &format!(
                r#"{{"auth":{{"{platform}":{}}},"authUrlDomain":"open.feishu.cn"}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        let before = state.connector_cli_status(LOCAL_USER_ID, "demo-auth").unwrap();
        assert_eq!(before.auth_state, "idle");
        assert_eq!(before.install_state, "idle");
        assert!(before.auth_url.is_none());

        let started = state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-auth")
            .unwrap();
        assert!(started.started);
        let view = wait_cli_view(&state, "demo-auth", |v| v.auth_state != "running").await;
        assert_eq!(view.auth_state, "succeeded", "{view:?}");
        assert_eq!(
            view.auth_url.as_deref(),
            Some("https://open.feishu.cn/page/cli?code=1"),
            "{view:?}"
        );
        assert!(view.auth_output.contains("open.feishu.cn"), "{view:?}");
        assert!(view.auth_error.is_none(), "{view:?}");
    }

    #[tokio::test]
    async fn cli_auth_failure_records_error() {
        if crate::env::skip_test_without_posix_shell("connector cli auth failure") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = r#"echo '{"ok":false,"error":{"message":"denied by policy"}}' >&2; exit 2"#;
        write_cli_raw(
            &root,
            "demo-fail",
            &format!(
                r#"{{"auth":{{"{platform}":{}}}}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-fail")
            .unwrap();
        let view = wait_cli_view(&state, "demo-fail", |v| v.auth_state == "failed").await;
        let err = view.auth_error.clone().unwrap_or_default();
        assert!(err.contains("denied by policy"), "{err:?} / {view:?}");
    }

    #[tokio::test]
    async fn cli_auth_zero_exit_without_login_records_error() {
        if crate::env::skip_test_without_posix_shell("connector cli auth silent failure") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = "echo 'Error: State parameter error'; exit 0";
        write_cli_raw(
            &root,
            "demo-silent-fail",
            &format!(
                r#"{{"auth":{{"{platform}":{}}},"status":{{"{platform}":"echo Not logged in"}},"statusMatch":"Logged in as"}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-silent-fail")
            .unwrap();
        let view = wait_cli_view(&state, "demo-silent-fail", |v| v.auth_state == "failed").await;
        let err = view.auth_error.clone().unwrap_or_default();
        assert!(err.contains("State parameter error"), "{err:?} / {view:?}");
    }

    #[tokio::test]
    async fn cli_auth_cancel_kills_running_process() {
        if crate::env::skip_test_without_posix_shell("connector cli auth cancel") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = "echo 'https://open.feishu.cn/page/cli?code=c'; sleep 30";
        write_cli_raw(
            &root,
            "demo-cancel",
            &format!(
                r#"{{"auth":{{"{platform}":{}}},"authUrlDomain":"open.feishu.cn"}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-cancel")
            .unwrap();
        // 运行中且已捕获授权链接。
        let running = wait_cli_view(&state, "demo-cancel", |v| {
            v.auth_state == "running" && v.auth_url.is_some()
        })
        .await;
        assert_eq!(
            running.auth_url.as_deref(),
            Some("https://open.feishu.cn/page/cli?code=c")
        );

        let started = std::time::Instant::now();
        let cancel = state.connector_cli_auth_cancel(LOCAL_USER_ID, "demo-cancel").unwrap();
        assert!(cancel.started);
        let view = wait_cli_view(&state, "demo-cancel", |v| {
            v.auth_state == "cancelled"
        })
        .await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "取消应尽快生效: {:?}",
            started.elapsed()
        );
        assert!(view.auth_error.is_none(), "{view:?}");
        // 幂等：已取消后再取消返回 started=false。
        assert!(!state.connector_cli_auth_cancel(LOCAL_USER_ID, "demo-cancel").unwrap().started);
    }

    #[tokio::test]
    async fn cli_install_completes_without_version_check() {
        if crate::env::skip_test_without_posix_shell("connector cli install no versionCheck") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = "echo installing; echo done";
        write_cli_raw(
            &root,
            "demo-nover",
            &format!(
                r#"{{"init":{{"{platform}":{}}}}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        let before = state.connector_cli_status(LOCAL_USER_ID, "demo-nover").unwrap();
        assert!(before.version_ok.is_none());
        assert!(!before.installed, "未安装前不应标记已安装: {before:?}");

        let started = state.connector_cli_install_spawn(LOCAL_USER_ID, "demo-nover").unwrap();
        assert!(started.started);
        let view = wait_cli_view(&state, "demo-nover", |v| {
            v.install_state != "running"
        })
        .await;
        assert_eq!(view.install_state, "succeeded", "{view:?}");
        assert!(view.installed, "无 versionCheck 时安装成功即视为已安装: {view:?}");
        assert!(view.install_output.contains("installing"), "{view:?}");
        assert!(view.install_error.is_none(), "{view:?}");
    }

    #[tokio::test]
    async fn cli_install_injects_connector_runtime_env() {
        if crate::env::skip_test_without_posix_shell("connector cli install env") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let cmd = "echo $CONNECTOR_DIR";
        write_cli_raw(
            &root,
            "demo-env",
            &format!(
                r#"{{"init":{{"{platform}":{}}}}}"#,
                serde_json::to_string(cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        let started = state
            .connector_cli_install_spawn(LOCAL_USER_ID, "demo-env")
            .unwrap();
        assert!(started.started);
        let view = wait_cli_view(&state, "demo-env", |v| {
            v.install_state != "running"
        })
        .await;
        assert_eq!(view.install_state, "succeeded", "{view:?}");
        assert!(
            view.install_output.contains("demo-env"),
            "init 应拿到 CONNECTOR_DIR: {view:?}"
        );
    }

    #[tokio::test]
    async fn cli_logout_is_idempotent_and_cancels_auth() {
        if crate::env::skip_test_without_posix_shell("connector cli logout idempotent") {
            return;
        }
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        let platform = crate::connectors::cli::current_platform();
        let auth_cmd = "echo 'https://open.feishu.cn/page/cli?code=z'; sleep 30";
        let un_auth_cmd = r#"echo '{"ok":false,"error":{"type":"config","subtype":"not_configured","message":"no config"}}'; exit 3"#;
        write_cli_raw(
            &root,
            "demo-logout",
            &format!(
                r#"{{"auth":{{"{platform}":{}}},"unAuth":{{"{platform}":{}}}}}"#,
                serde_json::to_string(auth_cmd).unwrap(),
                serde_json::to_string(un_auth_cmd).unwrap()
            ),
        );
        let state = std::sync::Arc::new(AppState::new());
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();

        state
            .connector_cli_auth_spawn(LOCAL_USER_ID, "demo-logout")
            .unwrap();
        wait_cli_view(&state, "demo-logout", |v| v.auth_state == "running").await;

        let started = std::time::Instant::now();
        let out = state.connector_cli_logout(LOCAL_USER_ID, "demo-logout").unwrap();
        assert!(out.success, "not_configured 应视为登出成功: {out:?}");
        assert!(out.message.is_none(), "{out:?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "登出应先取消运行中的登录: {:?}",
            started.elapsed()
        );
        let view = state.connector_cli_status(LOCAL_USER_ID, "demo-logout").unwrap();
        assert_ne!(view.auth_state, "running", "登出后不应仍有登录任务运行");
        // 再次登出同样成功（幂等）。
        assert!(state.connector_cli_logout(LOCAL_USER_ID, "demo-logout").unwrap().success);
    }

    fn build_market_zip() -> Vec<u8> {
        use std::io::Write as _;
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("mcp.json", options).unwrap();
            writer
                .write_all(
                    br#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"http://127.0.0.1:1/mcp"}}}"#,
                )
                .unwrap();
            writer.finish().unwrap();
        }
        buffer
    }

    fn market_test_state(server: &wiremock::MockServer, root: &std::path::Path) -> AppState {
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root.to_path_buf()));
        state
            .platform_auth
            .set_session(crate::platform_auth::PlatformSession {
                access_token: "test-token".into(),
                refresh_token: String::new(),
                expires_at: i64::MAX,
                agent_id: String::new(),
                user: crate::platform_auth::PlatformUserSummary {
                    id: LOCAL_USER_ID.into(),
                    nickname: Some(LOCAL_USER_ID.into()),
                    is_platform_admin: false,
                    included_tokens: 0,
                    consumed_tokens: 0,
                    token_quota_exhausted: false,
                },
            });
        state.platform_auth.set_request_base_for_test(server.uri());
        state
    }

    #[tokio::test]
    async fn market_catalog_install_and_local_import() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = isolate_app_data_dir();
        let server = MockServer::start().await;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        std::fs::create_dir_all(&root).unwrap();
        let zip = build_market_zip();
        Mock::given(method("GET"))
            .and(path("/auth/partner/connectors"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "connectors": [
                    {
                        "slug": "market-demo",
                        "name": "市场演示",
                        "description": "市场描述",
                        "version": "1.0.0",
                        "hash": "hash-1",
                        "sizeBytes": zip.len(),
                        "activation": "default_on",
                        "url": "/auth/partner/connectors/market-demo/1.0.0/download"
                    },
                    {
                        "slug": "optional-demo",
                        "name": "可选连接器",
                        "description": "可选描述",
                        "version": "1.0.0",
                        "hash": "hash-2",
                        "sizeBytes": zip.len(),
                        "activation": "optional",
                        "url": "/auth/partner/connectors/optional-demo/1.0.0/download"
                    }
                ],
                "catalogHash": "cat-1"
            })))
            .mount(&server)
            .await;
        for slug in ["market-demo", "optional-demo"] {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/auth/partner/connectors/{slug}/1.0.0/download"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.clone()))
                .mount(&server)
                .await;
        }

        let state = market_test_state(&server, &root);
        let uid = LOCAL_USER_ID;

        let catalog = state.connector_market_catalog(uid).await.unwrap();
        assert_eq!(catalog.catalog_hash, "cat-1");
        assert_eq!(catalog.connectors.len(), 2);
        assert!(!catalog.connectors[0].installed);
        assert!(!catalog.connectors[0].enabled);

        // default_on：安装后自动启用。
        let view = state
            .connector_market_install(uid, "market-demo")
            .await
            .unwrap();
        assert_eq!(view.connector_id, "market-demo");
        assert_eq!(view.name, "市场演示");
        assert!(view.enabled);
        assert!(root.join("market-demo/connector.json").is_file());

        // optional：只落盘不启用。
        let view = state
            .connector_market_install(uid, "optional-demo")
            .await
            .unwrap();
        assert_eq!(view.connector_id, "optional-demo");
        assert!(!view.enabled);

        let catalog = state.connector_market_catalog(uid).await.unwrap();
        let first = &catalog.connectors[0];
        assert!(first.installed);
        assert!(first.enabled);
        assert_eq!(first.installed_version.as_deref(), Some("1.0.0"));
        assert_eq!(first.installed_hash.as_deref(), Some("hash-1"));
        let second = &catalog.connectors[1];
        assert!(second.installed);
        assert!(!second.enabled);

        // 不存在的 slug 报错。
        assert!(state
            .connector_market_install(uid, "missing-demo")
            .await
            .is_err());

        // 本地导入：目录名作 id，重复导入拒绝。
        let src = temp.path().join("local-demo");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("mcp.json"),
            r#"{"mcpServers":{"local":{"type":"streamableHttp","url":"http://127.0.0.1:1/mcp"}}}"#,
        )
        .unwrap();
        let view = state
            .connector_import_local(uid, src.to_str().unwrap())
            .unwrap();
        assert_eq!(view.connector_id, "local-demo");
        assert!(!view.enabled);
        assert!(root.join("local-demo/connector.json").is_file());
        assert!(state
            .connector_import_local(uid, src.to_str().unwrap())
            .is_err());
        assert!(state
            .connector_view(uid, "local-demo")
            .unwrap()
            .connector_id
            == "local-demo");
    }

    #[tokio::test]
    async fn sync_once_installs_default_on_writes_cache_and_falls_back_to_cache() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = isolate_app_data_dir();
        let server = MockServer::start().await;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        std::fs::create_dir_all(&root).unwrap();
        let zip = build_market_zip();
        Mock::given(method("GET"))
            .and(path("/auth/partner/connectors"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "connectors": [
                    {
                        "slug": "sync-demo",
                        "name": "同步演示",
                        "version": "1.0.0",
                        "hash": "hash-sync",
                        "sizeBytes": zip.len(),
                        "activation": "default_on",
                        "url": "/auth/partner/connectors/sync-demo/1.0.0/download"
                    },
                    {
                        "slug": "opt-demo",
                        "name": "可选演示",
                        "version": "1.0.0",
                        "hash": "hash-opt",
                        "sizeBytes": zip.len(),
                        "activation": "optional",
                        "url": "/auth/partner/connectors/opt-demo/1.0.0/download"
                    }
                ],
                "catalogHash": "cat-sync"
            })))
            .mount(&server)
            .await;
        for slug in ["sync-demo", "opt-demo"] {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/auth/partner/connectors/{slug}/1.0.0/download"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.clone()))
                .mount(&server)
                .await;
        }

        let state = market_test_state(&server, &root);
        let report = state.connector_sync_once().await.unwrap();
        assert_eq!(report.installed, vec!["sync-demo"]);
        assert_eq!(report.skipped, vec!["opt-demo"]);
        assert_eq!(report.enable, vec!["sync-demo"]);
        assert!(root.join("sync-demo/connector.json").is_file());
        assert!(!root.join("opt-demo").exists());
        // default_on 自动启用（沿用市场安装语义），不做 OAuth / CLI 授权。
        assert!(state.connector_view(LOCAL_USER_ID, "sync-demo").unwrap().enabled);
        assert!(state.connector_view(LOCAL_USER_ID, "opt-demo").is_err());

        // 目录缓存已写。
        let cached = crate::connectors::sync::read_catalog_cache().expect("catalog cache");
        assert_eq!(cached.catalog_hash, "cat-sync");
        assert_eq!(cached.connectors.len(), 2);

        // 网络失败：市场目录回退缓存。
        state
            .platform_auth
            .set_request_base_for_test("http://127.0.0.1:1");
        let catalog = state.connector_market_catalog(LOCAL_USER_ID).await.unwrap();
        assert_eq!(catalog.catalog_hash, "cat-sync");
        assert_eq!(catalog.connectors.len(), 2);
    }

    /// 系统连接器 `pointer-admin`：与平台登录态无关始终可见（系统桶扫描），
    /// 技能随包列出并在启用后加载；CLI 未登录（`preAuth: "cli"`）时不装配 MCP 工具。
    #[test]
    fn system_pointer_admin_visible_regardless_of_login_and_loads_skills() {
        let _guard = isolate_app_data_dir();
        let state = AppState::new();
        let env = state.connector_user_env(LOCAL_USER_ID).unwrap();
        crate::connectors::registry::ensure_connector_buckets(
            env.home_root(),
            false,
            false,
        )
        .unwrap();
        let shared = crate::connectors::registry::shared_system_connectors_dir().unwrap();
        write_pointer_admin_package(&shared);
        assert_eq!(state.connector_rescan(LOCAL_USER_ID).unwrap(), 1);

        // 未登录平台：系统连接器照样可见。
        let views = state.connector_views(LOCAL_USER_ID).unwrap();
        let admin = views
            .iter()
            .find(|v| v.connector_id == "pointer-admin")
            .expect("系统连接器应始终可见");
        assert_eq!(admin.kind, "mcp-stdio-cli");
        assert_eq!(admin.auth_mode, "cli");
        assert_eq!(admin.status, "disabled");
        assert!(admin.skills.is_empty(), "列表只返回元数据，不带技能名");
        assert!(admin.tools.is_empty());
        let admin_detail = state.connector_view(LOCAL_USER_ID, "pointer-admin").unwrap();
        assert_eq!(admin_detail.skills, vec!["pointer-admin".to_string()]);

        // 启用：技能加载；CLI 未登录 → 不装配 MCP 工具。
        state
            .connector_set_enabled(LOCAL_USER_ID, "pointer-admin", true)
            .unwrap();
        let view = state.connector_view(LOCAL_USER_ID, "pointer-admin").unwrap();
        assert!(view.enabled);
        assert!(view.tools.is_empty(), "CLI 未登录不应装配 MCP 工具");
        let skill = state
            .skills_for(LOCAL_USER_ID)
            .get("pointer-admin")
            .expect("启用后应加载连接器技能");
        assert_eq!(skill.plugin_id.as_deref(), Some("connector:pointer-admin"));
        assert!(state
            .skills_for(LOCAL_USER_ID)
            .default_enabled_ids()
            .contains(&"pointer-admin".to_string()));

        // 禁用：技能注销，卡片保留。
        state
            .connector_set_enabled(LOCAL_USER_ID, "pointer-admin", false)
            .unwrap();
        assert!(state.skills_for(LOCAL_USER_ID).get("pointer-admin").is_none());
        let view = state.connector_view(LOCAL_USER_ID, "pointer-admin").unwrap();
        assert!(!view.enabled);
        assert_eq!(view.status, "disabled");
    }

    /// CLI/MCP 运行环境：注入 `CONNECTOR_DIR`、`POINTER_API_BASE`；`pointer-admin`
    /// 额外注入 `POINTER_ADMIN_TOKEN_FILE`（统一用当前会话环境路径），
    /// 其它连接器不注入该变量。
    #[test]
    fn pointer_admin_runtime_env_injects_dir_base_and_token_file() {
        let _guard = isolate_app_data_dir();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors");
        write_pointer_admin_package(&root);
        write_connector(&root, "other-cli", "http://127.0.0.1:1/mcp", None);
        let state = AppState::new();
        state.connectors.set_packages_dir(Some(root));
        state.connectors.scan().unwrap();
        state
            .platform_auth
            .set_request_base_for_test("http://mock-admin/");
        let env = state.connector_user_env(LOCAL_USER_ID).unwrap();

        let admin = state.connectors.get("pointer-admin").unwrap();
        let map = state.connector_runtime_env(env.as_ref(), &admin);
        assert_eq!(
            map.get("CONNECTOR_DIR").map(String::as_str),
            Some(admin.dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            map.get("POINTER_API_BASE").map(String::as_str),
            Some("http://mock-admin")
        );
        let expected_token = env
            .home_root()
            .join(".pointer")
            .join("connectors")
            .join("pointer-admin")
            .join("auth.json");
        assert_eq!(
            map.get("POINTER_ADMIN_TOKEN_FILE").map(String::as_str),
            Some(expected_token.to_string_lossy().as_ref())
        );

        // 非 pointer-admin 连接器不注入 admin token 文件。
        let other = state.connectors.get("other-cli").unwrap();
        let other_map = state.connector_runtime_env(env.as_ref(), &other);
        assert!(!other_map.contains_key("POINTER_ADMIN_TOKEN_FILE"));
        assert_eq!(
            other_map.get("CONNECTOR_DIR").map(String::as_str),
            Some(other.dir.to_string_lossy().as_ref())
        );
    }

}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
