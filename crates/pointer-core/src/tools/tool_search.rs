//! `ToolSearch`：把 deferred（延迟注册）工具按精确名称加载进当前会话。
//!
//! Phase 1 只做精确 `tool_names`（接受规范名与兼容别名）与简单的名称/描述
//! `query` 匹配；不做语义检索。加载结果写入 `ToolRegistry` 的会话 loaded 集合，
//! 下一轮模型工具列表即可见。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::context::current_tool_context;
use super::{
    registry_tool_in_allow_list, with_current_registry, DeferredToolInfo, ToolEntry, ToolHandler,
    ToolRegistry,
};
use crate::session_ctx::SessionCtx;

pub const TOOL_SEARCH_NAME: &str = "ToolSearch";
const DOC_SOURCE: &str = "tools/prompts/tool_search.md";
const MAX_RESULTS: usize = 10;

const DOC: &str = "### `ToolSearch`\n\n\
Load deferred tools (MCP tools are registered as deferred by default) into this session.\n\n\
Call with `{\"tool_names\": [\"<exact name>\"]}` to load specific tools (accepts the canonical\n\
`mcp__<server>__<tool>` name and legacy aliases), or `{\"query\": \"...\"}` for a simple\n\
name/description match. Loaded tools are returned as `{name, description, input_schema}`\n\
and become visible in the next round. Execute them via `DeferExecuteTool`.\n";

const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "tool_names": {
      "type": "array",
      "items": { "type": "string" },
      "description": "Exact deferred tool names (canonical or legacy alias) to load."
    },
    "query": {
      "type": "string",
      "description": "Simple case-insensitive substring match over deferred tool names and descriptions."
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 10,
      "description": "Maximum number of tools to return (default 10)."
    }
  }
}"#;

pub fn register_all(reg: &ToolRegistry) {
    let handler: ToolHandler = Arc::new(run_tool_search);
    reg.register(
        ToolEntry::new(
            TOOL_SEARCH_NAME,
            DOC_SOURCE,
            "low",
            false,
            DOC,
            handler,
        )
        .with_schema(parse_schema())
        .with_description("Load deferred (MCP) tools into this session by exact name or query"),
    );
}

fn parse_schema() -> Value {
    serde_json::from_str(SCHEMA).expect("ToolSearch schema")
}

fn run_tool_search(ctx: &SessionCtx, args: Value) -> Result<String> {
    with_current_registry(|reg| run_tool_search_with(reg, ctx, args))
        .ok_or_else(|| anyhow!("ToolSearch: 工具注册表上下文缺失"))?
}

fn run_tool_search_with(reg: &ToolRegistry, ctx: &SessionCtx, args: Value) -> Result<String> {
    // 搜索前刷新收到 `notifications/tools/list_changed` 的 MCP server，
    // 让本轮就能搜到新增/移除后的工具。
    reg.refresh_mcp_tools_if_changed();
    let tool_ctx = current_tool_context();
    let conversation_id = tool_ctx
        .as_ref()
        .map(|tc| tc.conversation_id().to_string())
        .unwrap_or_else(|| ctx.conversation_id().to_string());
    let agent_instance_id = tool_ctx
        .as_ref()
        .and_then(|tc| tc.agent_instance_id().map(str::to_string));
    let allowed: Vec<String> = tool_ctx
        .as_ref()
        .map(|tc| tc.allowed_tools().to_vec())
        .unwrap_or_default();
    let user_id = tool_ctx
        .as_ref()
        .map(|tc| tc.session_user_id().to_string())
        .unwrap_or_else(|| ctx.user_id().to_string());
    let key = ToolRegistry::session_loaded_key(&conversation_id, agent_instance_id.as_deref());

    let tool_names: Vec<String> = args
        .get("tool_names")
        .or_else(|| args.get("toolNames"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(MAX_RESULTS)
        .clamp(1, MAX_RESULTS);

    if tool_names.is_empty() && query.is_none() {
        return Err(anyhow!(
            "ToolSearch: 必须提供 tool_names（精确名称）或 query"
        ));
    }

    let connector_visible: std::collections::HashSet<String> =
        reg.connector_tool_names_for(&user_id).into_iter().collect();
    let is_visible = |name: &str| -> bool {
        if !reg.is_deferred(name) {
            return false;
        }
        if !allowed.is_empty() && !registry_tool_in_allow_list(&allowed, name) {
            return false;
        }
        let is_connector = reg
            .plugin_id_of(name)
            .is_some_and(|p| p.starts_with(crate::connectors::runtime::CONNECTOR_PLUGIN_PREFIX));
        if is_connector && !connector_visible.contains(name) {
            return false;
        }
        true
    };

    let mut tools: Vec<DeferredToolInfo> = Vec::new();
    let mut not_found: Vec<String> = Vec::new();

    for raw in &tool_names {
        if tools.len() >= limit {
            break;
        }
        match reg.resolve_deferred_name(raw) {
            Some(canonical) if is_visible(&canonical) => {
                if !tools.iter().any(|t| t.name == canonical) {
                    if let Some(info) = reg.deferred_tool_info(&canonical) {
                        tools.push(info);
                    }
                }
            }
            _ => not_found.push(raw.clone()),
        }
    }

    if let Some(q) = query {
        if tools.len() < limit {
            let q = q.to_lowercase();
            let mut candidates: Vec<(u8, String, DeferredToolInfo)> = reg
                .deferred_tool_names()
                .into_iter()
                .filter(|n| is_visible(n))
                .filter(|n| !tools.iter().any(|t| &t.name == n))
                .filter_map(|n| {
                    let info = reg.deferred_tool_info(&n)?;
                    let name_l = n.to_lowercase();
                    let score = if name_l.contains(&q) {
                        0
                    } else if info.description.to_lowercase().contains(&q) {
                        1
                    } else {
                        return None;
                    };
                    Some((score, n, info))
                })
                .collect();
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, _, info) in candidates {
                if tools.len() >= limit {
                    break;
                }
                tools.push(info);
            }
        }
    }

    let loaded: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
    reg.mark_loaded(&key, &loaded);

    Ok(json!({
        "tools": tools,
        "loaded": loaded,
        "not_found": not_found,
        "hint": "Use DeferExecuteTool with {\"tool_name\": \"<name>\", \"arguments\": {...}} to call a loaded tool.",
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::context::ToolContext;

    fn mock_deferred_entry(name: &str, description: &str) -> ToolEntry {
        let owned = name.to_string();
        let handler: ToolHandler = Arc::new(move |_ctx, args| Ok(format!("{owned}:{args}")));
        ToolEntry::new(
            name,
            format!("plugin:p:mcp:s:{name}"),
            "low",
            false,
            description,
            handler,
        )
        .with_plugin_id("plugin:p")
        .with_schema(json!({"type": "object", "properties": {}}))
        .with_description(description)
    }

    fn ctx(conversation_id: &str, allowed: &[&str], instance: Option<&str>) -> ToolContext {
        ToolContext::local_default()
            .with_allowed_tools(allowed.iter().map(|s| s.to_string()).collect())
            .with_agent_instance_id(instance.map(str::to_string))
            .with_conversation(conversation_id)
    }

    #[test]
    fn tool_search_loads_exact_name_and_alias_into_session() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        let entry = mock_deferred_entry("mcp__srv__echo", "Echo server tool");
        reg.register_deferred(
            entry,
            &[
                "echo".to_string(),
                "mcp.srv.echo".to_string(),
                "mcp_srv_echo".to_string(),
            ],
        );
        let tc = ctx("conv-1", &["ToolSearch", "mcp__srv__echo"], Some("inst-1"));
        let out = reg
            .invoke(&tc, TOOL_SEARCH_NAME, json!({"tool_names": ["echo"]}))
            .expect("tool search ok");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["loaded"], json!(["mcp__srv__echo"]));
        assert_eq!(v["tools"][0]["name"], "mcp__srv__echo");
        assert_eq!(v["tools"][0]["description"], "Echo server tool");
        assert!(v["tools"][0]["input_schema"].is_object());

        let key = ToolRegistry::session_loaded_key("conv-1", Some("inst-1"));
        assert!(reg.loaded_for(&key).contains("mcp__srv__echo"));
        let visible = reg.filter_visible_tool_names(
            &["ToolSearch".to_string(), "mcp__srv__echo".to_string()],
            &reg.loaded_for(&key),
        );
        assert!(visible.contains(&"mcp__srv__echo".to_string()));
    }

    #[test]
    fn tool_search_rejects_unallowed_and_query_matches_description() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        reg.register_deferred(mock_deferred_entry("mcp__srv__echo", "Echo server tool"), &[]);
        reg.register_deferred(
            mock_deferred_entry("mcp__srv__secret", "Secret tool"),
            &[],
        );
        let tc = ctx("conv-2", &["ToolSearch", "mcp__srv__echo"], Some("inst-2"));
        let out = reg
            .invoke(&tc, TOOL_SEARCH_NAME, json!({"query": "echo"}))
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["loaded"], json!(["mcp__srv__echo"]));

        let out = reg
            .invoke(
                &tc,
                TOOL_SEARCH_NAME,
                json!({"tool_names": ["mcp__srv__secret"]}),
            )
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["loaded"], json!([]));
        assert_eq!(v["not_found"], json!(["mcp__srv__secret"]));
    }

    #[test]
    fn tool_search_requires_names_or_query() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        let tc = ctx("conv-3", &["ToolSearch"], None);
        let err = reg.invoke(&tc, TOOL_SEARCH_NAME, json!({})).unwrap_err();
        assert!(err.to_string().contains("tool_names"));
    }
}
