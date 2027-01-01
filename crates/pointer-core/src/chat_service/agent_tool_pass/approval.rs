//! Tool approval gate (manual mode / elevated terminal).

use crate::models::{StreamEvent, ToolCall};
use anyhow::Result;
use tokio::sync::oneshot;

use super::super::emit::{emit, trace_id_opt};
use super::types::ToolPassContext;

/// Whether this invocation requires an explicit user approval.
///
/// `force_approval` tools (e.g. MCP per-tool `approval_mode=prompt`) prompt even
/// when global `tool_approval_mode=auto`.
pub(super) fn tool_requires_user_approval(
    tools: &crate::tools::ToolRegistry,
    tool_id: &str,
    args_value: &serde_json::Value,
    tool_approval_mode: &str,
) -> bool {
    let elevated_terminal =
        tool_id == "terminal" && crate::tools::terminal::terminal_requests_elevation(args_value);
    elevated_terminal
        || tool_id == "video_generate"
        || tools.tool_invocation_forces_approval(tool_id, args_value)
        || (tool_approval_mode == "manual"
            && tools.tool_invocation_needs_approval(tool_id, args_value))
}

pub(super) async fn run_approval_gate(
    ctx: &mut ToolPassContext<'_>,
    tc: &ToolCall,
    tool_id: &str,
    args_value: &serde_json::Value,
    trace_id: Option<&str>,
) -> Result<bool> {
    let requires_approval = tool_requires_user_approval(
        &ctx.session.state.tools,
        tool_id,
        args_value,
        ctx.tool_approval_mode,
    );
    if !requires_approval {
        return Ok(true);
    }

    let run_id = ctx
        .lead
        .as_ref()
        .map(|l| l.run_id)
        .or_else(|| ctx.sub.as_ref().map(|s| s.instance_scope.run_id.as_str()))
        .unwrap_or_default();
    let conversation_id = ctx.session.conversation_id;
    let trace_bus = ctx.session.state.trace_bus.clone();
    let mut approval_span = crate::observability::TraceEvent::new(
        run_id,
        uuid::Uuid::new_v4().to_string(),
        crate::observability::SpanKind::Approval,
        "approval",
    );
    approval_span.parent_span_id = Some("run-root".to_string());
    approval_span.run_id = run_id.to_string();
    approval_span.conversation_id = conversation_id.to_string();

    let scoped_message_id = ctx.sub.as_ref().map(|s| s.scoped_message_id.as_str());

    emit(
        ctx.session.stream,
        StreamEvent::ToolCallStatus {
            message_id: ctx.message_id.clone(),
            tool_call_id: tc.id.clone(),
            status: "pending_approval".into(),
            result: None,
            error: None,
            duration_ms: None,
            display_label: None,
            display_summary: None,
            trace_id: trace_id_opt(trace_id),
            scoped_message_id: trace_id_opt(scoped_message_id),
        },
    );
    let (atx, arx) = oneshot::channel::<bool>();
    crate::chat_service::app_state::insert_scoped_waiter(
        &mut ctx.session.state.approvals.lock(),
        conversation_id,
        &tc.id,
        atx,
    );
    let approved = tokio::select! {
        _ = ctx.session.cancel.cancelled() => {
            crate::chat_service::app_state::take_scoped_waiter(
                &mut ctx.session.state.approvals.lock(),
                conversation_id,
                &tc.id,
            );
            false
        }
        v = arx => v.unwrap_or(false),
    };
    if approved {
        approval_span.status = crate::observability::SpanStatus::Ok;
    } else {
        approval_span.status = crate::observability::SpanStatus::Cancelled;
    }
    approval_span.end();
    trace_bus.emit(approval_span);
    if approved {
        return Ok(true);
    }
    let err = "用户已拒绝该工具调用".to_string();
    emit(
        ctx.session.stream,
        StreamEvent::ToolCallStatus {
            message_id: ctx.message_id.clone(),
            tool_call_id: tc.id.clone(),
            status: "rejected".into(),
            result: None,
            error: Some(err.clone()),
            duration_ms: None,
            display_label: None,
            display_summary: None,
            trace_id: trace_id_opt(trace_id),
            scoped_message_id: trace_id_opt(scoped_message_id),
        },
    );
    super::super::util::push_tool_result(
        ctx.transcript.history,
        ctx.session.conversation_id,
        &ctx.message_id,
        &tc.id,
        &err,
        &ctx.persist,
    );
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
    use serde_json::json;
    use std::sync::Arc;

    fn handler() -> ToolHandler {
        Arc::new(|_ctx, _args| Ok("ok".to_string()))
    }

    fn entry(name: &str, requires_approval: bool, force_approval: bool) -> ToolEntry {
        ToolEntry::new(name, "doc/test.md", "low", requires_approval, "doc", handler())
            .with_force_approval(force_approval)
    }

    #[test]
    fn force_approval_prompts_even_in_auto_mode() {
        let reg = ToolRegistry::new();
        reg.register(entry("mcp__srv__danger", true, true));
        reg.register(entry("mcp__srv__safe", false, false));
        assert!(tool_requires_user_approval(
            &reg,
            "mcp__srv__danger",
            &json!({}),
            "auto"
        ));
        assert!(!tool_requires_user_approval(
            &reg,
            "mcp__srv__safe",
            &json!({}),
            "auto"
        ));
    }

    #[test]
    fn auto_mode_keeps_builtin_requires_approval_non_prompting() {
        let reg = ToolRegistry::new();
        // requires_approval=true 但未强制：auto 模式下不弹审批（保持既有行为）。
        reg.register(entry("builtin_tool", true, false));
        assert!(!tool_requires_user_approval(
            &reg,
            "builtin_tool",
            &json!({}),
            "auto"
        ));
        assert!(tool_requires_user_approval(
            &reg,
            "builtin_tool",
            &json!({}),
            "manual"
        ));
    }

    #[test]
    fn invocation_predicate_decides_approval_in_auto_and_manual_modes() {
        let reg = ToolRegistry::new();
        reg.register(
            entry("dynamic_tool", false, false)
                .with_invocation_forces_approval(|args| args["plugin"] == "needs"),
        );
        assert!(tool_requires_user_approval(
            &reg,
            "dynamic_tool",
            &json!({"plugin": "needs"}),
            "auto"
        ));
        assert!(!tool_requires_user_approval(
            &reg,
            "dynamic_tool",
            &json!({"plugin": "safe"}),
            "auto"
        ));
        assert!(tool_requires_user_approval(
            &reg,
            "dynamic_tool",
            &json!({"plugin": "needs"}),
            "manual"
        ));
        assert!(!tool_requires_user_approval(
            &reg,
            "dynamic_tool",
            &json!({"plugin": "safe"}),
            "manual"
        ));
    }
}
