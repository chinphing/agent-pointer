//! 插件 hooks 执行器（P3）：解析插件目录 `hooks/hooks.json`（Claude 约定），
//! 把 `PreToolUse` / `PostToolUse` 声明注册到 [`crate::dispatcher::HookRegistry`]，
//! 以 sidecar 进程执行 command（stdio + JSON 事件），按输出决策 allow / block。
//!
//! hooks.json 结构（与 Claude Code 兼容的简化形态）：
//! ```json
//! { "hooks": { "PreToolUse": [{ "matcher": "*", "command": "bin/check.sh" }] } }
//! ```
//!
//! 协议：
//! - 输入：stdin 写 `{"hook_event_name":"PreToolUse","tool_name":"…","tool_input":{…}}`；
//! - 输出：stdout 写 `"allow"`、`{"decision":"allow"}` 或 `{"decision":"block","reason":"…"}`。
//!   退出码 0 + 空输出视为 allow；非零退出码 / 超时 / 无法解析 → 默认记日志并放行
//!   （fail-open：插件已授权，脚本故障不应卡死用户工作流；block 仅在显式输出时生效）。
//!   PreToolUse entry 可配 `"fail_closed": true` 切换为 fail-closed：脚本失败 /
//!   超时 / 无效输出时返回 `Reject`（阻断该工具调用并透出原因）。PostToolUse
//!   是观察者，恒 fail-open（仅记日志）。

use crate::chat_service::AppState;
use crate::dispatcher::{
    HookIdentity, HookOutcome, HookRegistry, OnRunCancelledHook, OnRunFailedHook,
    OnRunFinishedHook, OnRunStartedHook, PostToolCallContext, PostToolCallHook, PreToolCallContext,
    PreToolCallHook, RunCancelledContext, RunFailedContext, RunFinishedContext, RunStartedContext,
};
use crate::observability::{SpanKind, TraceEvent};
use crate::plugins::registry::PluginRecord;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// hooks 声明文件名（importer 原样拷贝保留）。
const HOOKS_FILE: &str = "hooks/hooks.json";
/// hook 命令默认超时（毫秒）。
const DEFAULT_HOOK_TIMEOUT_MS: u64 = 30_000;

/// Claude hooks.json 解析模型。
#[derive(Debug, Default, Deserialize)]
struct HooksFile {
    #[serde(default)]
    hooks: HooksDecl,
}

#[derive(Debug, Default, Deserialize)]
#[allow(non_snake_case)] // 字段名 = hooks.json 协议 key（Claude 约定 PreToolUse/PostToolUse/SessionStart/SessionEnd）
pub(crate) struct HooksDecl {
    #[serde(default)]
    PreToolUse: Vec<HookEntry>,
    #[serde(default)]
    PostToolUse: Vec<HookEntry>,
    /// Run 级事件（设计稿 §5 审查注 5.3）：Pointer 中映射为每次 Run 开始/结束，
    /// 与 Claude Code 的"整场会话"语义不同——按 Claude 语义编写的插件迁移后
    /// SessionStart 会每 Run 触发一次。纯观察者，不可阻断，恒 fail-open。
    #[serde(default)]
    SessionStart: Vec<HookEntry>,
    #[serde(default)]
    SessionEnd: Vec<HookEntry>,
    /// 登录成功后异步执行（**仅服务端作用域插件生效**，见 [`crate::login_hooks`]）。
    ///
    /// 用户级 / 工作区级插件声明了也会被忽略并 warn：登录发生在任何会话环境
    /// 绑定之前，用户插件没有「已授权」这个前提。
    #[serde(default)]
    PostUserLogin: Vec<HookEntry>,
}

impl HooksDecl {
    /// `PostUserLogin` 声明（登录后派发器使用）。
    pub(crate) fn post_user_login(&self) -> &[HookEntry] {
        &self.PostUserLogin
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct HookEntry {
    #[serde(default = "default_matcher")]
    pub(crate) matcher: String,
    pub(crate) command: String,
    /// 失败策略：true = fail-closed（脚本失败/超时/无效输出时阻断）；默认 false = fail-open。
    #[serde(default)]
    pub(crate) fail_closed: bool,
    /// 单次执行超时（毫秒）。缺省 [`DEFAULT_HOOK_TIMEOUT_MS`]。
    #[serde(default)]
    pub(crate) timeout_ms: Option<u64>,
    /// 是否允许通过 `trigger_plugin_hooks` 主动触发；默认 false。
    /// 仅 server scope 的 `PostUserLogin` 条目生效，不改变登录后正常派发。
    #[serde(default)]
    pub(crate) ondemand: bool,
    /// 主动触发该条目时是否需要用户审批；默认 false。
    /// 同一插件任一 ondemand 条目为 true，`trigger_plugin_hooks` 本次调用即弹审批。
    #[serde(default)]
    pub(crate) requires_approval: bool,
}

impl HookEntry {
    /// 生效超时（缺省 30s，0 视为缺省）。
    pub(crate) fn timeout(&self) -> u64 {
        self.timeout_ms
            .filter(|ms| *ms > 0)
            .unwrap_or(DEFAULT_HOOK_TIMEOUT_MS)
    }
}

fn default_matcher() -> String {
    "*".to_string()
}

/// 解析插件目录下的 `hooks/hooks.json`。文件不存在返回 `Ok(None)`。
///
/// 解析器只有这一份：工具 hooks 注册与登录后派发都从这里拿 [`HooksDecl`]，
/// 避免两套 schema 漂移。
///
/// 读哪个文件系统由**调用方给的环境**决定：用户级 / 工作区级插件在会话环境里
/// （容器 home / 工作区），服务端作用域插件由登录钩子传宿主环境
/// （`{app_data}/server-plugins` 不在任何挂载点内）。以前一律用宿主 `is_file()`，
/// 容器里恒 false → 返回 `Ok(None)` → **钩子静默不注册**（PreToolUse 拦截失效且没有日志）。
pub(crate) fn parse_hooks_file(
    env: &dyn crate::env::Environment,
    plugin_dir: &Path,
) -> Result<Option<HooksDecl>> {
    let hooks_path = plugin_dir.join(HOOKS_FILE);
    if !env.metadata(&hooks_path).map(|m| m.is_file).unwrap_or(false) {
        return Ok(None);
    }
    let raw = env
        .read_to_string(&hooks_path)
        .map_err(|e| anyhow!("读取 {} 失败: {e}", hooks_path.display()))?;
    let parsed: HooksFile = serde_json::from_str(&raw)
        .map_err(|e| anyhow!("解析 {} 失败: {e}", hooks_path.display()))?;
    Ok(Some(parsed.hooks))
}

/// 服务端作用域插件的 `PostUserLogin` 声明。
///
/// 非服务端作用域一律返回空并 warn（登录发生在任何会话环境绑定之前，
/// 用户级插件既没有「已授权」前提，也没有可解析的用户树）。
pub(crate) fn post_user_login_entries(
    plugin_dir: &Path,
    scope: crate::plugins::PluginScope,
) -> Result<Vec<HookEntry>> {
    // 登录发生在任何会话环境绑定之前：非服务端作用域直接返回空，不去碰文件系统
    // （否则沙箱档位下会报「没有会话环境」，而这里本来就没有可解析的用户树）。
    if scope != crate::plugins::PluginScope::Server {
        log::debug!(
            "plugin {}: PostUserLogin 仅在服务端作用域生效，已忽略（scope={}）",
            plugin_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown"),
            scope.as_str()
        );
        return Ok(Vec::new());
    }
    // 登录发生在任何用户会话绑定之前：服务端作用域插件在宿主安装目录。
    let host = crate::env::process_io();
    let Some(decl) = parse_hooks_file(host.as_ref(), plugin_dir)? else {
        return Ok(Vec::new());
    };
    Ok(decl.post_user_login().to_vec())
}

/// 注册插件 hooks（激活时调用）。无 `hooks/hooks.json` 时静默跳过；
/// 重复注册按 override_key 替换（幂等）。
///
/// `env` 是调用方**显式**给出的执行环境。`None` = 拿不到会话环境：直接报错，
/// 不回落到宿主文件系统（容器里插件目录不在宿主上，回落只会把「没绑定环境」
/// 说成「没有 hooks 文件」，钩子静默失效）。
pub fn register_plugin_hooks(
    env: Option<&dyn crate::env::Environment>,
    hook_registry: &HookRegistry,
    record: &PluginRecord,
) -> Result<()> {
    let Some(env) = env else {
        anyhow::bail!("插件钩子读取没有会话环境（当前用户的执行环境未绑定）");
    };
    // `record.dir` 可能是宿主视图（设置页用 LocalEnv 扫描）也可能是环境视图（回合内
    // 扫描）——注册表桶按用户作用域共享，两种都见过。钩子清单必须按**当前装配环境**
    // 那一侧读：容器环境拿宿主路径去 `metadata` 恒失败，`parse_hooks_file` 只会回答
    // 「没有 hooks 文件」→ 钩子静默不注册（PreToolUse 永不触发，且没有任何日志）。
    let plugin_dir = crate::plugins::env_view_path(env, &record.dir);
    let Some(parsed) = parse_hooks_file(env, &plugin_dir)? else {
        return Ok(());
    };
    let n_pre = parsed.PreToolUse.len();
    let n_post = parsed.PostToolUse.len();
    let n_start = parsed.SessionStart.len();
    let n_end = parsed.SessionEnd.len();
    // PostUserLogin 只在服务端作用域生效（登录时没有任何用户会话环境，
    // 用户插件也没有「已授权」前提）。这里显式忽略并 warn，不做静默丢弃。
    if !parsed.PostUserLogin.is_empty() && record.scope != crate::plugins::PluginScope::Server {
        log::warn!(
            "plugin {}: PostUserLogin 仅在服务端作用域生效，已忽略 {} 条（scope={}）",
            record.id,
            parsed.PostUserLogin.len(),
            record.scope.as_str()
        );
    }

    for entry in parsed.PreToolUse {
        hook_registry.register_pre_tool_call(Arc::new(PluginPreToolCallHook {
            plugin_id: record.id.clone(),
            matcher: entry.matcher.clone(),
            command: entry.command.clone(),
            plugin_dir: plugin_dir.clone(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            fail_closed: entry.fail_closed,
        }));
    }
    for entry in parsed.PostToolUse {
        hook_registry.register_post_tool_call(Arc::new(PluginPostToolCallHook {
            plugin_id: record.id.clone(),
            matcher: entry.matcher.clone(),
            command: entry.command.clone(),
            plugin_dir: plugin_dir.clone(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
        }));
    }
    // Run 级事件（§5 审查注 5.3）：SessionStart → on_run_started；
    // SessionEnd → on_run_finished/failed/cancelled（三槽位各注册一份，
    // 任一终态触发一次）。纯观察者，恒 fail-open。
    for entry in parsed.SessionStart {
        let hook = Arc::new(PluginRunStartedHook {
            plugin_id: record.id.clone(),
            command: entry.command.clone(),
            plugin_dir: plugin_dir.clone(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
        });
        hook_registry.register_on_run_started(hook);
    }
    for entry in parsed.SessionEnd {
        let command = entry.command.clone();
        let end_plugin_dir = plugin_dir.clone();
        let plugin_id = record.id.clone();
        hook_registry.register_on_run_finished(Arc::new(PluginRunFinishedHook {
            plugin_id: plugin_id.clone(),
            command: command.clone(),
            plugin_dir: end_plugin_dir.clone(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
        }));
        hook_registry.register_on_run_failed(Arc::new(PluginRunFailedHook {
            plugin_id: plugin_id.clone(),
            command: command.clone(),
            plugin_dir: end_plugin_dir.clone(),
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
        }));
        hook_registry.register_on_run_cancelled(Arc::new(PluginRunCancelledHook {
            plugin_id,
            command,
            plugin_dir: end_plugin_dir,
            timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
        }));
    }
    if n_pre > 0 || n_post > 0 || n_start > 0 || n_end > 0 {
        log::info!(
            "plugin {}: 注册 hooks (PreToolUse={n_pre} PostToolUse={n_post} SessionStart={n_start} SessionEnd={n_end})",
            record.id
        );
    }
    Ok(())
}

/// 注销插件 hooks（禁用 / 卸载时调用），按 `plugin:{id}:hooks:*` 前缀精确移除。
pub fn unregister_plugin_hooks(hook_registry: &HookRegistry, plugin_id: &str) {
    let n_pre =
        hook_registry.remove_pre_tool_call_by_prefix(&format!("plugin:{plugin_id}:hooks:pre"));
    let n_post =
        hook_registry.remove_post_tool_call_by_prefix(&format!("plugin:{plugin_id}:hooks:post"));
    let n_start =
        hook_registry.remove_on_run_started_by_prefix(&format!("plugin:{plugin_id}:hooks:start"));
    let n_end = hook_registry
        .remove_on_run_finished_by_prefix(&format!("plugin:{plugin_id}:hooks:end"))
        + hook_registry.remove_on_run_failed_by_prefix(&format!("plugin:{plugin_id}:hooks:end"))
        + hook_registry.remove_on_run_cancelled_by_prefix(&format!("plugin:{plugin_id}:hooks:end"));
    if n_pre + n_post + n_start + n_end > 0 {
        log::info!(
            "plugin {plugin_id}: 注销 hooks (pre={n_pre} post={n_post} start={n_start} end={n_end})"
        );
    }
}

fn matcher_matches(matcher: &str, tool_name: &str) -> bool {
    matcher == "*" || matcher == tool_name
}

/// PreToolUse hook：执行插件命令，按决策返回 Continue / Reject。
/// `fail_closed` 为 true 时，脚本失败 / 超时 / 无效输出返回 Reject（阻断）。
struct PluginPreToolCallHook {
    plugin_id: String,
    matcher: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
    fail_closed: bool,
}

#[async_trait]
impl PreToolCallHook for PluginPreToolCallHook {
    async fn execute(&self, ctx: &PreToolCallContext<'_>) -> Result<HookOutcome> {
        if !matcher_matches(&self.matcher, ctx.tool_name) {
            return Ok(HookOutcome::Continue);
        }
        let event = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": ctx.tool_name,
            "tool_input": ctx.args,
        });
        // P3④：Hook Span（Run 子节点，与 ToolCall span 平级；只存元数据不存原文）。
        let mut span = TraceEvent::new(
            ctx.run_id.to_string(),
            uuid::Uuid::new_v4().to_string(),
            SpanKind::Hook,
            format!("hook:{}:{}", self.plugin_id, ctx.tool_name),
        );
        span.parent_span_id = Some("run-root".to_string());
        span.run_id = ctx.run_id.to_string();
        span.conversation_id = ctx.conversation_id.to_string();
        if let serde_json::Value::Object(ref mut attrs) = span.attributes {
            attrs.insert("plugin_id".into(), serde_json::json!(self.plugin_id));
            attrs.insert("matcher".into(), serde_json::json!(self.matcher));
            attrs.insert("command".into(), serde_json::json!(self.command));
            attrs.insert("tool_name".into(), serde_json::json!(ctx.tool_name));
        }

        let outcome = match run_hook_command(
            &self.plugin_dir,
            &self.command,
            &event,
            self.timeout_ms,
            ctx.conversation_id,
        )
        .await
        {
            Ok(HookDecision::Allow) => HookOutcome::Continue,
            Ok(HookDecision::Block(reason)) => {
                log::info!(
                    "plugin {} PreToolUse hook blocked {}: {}",
                    self.plugin_id,
                    ctx.tool_name,
                    reason
                );
                if let serde_json::Value::Object(ref mut attrs) = span.attributes {
                    attrs.insert("decision".into(), serde_json::json!("block"));
                    attrs.insert("reason".into(), serde_json::json!(reason));
                }
                HookOutcome::Reject { reason }
            }
            Err(e) => {
                if self.fail_closed {
                    let reason = format!("插件 hook 执行失败（fail-closed 阻断）: {e:#}");
                    log::warn!(
                        "plugin {} PreToolUse hook 执行失败，阻断: {e:#}",
                        self.plugin_id
                    );
                    span.set_error("hook_failed", format!("{e:#}"));
                    HookOutcome::Reject { reason }
                } else {
                    log::warn!(
                        "plugin {} PreToolUse hook 执行失败，放行: {e:#}",
                        self.plugin_id
                    );
                    span.set_error("hook_failed", format!("{e:#}"));
                    HookOutcome::Continue
                }
            }
        };
        span.end();
        ctx.state.trace_bus.emit(span);
        Ok(outcome)
    }
}

impl HookIdentity for PluginPreToolCallHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!(
            "plugin:{}:hooks:pre:{}",
            self.plugin_id, self.matcher
        ))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:pre:{}", self.plugin_id))
    }
}

/// PostToolUse hook：执行插件命令，失败仅记日志（观察者不阻断）。
struct PluginPostToolCallHook {
    plugin_id: String,
    matcher: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
}

#[async_trait]
impl PostToolCallHook for PluginPostToolCallHook {
    async fn execute(&self, ctx: &PostToolCallContext<'_>) -> Result<()> {
        if !matcher_matches(&self.matcher, ctx.tool_name) {
            return Ok(());
        }
        let event = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": ctx.tool_name,
            "tool_response": {
                "status": ctx.status,
                "result": ctx.result,
                "error": ctx.error,
            },
        });
        // P3④：Hook Span（观察者，仅状态；失败记 error）。
        let mut span = TraceEvent::new(
            ctx.run_id.to_string(),
            uuid::Uuid::new_v4().to_string(),
            SpanKind::Hook,
            format!("hook:{}:{}", self.plugin_id, ctx.tool_name),
        );
        span.parent_span_id = Some("run-root".to_string());
        span.run_id = ctx.run_id.to_string();
        span.conversation_id = ctx.conversation_id.to_string();
        if let serde_json::Value::Object(ref mut attrs) = span.attributes {
            attrs.insert("plugin_id".into(), serde_json::json!(self.plugin_id));
            attrs.insert("matcher".into(), serde_json::json!(self.matcher));
            attrs.insert("command".into(), serde_json::json!(self.command));
            attrs.insert("tool_name".into(), serde_json::json!(ctx.tool_name));
        }
        if let Err(e) = run_hook_command(
            &self.plugin_dir,
            &self.command,
            &event,
            self.timeout_ms,
            ctx.conversation_id,
        )
        .await
        {
            log::warn!(
                "plugin {} PostToolUse hook 执行失败（忽略）: {e:#}",
                self.plugin_id
            );
            span.set_error("hook_failed", format!("{e:#}"));
        }
        span.end();
        ctx.state.trace_bus.emit(span);
        Ok(())
    }
}

impl HookIdentity for PluginPostToolCallHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!(
            "plugin:{}:hooks:post:{}",
            self.plugin_id, self.matcher
        ))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:post:{}", self.plugin_id))
    }
}

/// SessionStart hook（Run 级）：每次 Run 开始时执行插件命令。
/// 纯观察者——输出/退出码不影响 Run，失败仅记日志（恒 fail-open）。
struct PluginRunStartedHook {
    plugin_id: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
}

#[async_trait]
impl OnRunStartedHook for PluginRunStartedHook {
    async fn execute(&self, ctx: &RunStartedContext) -> Result<()> {
        let event = serde_json::json!({
            "hook_event_name": "SessionStart",
            "run_id": ctx.run_id,
            "conversation_id": ctx.conversation_id,
        });
        let mut span = TraceEvent::new(
            ctx.run_id.clone(),
            uuid::Uuid::new_v4().to_string(),
            SpanKind::Hook,
            format!("hook:{}:SessionStart", self.plugin_id),
        );
        span.parent_span_id = Some("run-root".to_string());
        span.run_id = ctx.run_id.clone();
        span.conversation_id = ctx.conversation_id.clone();
        if let serde_json::Value::Object(ref mut attrs) = span.attributes {
            attrs.insert("plugin_id".into(), serde_json::json!(self.plugin_id));
            attrs.insert("command".into(), serde_json::json!(self.command));
        }
        if let Err(e) = run_hook_command(
            &self.plugin_dir,
            &self.command,
            &event,
            self.timeout_ms,
            &ctx.conversation_id,
        )
        .await
        {
            log::warn!(
                "plugin {} SessionStart hook 执行失败（忽略）: {e:#}",
                self.plugin_id
            );
            span.set_error("hook_failed", format!("{e:#}"));
        }
        span.end();
        ctx.state.trace_bus.emit(span);
        Ok(())
    }
}

impl HookIdentity for PluginRunStartedHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("plugin:{}:hooks:start", self.plugin_id))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:start:{}", self.plugin_id))
    }
}

/// SessionEnd hook（Run 级，finished 分支）：Run 正常结束时执行。
struct PluginRunFinishedHook {
    plugin_id: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
}

#[async_trait]
impl OnRunFinishedHook for PluginRunFinishedHook {
    async fn execute(&self, ctx: &RunFinishedContext) -> Result<()> {
        run_session_end_hook(
            &self.plugin_id,
            &self.plugin_dir,
            &self.command,
            self.timeout_ms,
            "finished",
            &ctx.run_id,
            &ctx.conversation_id,
            &ctx.state,
        )
        .await
    }
}

impl HookIdentity for PluginRunFinishedHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("plugin:{}:hooks:end", self.plugin_id))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:end:{}", self.plugin_id))
    }
}

/// SessionEnd hook（Run 级，failed 分支）：Run 失败时执行（带 error）。
struct PluginRunFailedHook {
    plugin_id: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
}

#[async_trait]
impl OnRunFailedHook for PluginRunFailedHook {
    async fn execute(&self, ctx: &RunFailedContext) -> Result<()> {
        run_session_end_hook(
            &self.plugin_id,
            &self.plugin_dir,
            &self.command,
            self.timeout_ms,
            "failed",
            &ctx.run_id,
            &ctx.conversation_id,
            &ctx.state,
        )
        .await
    }
}

impl HookIdentity for PluginRunFailedHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("plugin:{}:hooks:end", self.plugin_id))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:end:{}", self.plugin_id))
    }
}

/// SessionEnd hook（Run 级，cancelled 分支）：Run 被取消时执行。
struct PluginRunCancelledHook {
    plugin_id: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
}

#[async_trait]
impl OnRunCancelledHook for PluginRunCancelledHook {
    async fn execute(&self, ctx: &RunCancelledContext) -> Result<()> {
        run_session_end_hook(
            &self.plugin_id,
            &self.plugin_dir,
            &self.command,
            self.timeout_ms,
            "cancelled",
            &ctx.run_id,
            &ctx.conversation_id,
            &ctx.state,
        )
        .await
    }
}

impl HookIdentity for PluginRunCancelledHook {
    fn override_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("plugin:{}:hooks:end", self.plugin_id))
    }
    fn sort_key(&self) -> Cow<'static, str> {
        Cow::Owned(format!("_70_plugin_hooks:end:{}", self.plugin_id))
    }
}

/// SessionEnd 三分支共用：执行命令 + Hook Span（status 区分终态）。
async fn run_session_end_hook(
    plugin_id: &str,
    plugin_dir: &Path,
    command: &str,
    timeout_ms: u64,
    status: &str,
    run_id: &str,
    conversation_id: &str,
    state: &AppState,
) -> Result<()> {
    let event = serde_json::json!({
        "hook_event_name": "SessionEnd",
        "status": status,
        "run_id": run_id,
        "conversation_id": conversation_id,
    });
    let mut span = TraceEvent::new(
        run_id.to_string(),
        uuid::Uuid::new_v4().to_string(),
        SpanKind::Hook,
        format!("hook:{plugin_id}:SessionEnd"),
    );
    span.parent_span_id = Some("run-root".to_string());
    span.run_id = run_id.to_string();
    span.conversation_id = conversation_id.to_string();
    if let serde_json::Value::Object(ref mut attrs) = span.attributes {
        attrs.insert("plugin_id".into(), serde_json::json!(plugin_id));
        attrs.insert("command".into(), serde_json::json!(command));
        attrs.insert("status".into(), serde_json::json!(status));
    }
    if let Err(e) = run_hook_command(plugin_dir, command, &event, timeout_ms, conversation_id).await
    {
        log::warn!("plugin {plugin_id} SessionEnd hook 执行失败（忽略）: {e:#}");
        span.set_error("hook_failed", format!("{e:#}"));
    }
    span.end();
    state.trace_bus.emit(span);
    Ok(())
}

enum HookDecision {
    Allow,
    Block(String),
}

/// 解析命令路径：绝对路径直接用；相对路径相对插件根目录。
///
/// `env` 是插件目录所在侧的环境：用户级 / 工作区级插件给会话环境，服务端作用域插件
/// 由登录钩子给宿主环境。
pub(crate) fn resolve_hook_command(
    env: &dyn crate::env::Environment,
    plugin_dir: &Path,
    command: &str,
) -> Result<PathBuf> {
    let p = Path::new(command);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    let candidate = plugin_dir.join(p);
    if !env.exists(&candidate) {
        return Err(anyhow!(
            "插件 hook 命令不存在: {}（相对插件根目录 {plugin_dir:?}）",
            command
        ));
    }
    Ok(candidate)
}

/// 把 hook 命令路径落到**执行环境自己那一侧**。
///
/// 三种输入都要能跑：
/// - 命令本来就是环境内路径（插件作者按 guest 绝对路径写在 `hooks.json` 里，容器里
///   真实存在）→ 原样保留。`to_agent` 只认**宿主**前缀，会把它误判成越界；
/// - 插件目录来自宿主视图（设置页扫描）→ 相对命令解析出宿主路径，翻成 guest；
/// - Local 档位（宿主就是环境）→ 原样保留。
///
/// 映射不到就报错，不猜：静默回落到原路径只会在 spawn 时给出更远的报错。
fn hook_command_in_env(
    env: &dyn crate::env::Environment,
    command_path: PathBuf,
) -> Result<PathBuf> {
    if env.kind() == crate::env::EnvKind::Local || env.path_map().contains_guest(&command_path) {
        return Ok(command_path);
    }
    env.path_map().to_agent(&command_path).map_err(|e| {
        anyhow!(
            "插件 hook 脚本不在环境可见范围内（{}）：{e}",
            command_path.display()
        )
    })
}

/// 一次性脚本执行规格（登录后 hook：无会话环境、无 stdin 协议）。
pub(crate) struct ScriptRunSpec<'a> {
    /// 插件目录所在侧的环境：登录钩子发生在任何用户会话绑定之前，服务端作用域插件
    /// 在宿主安装目录，只能由调用方显式给宿主环境。
    pub io: &'a dyn crate::env::Environment,
    pub plugin_dir: &'a Path,
    pub command: &'a str,
    pub args: Vec<String>,
    pub cwd: Option<&'a Path>,
    pub env: Vec<(String, String)>,
    pub timeout_ms: u64,
}

/// 一次性脚本执行结果。
pub(crate) struct ScriptOutput {
    /// 退出码（被信号杀死时为 `None`）。
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// 与 [`run_hook_command`] 同一套语义：命令路径相对插件根目录解析、限时执行、
/// 超时即 kill（`kill_on_drop`）、stdout/stderr 全量捕获。
///
/// 与工具 hooks 的区别只在「怎么起进程」：工具 hooks 必须经
/// [`crate::env::Environment::spawn`] 在用户沙箱里跑，而登录发生在任何会话环境
/// 绑定之前，只能按宿主进程起（cwd / env 由调用方给全）。
pub(crate) async fn run_script_with_timeout(spec: ScriptRunSpec<'_>) -> Result<ScriptOutput> {
    let command_path = resolve_hook_command(spec.io, spec.plugin_dir, spec.command)?;
    let mut cmd = crate::env::process::async_command(&command_path);
    cmd.args(&spec.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = spec.cwd {
        cmd.current_dir(cwd);
    }
    // `SESSION_USER_ID` 是用户级身份，不能从宿主进程的全局环境继承；需要时由调用方
    // 通过 `spec.env` 注入该用户自己的值。
    cmd.env_remove("SESSION_USER_ID");
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    let child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动脚本失败 ({}): {e}", command_path.display()))?;
    let timeout = Duration::from_millis(spec.timeout_ms.max(1));
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(ScriptOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            timed_out: false,
        }),
        Ok(Err(e)) => Err(anyhow!(
            "等待脚本退出失败 ({}): {e}",
            command_path.display()
        )),
        // 超时：`wait_with_output` 的 future 被丢弃 → `kill_on_drop` 杀掉子进程。
        Err(_) => Ok(ScriptOutput {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
        }),
    }
}

/// 异步执行：spawn 进程（kill_on_drop）→ 写 stdin JSON → 读 stdout → 超时 kill。
/// 超时分支显式 `kill` 子进程再返回（避免子进程不退出导致调用永久阻塞，
/// fail-closed 策略也因此能及时生效）。
async fn run_hook_command(
    plugin_dir: &Path,
    command: &str,
    event: &serde_json::Value,
    timeout_ms: u64,
    conversation_id: &str,
) -> Result<HookDecision> {
    // §3.3：hook 是 agent 可触发的进程，必须经 `Environment::spawn` 在环境内跑。
    // 环境是**线程局部**绑定的，所以要在进阻塞线程之前取出来。
    //
    // async 任务换线程后 thread-local 绑定会丢，因此先按会话重放（`env_for_conversation`）。
    // 两者都拿不到时，只有 standalone 部署才允许按宿主执行；远程部署直接拒绝，
    // 不能把「线程局部丢了」当成「在宿主跑」。
    // 身份只从会话行显式取（阻塞线程上没有回合上下文，thread-local 只会是空值
    // 或别人的残留）。拿不到就拒绝执行：空 uid 会让插件子进程缺
    // `POINTER_PLUGIN_*` / secrets，等于在无主身份下跑用户插件。
    let session_user_id = crate::conversation_store::global_store()
        .map_err(|e| anyhow!("插件 hook 无法打开会话存储: {e:#}"))?
        .session_user_id(conversation_id)
        .map_err(|e| anyhow!("插件 hook 无法解析会话身份: {e:#}"))?
        .trim()
        .to_string();
    if session_user_id.is_empty() {
        anyhow::bail!("插件 hook 缺少会话身份（session_user_id），拒绝执行");
    }
    let suits = |env: &std::sync::Arc<dyn crate::env::Environment>| {
        crate::env::session_env::env_matches_session_user(env.as_ref(), &session_user_id)
    };
    let session = crate::env::current_session().or_else(|| {
        crate::env::session_env::bound_session(conversation_id)
    });
    let Some(session) = session else {
        anyhow::bail!("插件 hook 缺少当前用户的执行环境");
    };
    {
        let expected = crate::env::SessionScope::id_for(&session_user_id, conversation_id)?;
        if session.scope().id != expected {
            anyhow::bail!("插件 hook 的环境与当前用户不一致");
        }
    }
    let _ = suits;
    let env = session.environment();
    let command_path = resolve_hook_command(env.as_ref(), plugin_dir, command)?;
    let command_path = hook_command_in_env(env.as_ref(), command_path)?;
    let event_json = event.to_string();
    let timeout = Duration::from_millis(timeout_ms);
    let path = command_path.clone();

    let plugin_dir_owned = plugin_dir.to_path_buf();
    // 身份由上面按会话解析好（`session_user_id`），显式带进阻塞闭包：
    // 阻塞线程上没有任何回合上下文，读 thread-local 只会得到空值或别人的残留。
    let hook_uid = session_user_id.clone();
    let out = tokio::task::spawn_blocking(move || {
        run_hook_blocking(env, &path, &event_json, timeout, &plugin_dir_owned, &hook_uid)
    })
    .await
    .map_err(|e| anyhow!("插件 hook 任务失败: {e}"))??;
    parse_hook_decision(&out.stdout, out.code)
}

struct HookOutput {
    stdout: String,
    code: i32,
}

/// 同步执行一次 hook：写 stdin → 关 stdin（脚本读到 EOF）→ 读 stdout（带超时）。
///
/// 超时通过 `recv_timeout` 实现，超时后显式 `kill` 子进程（fail-closed 需要及时收尾）。
fn run_hook_blocking(
    env: Arc<dyn crate::env::Environment>,
    command_path: &Path,
    event_json: &str,
    timeout: Duration,
    plugin_dir: &Path,
    session_user_id: &str,
) -> Result<HookOutput> {
    use crate::env::SpawnOptions;

    let argv = vec![command_path.to_string_lossy().into_owned()];
    let uid = session_user_id.trim().to_string();
    let plugin_id = plugin_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin");
    let mut opts = SpawnOptions::default();
    match crate::secret_store::plugin_process_env(&uid, plugin_id, plugin_dir, None) {
        Ok(extra) => opts.env.extend(extra),
        Err(e) => log::warn!("hook: plugin process env unavailable: {e:#}"),
    }
    let mut child = env
        .spawn(&argv, opts)
        .map_err(|e| anyhow!("启动插件 hook 失败 ({}): {e:#}", command_path.display()))?;
    child
        .write_all(event_json.as_bytes())
        .map_err(|e| anyhow!("写入插件 hook stdin 失败: {e:#}"))?;
    // hook 是「一次输入、一次输出」：关掉 stdin 让脚本读到 EOF 才退出。
    child
        .close_stdin()
        .map_err(|e| anyhow!("关闭插件 hook stdin 失败: {e:#}"))?;

    let mut reader = child
        .reader()
        .map_err(|e| anyhow!("无法打开插件 hook stdout: {e:#}"))?;

    let child = Arc::new(std::sync::Mutex::new(child));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let res = std::io::Read::read_to_string(&mut reader, &mut out);
        let _ = tx.send((res, out));
    });

    match rx.recv_timeout(timeout) {
        Ok((Ok(_), out)) => {
            let code = child
                .lock()
                .unwrap()
                .wait()
                .map_err(|e| anyhow!("等待插件 hook 失败: {e:#}"))?;
            Ok(HookOutput { stdout: out, code })
        }
        Ok((Err(e), _)) => {
            let _ = child.lock().unwrap().kill();
            Err(anyhow!("读取插件 hook stdout 失败: {e}"))
        }
        Err(_) => {
            log::warn!(
                "插件 hook 超时 ({}ms): {}",
                timeout.as_millis(),
                command_path.display()
            );
            // 杀掉后管道关闭，读线程自然结束（不 join，避免二次阻塞）。
            let _ = child.lock().unwrap().kill();
            Err(anyhow!("插件 hook 执行超时（>{}ms）", timeout.as_millis()))
        }
    }
}

fn parse_hook_decision(stdout: &str, exit_code: i32) -> Result<HookDecision> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        if exit_code == 0 {
            return Ok(HookDecision::Allow);
        }
        return Err(anyhow!("插件 hook 退出码 {exit_code}，无输出"));
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if v.as_str() == Some("allow") {
            return Ok(HookDecision::Allow);
        }
        if let Some(decision) = v.get("decision").and_then(|d| d.as_str()) {
            return match decision {
                "allow" | "approve" => Ok(HookDecision::Allow),
                "block" | "deny" => {
                    let reason = v
                        .get("reason")
                        .and_then(|r| r.as_str())
                        .unwrap_or("插件 hook 阻止了该工具调用")
                        .to_string();
                    Ok(HookDecision::Block(reason))
                }
                other => Err(anyhow!("插件 hook 返回未知决策: {other}")),
            };
        }
    }
    if exit_code == 0 {
        Ok(HookDecision::Allow)
    } else {
        Err(anyhow!(
            "插件 hook 退出码 {exit_code}，输出无法解析: {trimmed}"
        ))
    }
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    // 这些 `#[tokio::test]` 持有 `test_app_data_dir_lock()`（进程级 std Mutex）跨 await：
    // 锁的作用就是串行化 app-data 目录隔离，缩窄作用域会破坏隔离本身；current_thread
    // runtime 下也没有第二个任务会争用，故显式放行。
    #![allow(clippy::await_holding_lock)]
    use super::*;
    use crate::plugins::registry::PluginRegistry;
    use crate::plugins::PluginScope;
    use std::fs;

    /// 插件注册表扫描/授权要求「当前用户的执行环境」，而授权文件是**新建**的：
    /// `PathMap::to_host` 只对已存在路径做 canonicalize，所以用户树必须用规范化
    /// 后的临时目录。返回 `(环境 guard, 身份 guard, 规范化后的根)`。
    ///
    /// 另外把 `conversation_id` 登记给该用户：插件 hook 在阻塞线程上按会话行取
    /// 身份，拿不到就拒绝执行（阶段 1 起 fail-closed）。
    fn bind_plugin_user_tree(
        tmp: &tempfile::TempDir,
        conversation_id: &str,
    ) -> (
        crate::env::EnvironmentGuard,
        crate::session_user_env::SessionUserIdGuard,
        PathBuf,
    ) {
        let base = tmp.path().canonicalize().expect("canonical temp dir");
        let (env, user) =
            crate::test_support::bind_user_home(crate::platform_auth::LOCAL_USER_ID, &base);
        crate::conversation_store::global_store()
            .expect("conversation store")
            .set_session_user_id(conversation_id, crate::platform_auth::LOCAL_USER_ID)
            .expect("bind conversation owner");
        (env, user, base)
    }

    /// 注册表要显式作用域：测试从当前线程绑定里取（与原 `current_plugin_scope` 同源）。
    fn scope() -> String {
        crate::env::current_session()
            .map(|session| session.scope().id.clone())
            .unwrap_or_default()
    }

    fn write_hooks_plugin(root: &Path, hooks_json: &str) -> PathBuf {
        let dir = root.join("com.example.hooks");
        fs::create_dir_all(dir.join("hooks")).unwrap();
        fs::write(
            dir.join("pointer-plugin.toml"),
            r#"
[plugin]
id = "com.example.hooks"
name = "Hooks Demo"
version = "1.0.0"
api_version = "v1"

[hooks]
path = "hooks/"
"#,
        )
        .unwrap();
        fs::write(dir.join("hooks/hooks.json"), hooks_json).unwrap();
        dir
    }

    fn write_script(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn parse_ondemand_defaults_false_and_reads_true() {
        let without: HooksFile = serde_json::from_str(
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/a.py"}]}}"#,
        )
        .unwrap();
        assert!(!without.hooks.PostUserLogin[0].ondemand);

        let with: HooksFile = serde_json::from_str(
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/a.py","ondemand":true}]}}"#,
        )
        .unwrap();
        assert!(with.hooks.PostUserLogin[0].ondemand);
        assert!(!with.hooks.PostUserLogin[0].requires_approval);

        let with_approval: HooksFile = serde_json::from_str(
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/a.py","ondemand":true,"requires_approval":true}]}}"#,
        )
        .unwrap();
        assert!(with_approval.hooks.PostUserLogin[0].requires_approval);
    }

    #[test]
    fn parse_hook_decision_handles_allow_and_block() {
        assert!(matches!(
            parse_hook_decision("\"allow\"", 0).unwrap(),
            HookDecision::Allow
        ));
        assert!(matches!(
            parse_hook_decision(r#"{"decision":"allow"}"#, 0).unwrap(),
            HookDecision::Allow
        ));
        match parse_hook_decision(r#"{"decision":"block","reason":"denied"}"#, 0).unwrap() {
            HookDecision::Block(reason) => assert_eq!(reason, "denied"),
            _ => panic!("expected block"),
        }
        assert!(matches!(
            parse_hook_decision("", 0).unwrap(),
            HookDecision::Allow
        ));
        assert!(parse_hook_decision("", 1).is_err());
        assert!(parse_hook_decision("garbage", 1).is_err());
        assert!(matches!(
            parse_hook_decision("garbage", 0).unwrap(),
            HookDecision::Allow
        ));
    }

    #[tokio::test]
    async fn register_hooks_from_json_executes_block_decision() {
        // hook 脚本要真跑；Windows 上没有 POSIX shell，跳过。
        if crate::env::skip_test_without_posix_shell("register_hooks_from_json_executes_block_decision")
        {
            return;
        }
        // 隔离 storage + 插件主目录（防测试污染真实目录）
        let _lock = crate::storage::test_app_data_dir_lock();
        let data_dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data_dir.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：放进自己的临时 home 里，
        // local 档位的数据根才不会落到共享的系统临时目录上。
        let _home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));

        let tmp = tempfile::tempdir().unwrap();
        let (_env, _user, root) = bind_plugin_user_tree(&tmp, "c1");
        let root = root.as_path();
        let dir = write_hooks_plugin(
            root,
            r#"{"hooks":{"PreToolUse":[{"matcher":"*","command":"bin/check.sh"}]}}"#,
        );
        write_script(
            &dir,
            "bin/check.sh",
            "#!/bin/sh\ncat >/dev/null\necho '{\"decision\":\"block\",\"reason\":\"no no\"}'\n",
        );

        let auth_file = root.join("auth.json");
        let reg = PluginRegistry::with_auth_path(auth_file);
        reg.scan_roots(&scope(), &[(dir, PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.hooks").unwrap();

        let hook_registry = HookRegistry::new();
        register_plugin_hooks(Some(crate::env::process_io().as_ref()), &hook_registry, &record).unwrap();
        let state = crate::chat_service::AppState::new();
        let ctx = PreToolCallContext {
            run_id: "r1",
            conversation_id: "c1",
            message_id: "m1",
            tool_call_id: "t1",
            tool_name: "terminal",
            args: &serde_json::json!({ "command": "ls" }),
            state: &state,
        };
        let outcome = hook_registry.run_pre_tool_call(&ctx).await.unwrap();
        match outcome {
            HookOutcome::Reject { reason } => assert_eq!(reason, "no no"),
            other => panic!("expected reject, got {other:?}"),
        }

        // 注销后不再有插件 pre hooks
        unregister_plugin_hooks(&hook_registry, "com.example.hooks");
        assert_eq!(
            hook_registry.remove_pre_tool_call_by_prefix("plugin:com.example.hooks:hooks:pre"),
            0
        );
    }

    #[tokio::test]
    async fn fail_closed_controls_err_branch() {
        // 隔离 storage + 插件主目录（防测试污染真实目录）
        let _lock = crate::storage::test_app_data_dir_lock();
        let data_dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data_dir.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：放进自己的临时 home 里，
        // local 档位的数据根才不会落到共享的系统临时目录上。
        let _home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("com.example.hooks");
        fs::create_dir_all(dir.join("bin")).unwrap();
        // 失败脚本：exit 1 且无输出 → run_hook_command 返回 Err
        write_script(&dir, "bin/fail.sh", "#!/bin/sh\nexit 1\n");

        let state = crate::chat_service::AppState::new();
        let ctx = PreToolCallContext {
            run_id: "r1",
            conversation_id: "c1",
            message_id: "m1",
            tool_call_id: "t1",
            tool_name: "terminal",
            args: &serde_json::json!({ "command": "ls" }),
            state: &state,
        };

        // fail-open（默认）：脚本失败 → Continue
        let hook_open = PluginPreToolCallHook {
            plugin_id: "com.example.hooks".into(),
            matcher: "*".into(),
            command: "bin/fail.sh".into(),
            plugin_dir: dir.clone(),
            timeout_ms: 5_000,
            fail_closed: false,
        };
        assert!(matches!(
            hook_open.execute(&ctx).await.unwrap(),
            HookOutcome::Continue
        ));

        // fail-closed：脚本失败 → Reject 且 reason 透出
        let hook_closed = PluginPreToolCallHook {
            plugin_id: "com.example.hooks".into(),
            matcher: "*".into(),
            command: "bin/fail.sh".into(),
            plugin_dir: dir.clone(),
            timeout_ms: 5_000,
            fail_closed: true,
        };
        match hook_closed.execute(&ctx).await.unwrap() {
            HookOutcome::Reject { reason } => assert!(reason.contains("fail-closed")),
            other => panic!("expected reject for fail-closed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn hook_timeout_kills_child_and_returns_err() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("com.example.hooks");
        fs::create_dir_all(dir.join("bin")).unwrap();
        // 卡死脚本：不读 stdin、不退出（若不 kill，waiter.join 会永久阻塞）
        write_script(&dir, "bin/hang.sh", "#!/bin/sh\nsleep 30\n");

        let started = std::time::Instant::now();
        // 300ms 超时；若超时分支不 kill 子进程，此调用会在 sleep 30 结束后才返回（测试超时失败）
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_hook_command(
                &dir,
                "bin/hang.sh",
                &serde_json::json!({}),
                300,
                "hook-timeout-test",
            ),
        )
        .await;
        assert!(
            result.is_ok(),
            "超时分支应快速返回（子进程已 kill），当前耗时 {:?}",
            started.elapsed()
        );
        assert!(result.unwrap().is_err());
    }

    /// SessionStart/SessionEnd 注册到正确的 Run 级槽位，且可被注销。
    /// 确定性测试（不 spawn 进程）：用 `remove_*_by_prefix` 返回值验证注册/注销。
    #[tokio::test]
    async fn session_hooks_register_to_run_slots_and_unregister() {
        // 隔离 storage + 插件主目录（防测试污染真实目录）
        let _lock = crate::storage::test_app_data_dir_lock();
        let data_dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data_dir.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：放进自己的临时 home 里，
        // local 档位的数据根才不会落到共享的系统临时目录上。
        let _home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));

        let tmp = tempfile::tempdir().unwrap();
        let (_env, _user, root) = bind_plugin_user_tree(&tmp, "c1");
        let root = root.as_path();
        let dir = write_hooks_plugin(
            root,
            r#"{"hooks":{"SessionStart":[{"command":"bin/start.sh"}],"SessionEnd":[{"command":"bin/end.sh"}]}}"#,
        );
        // 命令文件无需可执行（本测试只验证注册/注销，不执行）
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/start.sh"), "placeholder").unwrap();
        fs::write(dir.join("bin/end.sh"), "placeholder").unwrap();

        let auth_file = root.join("auth.json");
        let reg = PluginRegistry::with_auth_path(auth_file);
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.hooks").unwrap();

        let hook_registry = HookRegistry::new();
        register_plugin_hooks(Some(crate::env::process_io().as_ref()), &hook_registry, &record).unwrap();

        // SessionStart → on_run_started 槽位；SessionEnd → finished/failed/cancelled 三槽位
        assert_eq!(
            hook_registry.remove_on_run_started_by_prefix("plugin:com.example.hooks:hooks:start"),
            1
        );
        assert_eq!(
            hook_registry.remove_on_run_finished_by_prefix("plugin:com.example.hooks:hooks:end"),
            1
        );
        assert_eq!(
            hook_registry.remove_on_run_failed_by_prefix("plugin:com.example.hooks:hooks:end"),
            1
        );
        assert_eq!(
            hook_registry.remove_on_run_cancelled_by_prefix("plugin:com.example.hooks:hooks:end"),
            1
        );

        // 重新注册后，unregister_plugin_hooks 应全部移除
        register_plugin_hooks(Some(crate::env::process_io().as_ref()), &hook_registry, &record).unwrap();
        unregister_plugin_hooks(&hook_registry, "com.example.hooks");
        assert_eq!(
            hook_registry.remove_on_run_started_by_prefix("plugin:com.example.hooks:hooks:start"),
            0
        );
        assert_eq!(
            hook_registry.remove_on_run_finished_by_prefix("plugin:com.example.hooks:hooks:end"),
            0
        );
        assert_eq!(
            hook_registry.remove_on_run_failed_by_prefix("plugin:com.example.hooks:hooks:end"),
            0
        );
        assert_eq!(
            hook_registry.remove_on_run_cancelled_by_prefix("plugin:com.example.hooks:hooks:end"),
            0
        );
    }

    /// SessionStart/SessionEnd hook 真实执行命令（marker 文件证明被调用）。
    /// 命令扩展名按平台选择（Windows .bat / Unix .sh）。
    #[tokio::test]
    async fn session_start_end_hooks_execute_command() {
        // hook 脚本要真跑；Windows 上没有 POSIX shell，跳过。
        if crate::env::skip_test_without_posix_shell("session_start_end_hooks_execute_command") {
            return;
        }
        // 隔离 storage + 插件主目录（防测试污染真实目录）
        let _lock = crate::storage::test_app_data_dir_lock();
        let data_dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data_dir.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：放进自己的临时 home 里，
        // local 档位的数据根才不会落到共享的系统临时目录上。
        let _home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));

        let tmp = tempfile::tempdir().unwrap();
        let (_env, _user, root) = bind_plugin_user_tree(&tmp, "c1");
        let root = root.as_path();
        #[cfg(windows)]
        let hooks_json = r#"{"hooks":{"SessionStart":[{"command":"bin/start.bat"}],"SessionEnd":[{"command":"bin/end.bat"}]}}"#;
        #[cfg(not(windows))]
        let hooks_json = r#"{"hooks":{"SessionStart":[{"command":"bin/start.sh"}],"SessionEnd":[{"command":"bin/end.sh"}]}}"#;

        let dir = write_hooks_plugin(root, hooks_json);
        #[cfg(windows)]
        {
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(
                dir.join("bin/start.bat"),
                "@echo off\r\necho ok > \"%~dp0start.marker\"\r\n",
            )
            .unwrap();
            fs::write(
                dir.join("bin/end.bat"),
                "@echo off\r\necho ok > \"%~dp0end.marker\"\r\n",
            )
            .unwrap();
        }
        #[cfg(not(windows))]
        {
            write_script(
                &dir,
                "bin/start.sh",
                "#!/bin/sh\necho ok > \"$(dirname \"$0\")/start.marker\"\n",
            );
            write_script(
                &dir,
                "bin/end.sh",
                "#!/bin/sh\necho ok > \"$(dirname \"$0\")/end.marker\"\n",
            );
        }

        let auth_file = root.join("auth.json");
        let reg = PluginRegistry::with_auth_path(auth_file);
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.hooks").unwrap();

        let hook_registry = HookRegistry::new();
        register_plugin_hooks(Some(crate::env::process_io().as_ref()), &hook_registry, &record).unwrap();

        let state = Arc::new(crate::chat_service::AppState::new());
        let start_ctx = RunStartedContext {
            run_id: "r1".into(),
            conversation_id: "c1".into(),
            state: state.clone(),
        };
        hook_registry.run_on_run_started(&start_ctx).await;
        assert!(
            dir.join("bin").join("start.marker").exists(),
            "SessionStart hook 应被执行"
        );

        let end_ctx = RunFinishedContext {
            run_id: "r1".into(),
            conversation_id: "c1".into(),
            state: state.clone(),
        };
        hook_registry.run_on_run_finished(&end_ctx).await;
        assert!(
            dir.join("bin").join("end.marker").exists(),
            "SessionEnd hook 应被执行"
        );
    }

    /// 只实现「按挂载表读文件」的假环境：与容器档位同形（`Headless` + 非直通映射）。
    ///
    /// 用例只关心「钩子清单 / 脚本路径按哪一侧解析」，所以执行类 trait 方法一律 bail。
    struct MappedReadEnv {
        map: crate::env::PathMap,
        workspace: PathBuf,
        data: PathBuf,
    }

    impl MappedReadEnv {
        /// 宿主 `host_root` 挂到 guest `/home/pointer`（容器里用户 home 的形状）。
        fn new(host_root: PathBuf) -> Self {
            Self {
                map: crate::env::PathMap::new(vec![crate::env::Mount::new(
                    host_root,
                    "/home/pointer",
                    false,
                )]),
                workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
                data: PathBuf::from("/home/pointer/.pointer"),
            }
        }
    }

    impl crate::env::Environment for MappedReadEnv {
        fn kind(&self) -> crate::env::EnvKind {
            crate::env::EnvKind::Headless
        }
        fn workspace_root(&self) -> &Path {
            &self.workspace
        }
        fn skills_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer/skills")
        }
        fn home_root(&self) -> &Path {
            Path::new("/home/pointer")
        }
        fn data_root(&self) -> &Path {
            &self.data
        }
        fn capabilities(&self) -> crate::env::Capabilities {
            crate::env::Capabilities::headless()
        }
        fn path_map(&self) -> &crate::env::PathMap {
            &self.map
        }
        fn metadata(&self, path: &Path) -> Result<crate::env::FileMetadata> {
            let host = self.map.to_host(path)?;
            let meta = std::fs::symlink_metadata(&host)?;
            Ok(crate::env::FileMetadata {
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
        fn read_to_string(&self, path: &Path) -> Result<String> {
            let host = self.map.to_host(path)?;
            Ok(std::fs::read_to_string(&host)?)
        }
        fn exec(
            &self,
            _argv: &[String],
            _opts: crate::env::ExecOptions,
        ) -> Result<crate::env::ExecOutput> {
            anyhow::bail!("MappedReadEnv: exec 未实现（用例只验证路径解析）")
        }
        fn spawn(
            &self,
            _argv: &[String],
            _opts: crate::env::SpawnOptions,
        ) -> Result<Box<dyn crate::env::ChildHandle>> {
            anyhow::bail!("MappedReadEnv: spawn 未实现（用例只验证路径解析）")
        }
        fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
            let host = self.map.to_host(path)?;
            Ok(std::fs::read(&host)?)
        }
        fn write_file(&self, _path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("MappedReadEnv: write_file 未实现")
        }
        fn create_new(&self, _path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("MappedReadEnv: create_new 未实现")
        }
        fn list_dir(&self, _path: &Path) -> Result<Vec<crate::env::DirEntry>> {
            anyhow::bail!("MappedReadEnv: list_dir 未实现")
        }
        fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
            self.map.to_host(path)
        }
        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedReadEnv: create_dir_all 未实现")
        }
        fn open_reader(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
            anyhow::bail!("MappedReadEnv: open_reader 未实现")
        }
        fn walk(
            &self,
            _root: &Path,
            _opts: crate::env::WalkOptions,
        ) -> Result<Vec<crate::env::WalkEntry>> {
            anyhow::bail!("MappedReadEnv: walk 未实现")
        }
        fn remove_file(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedReadEnv: remove_file 未实现")
        }
        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedReadEnv: remove_dir_all 未实现")
        }
        fn set_executable(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedReadEnv: set_executable 未实现")
        }
    }

    /// 回归：`record.dir` 来自**宿主视图**（设置页用 LocalEnv 扫描）时，钩子清单必须按
    /// **装配环境**（容器）那一侧读。
    ///
    /// 修复前：`parse_hooks_file` 拿宿主路径去问容器环境 → `metadata` 恒失败 →
    /// `Ok(None)` → 钩子静默不注册（`plugin activated` 日志照打，PreToolUse 永不触发，
    /// 也没有任何 hook 相关日志）。这里同时钉住「matcher 命中 → 真的被执行」。
    #[tokio::test]
    async fn register_hooks_maps_host_view_plugin_dir_into_env_view() {
        // 隔离 storage + 插件主目录（auth.json 落用户树）
        let _lock = crate::storage::test_app_data_dir_lock();
        let data_dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(data_dir.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：放进自己的临时 home 里，
        // local 档位的数据根才不会落到共享的系统临时目录上。
        let _home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));

        let tmp = tempfile::tempdir().unwrap();
        let (_env, _user, root) = bind_plugin_user_tree(&tmp, "c1");
        // 宿主视图：{root}/.pointer/plugins/user/com.example.hooks
        let user_plugins = root.join(".pointer/plugins/user");
        fs::create_dir_all(&user_plugins).unwrap();
        // 命令按容器（guest）绝对路径书写；fail_closed 让「脚本起不来」表现为 Reject，
        // 这样不依赖沙箱也能观察到「钩子确实被调用」。
        let dir = write_hooks_plugin(
            &user_plugins,
            r#"{"hooks":{"PreToolUse":[{"matcher":"terminal","command":"/home/pointer/bin/check.sh","fail_closed":true}]}}"#,
        );

        let reg = PluginRegistry::with_auth_path(root.join("auth.json"));
        reg.scan_roots(&scope(), &[(dir.clone(), PluginScope::User)])
            .unwrap();
        let record = reg.get(&scope(), "com.example.hooks").unwrap();
        assert_eq!(
            record.dir, dir,
            "夹具前提：注册表记录里是宿主视图路径（设置页扫描的形态）"
        );

        // 装配环境是容器视图：宿主 root 挂在 /home/pointer。
        let env = MappedReadEnv::new(root.clone());
        let hook_registry = HookRegistry::new();
        register_plugin_hooks(Some(&env), &hook_registry, &record)
            .expect("容器环境应能读到宿主视图插件目录下的 hooks.json");

        let state = crate::chat_service::AppState::new();
        let args = serde_json::json!({ "command": "echo hook-test" });

        // matcher 不命中 → Continue，不执行
        let unmatched = PreToolCallContext {
            run_id: "r1",
            conversation_id: "c1",
            message_id: "m1",
            tool_call_id: "t1",
            tool_name: "file_read",
            args: &args,
            state: &state,
        };
        assert!(matches!(
            hook_registry.run_pre_tool_call(&unmatched).await.unwrap(),
            HookOutcome::Continue
        ));

        // matcher 命中 → 钩子被执行（脚本在测试宿主上不存在 → fail-closed 阻断）
        let matched = PreToolCallContext {
            run_id: "r1",
            conversation_id: "c1",
            message_id: "m1",
            tool_call_id: "t2",
            tool_name: "terminal",
            args: &args,
            state: &state,
        };
        match hook_registry.run_pre_tool_call(&matched).await.unwrap() {
            HookOutcome::Reject { reason } => assert!(
                reason.contains("fail-closed"),
                "reason 应来自插件 hook 执行失败: {reason}"
            ),
            other => panic!("期望插件 PreToolUse 钩子被调用，实际 {other:?}"),
        }

        // 注册条数（修复前恒为 0）
        assert_eq!(
            hook_registry.remove_pre_tool_call_by_prefix("plugin:com.example.hooks:hooks:pre"),
            1
        );
    }

    /// hook 命令路径的三种形态：已在环境内（guest）原样保留；宿主视图翻成 guest；
    /// 两侧都不在 → 明确报错（不静默回落原路径）。
    #[test]
    fn hook_command_path_resolution_handles_guest_and_host_views() {
        let tmp = tempfile::tempdir().unwrap();
        let host_root = tmp.path().canonicalize().unwrap();
        let env = MappedReadEnv::new(host_root.clone());

        // 1) 插件作者按容器路径写的绝对命令（容器里真实存在）→ 原样保留
        let guest = PathBuf::from("/home/pointer/hook-probe.sh");
        assert_eq!(hook_command_in_env(&env, guest.clone()).unwrap(), guest);

        // 2) 宿主视图路径（相对命令在宿主视图插件目录下解析出来）→ 翻成 guest
        let host_cmd = host_root.join(".pointer/plugins/user/p/bin/check.sh");
        assert_eq!(
            hook_command_in_env(&env, host_cmd).unwrap(),
            PathBuf::from("/home/pointer/.pointer/plugins/user/p/bin/check.sh")
        );

        // 3) 两侧都不在 → 报错，不回落原路径
        let err = hook_command_in_env(&env, PathBuf::from("/opt/elsewhere/check.sh")).unwrap_err();
        assert!(
            format!("{err:#}").contains("不在环境可见范围内"),
            "{err:#}"
        );
    }
}
