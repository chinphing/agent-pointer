//! Default registry invoke with file/computer profile guards.

use crate::agents::{AgentProfile, FileToolLeadProfileGuard};
use crate::tools::file::resolve_writable_path;
use std::path::Path;

use super::super::super::app_state::{AppState, ToolExecutionScope};
use super::super::types::{LeadToolPassConfig, SubToolPassConfig, ToolExecResult};

/// Resolve workspace root with session sandbox fallback.
///
/// Mirrors `resolve_terminal_session_workspace` so that file tools have the
/// same fallback behavior as terminal when no user-picked workspace exists.
pub(super) fn resolve_workspace_root(
    conversation_id: &str,
    session_user_id: &str,
    workspace_root: &str,
) -> String {
    // Shared with terminal so both tools always agree on the directory.
    crate::workspace_resolve::resolve_tool_workspace(
        conversation_id,
        Some(session_user_id),
        workspace_root,
        "registry",
    )
}

/// P0-10：调用期白名单校验（lead 与 sub 共用）。
///
/// 非 `terminal` 工具走精确 / 别名 / 家族匹配；`terminal` 按技能声明的
/// `Bash(pattern)` 校验命令（`*` 任意，后缀 `*` 前缀通配，否则精确）。
pub(super) fn ensure_tool_call_allowed(
    allowed_tools: &[String],
    tool_id: &str,
    args_value: &serde_json::Value,
) -> anyhow::Result<()> {
    if crate::tools::tool_call_allowed_by_entries(allowed_tools, tool_id, args_value) {
        return Ok(());
    }
    let base = crate::tools::registry_tool_base_name(tool_id);
    let err = if base == "terminal" {
        let command = args_value
            .get("command")
            .or_else(|| args_value.get("cmd"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let preview: String = command.chars().take(160).collect();
        format!("Agent 不允许调用工具: {tool_id}（命令 `{preview}` 不匹配技能声明的 Bash 权限模式）")
    } else {
        format!("Agent 不允许调用工具: {tool_id}")
    };
    Err(anyhow::anyhow!(err))
}

pub(super) async fn dispatch_registry_invoke(
    state: &AppState,
    conversation_id: &str,
    tool_id: &str,
    args_value: serde_json::Value,
    workspace_root: &str,
    lead: Option<&LeadToolPassConfig<'_>>,
    sub: Option<&SubToolPassConfig<'_>>,
    execution_scope: ToolExecutionScope,
    run_id: Option<&str>,
    parent_span_id: Option<&str>,
) -> ToolExecResult {
    let file_profile = lead
        .map(|l| l.file_tool_lead_for_invoke.clone())
        .or_else(|| sub.map(|s| s.active.def.profile.clone()))
        .unwrap_or(AgentProfile::General);
    let allowed_tools: &[String] = lead
        .map(|l| l.active.full_allowed_tools)
        .or_else(|| sub.map(|s| s.active.full_allowed_tools))
        .unwrap_or(&[]);
    dispatch_registry_invoke_with_profile(
        state,
        conversation_id,
        tool_id,
        args_value,
        workspace_root,
        file_profile,
        allowed_tools,
        execution_scope,
        run_id,
        parent_span_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn dispatch_registry_invoke_with_profile(
    state: &AppState,
    conversation_id: &str,
    tool_id: &str,
    args_value: serde_json::Value,
    workspace_root: &str,
    file_profile: AgentProfile,
    allowed_tools: &[String],
    execution_scope: ToolExecutionScope,
    run_id: Option<&str>,
    parent_span_id: Option<&str>,
) -> ToolExecResult {
    // P0-10：调用期统一白名单校验（lead 与 sub 共用）。
    ensure_tool_call_allowed(allowed_tools, tool_id, &args_value)?;
    let session_user_id = state
        .session_index
        .session_user_id(conversation_id)
        .unwrap_or_default();
    let resolved_workspace =
        resolve_workspace_root(conversation_id, &session_user_id, workspace_root);
    let _file_tool_profile_guard = FileToolLeadProfileGuard::enter(file_profile.clone());

    // 执行环境绑定（§3.4）：tokio 可能换了工作线程，这里按会话重放；
    // 沙箱档位下工作区根是 guest 路径 `~/.pointer/workspaces…`。
    // 工作区不再写线程局部：下面的 `ToolContext` 显式携带它，工具只认 `ctx`。
    let (_env_guard, tool_workspace) = crate::env::session_env::bind_and_resolve_workspace(
        conversation_id,
        &session_user_id,
        resolved_workspace.clone(),
    )?;
    let _work_dir_guard =
        crate::session_work_dir_env::SessionWorkDirGuard::enter(tool_workspace.clone());
    let _session_user_guard =
        crate::session_user_env::SessionUserIdGuard::enter(session_user_id.clone());
    let _access_host_guard = crate::access_host_env::AccessHostGuard::enter(
        crate::access_host_scope::current().unwrap_or_default(),
    );
    let _turn_baseline_guard = if matches!(tool_id, "file_write" | "file_edit") {
        let turn_id = crate::turn_file_baseline::resolve_active_turn_id(conversation_id);
        Some(crate::turn_file_baseline::TurnBaselineGuard::enter(
            conversation_id.to_string(),
            turn_id,
        ))
    } else {
        None
    };
    // P2④：MCP 工具调用生成 McpRequest Span（ToolCall span 的子节点；
    // input/output 只存摘要，不存原文——见计划 §7.4）。
    let mcp_meta = state.tools.mcp_tool_meta(tool_id);
    let started = std::time::Instant::now();
    let tool_ctx = crate::tools::context::ToolContext::for_conversation(
        conversation_id,
        &session_user_id,
        tool_workspace,
    )?
    .with_agent_instance_id(execution_scope.agent_instance_id.clone())
    .with_allowed_tools(allowed_tools.to_vec());
    // 写锁的路径解析要会话环境：ctx 由分发点构造一次，这里直接用（不再查线程绑定）。
    let session_ctx = tool_ctx.to_session_ctx();
    let _write_guard = if matches!(tool_id, "file_write" | "file_edit") {
        let path = args_value
            .get("path")
            .or_else(|| args_value.get("file"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| anyhow::anyhow!("缺少 path"))?;
        let target =
            resolve_writable_path(&session_ctx, Path::new(&resolved_workspace), path).map_err(
                |error| {
                    log::warn!(
                        "file_lock: path resolution failed tool={} path={} {} error={error:#}",
                        tool_id,
                        path,
                        execution_scope.log_fields()
                    );
                    error
                },
            )?;
        let (guard, waited, normalized) = state
            .file_write_locks
            .lock_path(&session_ctx, &target)
            .await
            .map_err(|error| {
                log::warn!(
                    "file_lock: acquisition failed tool={} path={} {} error={error:#}",
                    tool_id,
                    target.display(),
                    execution_scope.log_fields()
                );
                error
            })?;
        if !waited.is_zero() {
            log::info!(
                "file_lock: acquired tool={} path={} wait_us={} {}",
                tool_id,
                normalized.display(),
                waited.as_micros(),
                execution_scope.log_fields()
            );
        }
        Some(guard)
    } else {
        None
    };
    let result = state
        .tools
        .invoke(&tool_ctx, tool_id, args_value)
        .map(|out| (out, true, None));
    if let Some(meta) = mcp_meta {
        crate::observability::pipeline::emit_mcp_request_span(
            &state.trace_bus,
            conversation_id,
            tool_id,
            &meta.plugin_id,
            &meta.server,
            &meta.tool,
            run_id.unwrap_or_default(),
            parent_span_id,
            result.is_ok(),
            started.elapsed().as_millis() as u64,
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ensure_tool_call_allowed_rejects_tool_outside_allow_list() {
        let allowed = vec!["file_read".to_string()];
        let err = ensure_tool_call_allowed(&allowed, "file_write", &json!({}))
            .expect_err("file_write not allowed");
        assert!(
            err.to_string().contains("Agent 不允许调用工具: file_write"),
            "{err}"
        );
        assert!(ensure_tool_call_allowed(&allowed, "file_read", &json!({})).is_ok());
    }

    #[test]
    fn ensure_tool_call_allowed_enforces_bash_pattern_for_terminal() {
        let allowed = vec!["terminal(browser-use:*)".to_string()];
        assert!(ensure_tool_call_allowed(
            &allowed,
            "terminal",
            &json!({"command": "browser-use: navigate"})
        )
        .is_ok());
        let err = ensure_tool_call_allowed(&allowed, "terminal", &json!({"command": "rm -rf /"}))
            .expect_err("command must match Bash pattern");
        let msg = err.to_string();
        assert!(msg.contains("Agent 不允许调用工具: terminal"), "{msg}");
        assert!(msg.contains("Bash 权限模式"), "{msg}");
        // 别名条目同样放行对应工具。
        let alias = vec!["Read".to_string()];
        assert!(ensure_tool_call_allowed(&alias, "file_read", &json!({})).is_ok());
    }
}
