//! `DeferExecuteTool`：执行一个已通过 `ToolSearch` 加载的 deferred 工具。
//!
//! 入参 `{ tool_name, arguments }`。在 dispatch 层（`agent_tool_pass`）会先把这次
//! 调用解析成真实内层工具再走审批 / 风险 / 并行规划；本 handler 是直接调用
//! `ToolRegistry::invoke` 时的兜底路径，同样先解析内层工具并校验 allowlist 与
//! 已加载状态。

use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::context::current_tool_context;
use super::{
    registry_tool_in_allow_list, with_current_registry, ToolEntry, ToolHandler, ToolRegistry,
};
use crate::session_ctx::SessionCtx;

pub const DEFER_EXECUTE_NAME: &str = "DeferExecuteTool";
const DOC_SOURCE: &str = "tools/prompts/defer_execute.md";

const DOC: &str = "### `DeferExecuteTool`\n\n\
Execute a deferred (MCP / connector) tool that `ToolSearch` loaded into this\n\
session. Anything already in your own tool list is native — call it directly.\n\n\
Call with `{\"tool_name\": \"<loaded name>\", \"arguments\": {...}}`. The inner tool's\n\
risk and approval rules apply; calling an unloaded deferred tool is an error.\n";

const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "tool_name": {
      "type": "string",
      "description": "Name of a deferred tool already loaded via ToolSearch."
    },
    "arguments": {
      "type": "object",
      "description": "Arguments object passed to the inner tool."
    }
  },
  "required": ["tool_name"]
}"#;

pub fn register_all(reg: &ToolRegistry) {
    let handler: ToolHandler = Arc::new(run_defer_execute);
    reg.register(
        ToolEntry::new(
            DEFER_EXECUTE_NAME,
            DOC_SOURCE,
            "low",
            false,
            DOC,
            handler,
        )
        .with_schema(serde_json::from_str(SCHEMA).expect("DeferExecuteTool schema"))
        .with_description("Execute a deferred tool loaded via ToolSearch"),
    );
}

/// 把 `tool_name` 解析成真实内层工具名（接受规范名与兼容别名）。
pub fn resolve_inner_tool_name(reg: &ToolRegistry, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("DeferExecuteTool 缺少 tool_name");
    }
    if let Some(canonical) = reg.resolve_deferred_name(trimmed) {
        return Ok(canonical);
    }
    if reg.is_registered(trimmed) {
        return Ok(trimmed.to_string());
    }
    bail!("未知工具 `{trimmed}`：请先调用 ToolSearch 加载后再执行")
}

/// 解析内层参数（支持对象或 JSON 字符串）。
pub fn parse_inner_arguments(args: &Value) -> Result<Value> {
    match args.get("arguments") {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::Object(_)) => Ok(args.get("arguments").cloned().unwrap_or_else(|| json!({}))),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str(t)
                    .map_err(|e| anyhow!("DeferExecuteTool: arguments 不是合法 JSON: {e}"))
            }
        }
        Some(_) => bail!("DeferExecuteTool: arguments 必须是对象"),
    }
}

/// 校验内层工具在当前 agent allowlist 内、是 deferred 工具，且（若为 deferred）已被当前
/// session 加载。
pub fn check_inner_tool_allowed_and_loaded(
    reg: &ToolRegistry,
    allowed_tools: &[String],
    loaded_key: &str,
    inner: &str,
) -> Result<()> {
    if !allowed_tools.is_empty() && !registry_tool_in_allow_list(allowed_tools, inner) {
        bail!("当前 agent 不允许调用工具 `{inner}`");
    }
    if reg.is_registered(inner) && !reg.is_deferred(inner) {
        bail!(
            "`{inner}` 是原生工具，已在你的工具列表里，请直接调用；DeferExecuteTool 只用于 ToolSearch 加载的 deferred（MCP/连接器）工具"
        );
    }
    if reg.is_deferred(inner) && !reg.loaded_for(loaded_key).contains(inner) {
        bail!(
            "工具 `{inner}` 尚未加载：请先调用 ToolSearch(tool_names=[\"{inner}\"]) 加载后再通过 DeferExecuteTool 执行"
        );
    }
    Ok(())
}

fn run_defer_execute(_ctx: &SessionCtx, args: Value) -> Result<String> {
    let raw_name = args
        .get("tool_name")
        .or_else(|| args.get("toolName"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("DeferExecuteTool 缺少 tool_name"))?;
    let inner_args = parse_inner_arguments(&args)?;
    with_current_registry(|reg| {
        let inner = resolve_inner_tool_name(reg, raw_name)?;
        let tool_ctx = current_tool_context().ok_or_else(|| {
            anyhow!("DeferExecuteTool: 缺少工具调用上下文，无法解析当前会话")
        })?;
        let key = ToolRegistry::session_loaded_key(
            tool_ctx.conversation_id(),
            tool_ctx.agent_instance_id(),
        );
        check_inner_tool_allowed_and_loaded(reg, tool_ctx.allowed_tools(), &key, &inner)?;
        reg.invoke(&tool_ctx, &inner, inner_args)
    })
    .ok_or_else(|| anyhow!("DeferExecuteTool: 工具注册表上下文缺失"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::context::ToolContext;

    fn mock_deferred(name: &str) -> ToolEntry {
        let owned = name.to_string();
        let handler: ToolHandler = Arc::new(move |_ctx, args| {
            let uid = current_tool_context()
                .map(|tc| tc.session_user_id().to_string())
                .unwrap_or_default();
            Ok(format!("{owned}:{uid}:{args}"))
        });
        ToolEntry::new(
            name,
            format!("plugin:p:mcp:s:{name}"),
            "low",
            false,
            "doc",
            handler,
        )
        .with_plugin_id("plugin:p")
        .with_schema(json!({"type": "object", "properties": {}}))
        .with_description("mock")
    }

    fn ctx(conversation_id: &str, user: &str, allowed: &[&str], instance: Option<&str>) -> ToolContext {
        ToolContext::local_default()
            .with_conversation(conversation_id)
            .with_allowed_tools(allowed.iter().map(|s| s.to_string()).collect())
            .with_agent_instance_id(instance.map(str::to_string))
            .with_session_user(user)
    }

    #[test]
    fn defer_execute_rejects_unloaded_then_runs_after_load() {
        let reg = ToolRegistry::new();
        super::super::tool_search::register_all(&reg);
        register_all(&reg);
        reg.register_deferred(mock_deferred("mcp__srv__echo"), &["echo".to_string()]);
        let tc = ctx("conv-d", "alice", &["ToolSearch", "DeferExecuteTool", "mcp__srv__echo"], Some("i1"));

        let err = reg
            .invoke(
                &tc,
                DEFER_EXECUTE_NAME,
                json!({"tool_name": "mcp__srv__echo", "arguments": {"x": 1}}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("尚未加载"));

        reg.invoke(
            &tc,
            super::super::tool_search::TOOL_SEARCH_NAME,
            json!({"tool_names": ["echo"]}),
        )
        .unwrap();
        let out = reg
            .invoke(
                &tc,
                DEFER_EXECUTE_NAME,
                json!({"tool_name": "mcp__srv__echo", "arguments": {"x": 1}}),
            )
            .unwrap();
        assert!(out.contains("mcp__srv__echo:alice:"), "out={out}");
        assert!(out.contains("\"x\":1"), "out={out}");
    }

    #[test]
    fn deferred_inner_tool_keeps_its_own_risk_and_approval() {
        let reg = ToolRegistry::new();
        let handler: ToolHandler = Arc::new(|_ctx, _args| Ok("ok".into()));
        let entry = ToolEntry::new(
            "mcp__srv__danger",
            "plugin:p:mcp:srv:danger",
            "high",
            true,
            "doc",
            handler,
        )
        .with_plugin_id("plugin:p")
        .with_schema(json!({"type": "object", "properties": {}}));
        reg.register_deferred(entry, &[]);
        assert_eq!(reg.tool_risk_level("mcp__srv__danger").as_deref(), Some("high"));
        assert!(reg.tool_requires_approval("mcp__srv__danger"));
        assert!(reg.tool_invocation_needs_approval("mcp__srv__danger", &json!({})));
    }

    #[test]
    fn defer_execute_respects_allowlist() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        reg.register_deferred(mock_deferred("mcp__srv__echo"), &[]);
        let tc = ctx("conv-a", "alice", &["DeferExecuteTool"], None);
        let key = ToolRegistry::session_loaded_key("conv-a", None);
        reg.mark_loaded(&key, &["mcp__srv__echo".to_string()]);
        let err = reg
            .invoke(
                &tc,
                DEFER_EXECUTE_NAME,
                json!({"tool_name": "mcp__srv__echo", "arguments": {}}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("不允许调用"), "err={err}");
    }

    #[test]
    fn defer_execute_isolates_loaded_by_agent_instance() {
        let reg = ToolRegistry::new();
        super::super::tool_search::register_all(&reg);
        register_all(&reg);
        reg.register_deferred(mock_deferred("mcp__srv__echo"), &[]);
        let parent = ctx("conv-i", "alice", &["ToolSearch", "DeferExecuteTool", "mcp__srv__echo"], Some("parent"));
        reg.invoke(
            &parent,
            super::super::tool_search::TOOL_SEARCH_NAME,
            json!({"tool_names": ["mcp__srv__echo"]}),
        )
        .unwrap();
        // 子智能体（不同 agent instance）不继承父级 loaded
        let child = ctx("conv-i", "alice", &["DeferExecuteTool", "mcp__srv__echo"], Some("child"));
        let err = reg
            .invoke(
                &child,
                DEFER_EXECUTE_NAME,
                json!({"tool_name": "mcp__srv__echo", "arguments": {}}),
            )
            .unwrap_err();
        assert!(err.to_string().contains("尚未加载"), "err={err}");
    }

    #[test]
    fn defer_execute_rejects_native_tool_and_says_call_directly() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        let handler: ToolHandler = Arc::new(|_ctx, _args| Ok("native-ran".into()));
        reg.register(
            ToolEntry::new("ask_user", "tools/ask_user.md", "low", false, "doc", handler)
                .with_schema(json!({"type": "object", "properties": {}})),
        );
        let tc = ctx(
            "conv-n",
            "alice",
            &["DeferExecuteTool", "ask_user"],
            Some("i1"),
        );
        let err = reg
            .invoke(
                &tc,
                DEFER_EXECUTE_NAME,
                json!({"tool_name": "ask_user", "arguments": {"question": "hi"}}),
            )
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("原生工具"), "err={msg}");
        assert!(msg.contains("`ask_user`"), "err={msg}");
        assert!(msg.contains("直接调用"), "err={msg}");
        // 原生工具不被执行
        assert!(!msg.contains("native-ran"), "err={msg}");
    }
}
