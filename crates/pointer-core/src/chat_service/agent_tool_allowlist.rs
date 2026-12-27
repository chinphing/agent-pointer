use crate::agents::AgentDef;
use crate::tools::{normalize_allowed_tool_names, ToolRegistry};
use std::collections::HashSet;

pub(crate) fn resolve_agent_tools(
    agent: &AgentDef,
    session_tools: &[String],
    tools: &ToolRegistry,
) -> Vec<String> {
    let available: HashSet<_> = tools.list_defs().into_iter().map(|t| t.name).collect();
    // P0-10：技能 `allowed-tools` 只能收窄 policy，不能扩权（与 `resolve_tools` 同语义）。
    let skill_entries = crate::tools::skill_allowed_tool_entries(session_tools, &available);
    let mut names = if agent.access_policy.allow_tools.is_empty() {
        crate::tools::map_skill_tool_entries(session_tools)
    } else if !skill_entries.is_empty() {
        crate::tools::narrow_tools_by_skill_entries(&agent.access_policy.allow_tools, &skill_entries)
    } else {
        agent.access_policy.allow_tools.clone()
    };
    // 插件自带 agent：追加该插件已注册的工具（sidecar + MCP）。
    if let Some(pid) = agent.plugin_id.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        names.extend(tools.plugin_tool_names(pid));
    }
    // 全局 MCP 工具默认对所有 agent 可见（用户主动添加的外部服务，注册即生效；
    // 可通过 denyTools 排除）。
    names.extend(tools.global_mcp_tool_names());
    // 连接器 MCP 工具按当前会话用户过滤（多用户隔离：只暴露该用户启用的连接器工具）。
    if let Some(uid) = crate::session_user_env::current_identity() {
        names.extend(tools.connector_tool_names_for(&uid));
    }
    // deferred MCP 工具需要 ToolSearch / DeferExecuteTool 才能加载与执行。
    crate::tools::ensure_deferred_executor_tools(&mut names, tools);
    names.sort();
    names.dedup();
    let deny: HashSet<_> = agent.access_policy.deny_tools.iter().cloned().collect();
    names.retain(|name| {
        !deny.contains(name)
            && (available.contains(name.as_str())
                || available.iter().any(|reg| {
                    crate::tools::registry_tool_in_allow_list(std::slice::from_ref(name), reg)
                }))
    });
    names = crate::tools::expand_family_allow_names(&names, &available);
    normalize_allowed_tool_names(&mut names, &available);
    crate::tools::strip_unrestricted_terminal_allow(&mut names);
    names
}

pub(crate) fn retain_inheritable_subagent_tools(
    allowed_tools: &mut Vec<String>,
    registry: &ToolRegistry,
) {
    allowed_tools.retain(|name| registry.is_inheritable_to_subagent(name));
}
