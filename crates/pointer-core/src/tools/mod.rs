// 宿主访问门禁（docs/zh-CN/design/session-environment-context.md 阶段 1）：
// 工具层子树禁止裸碰宿主 fs / Path 判定 / dirs / tempfile，一律走 host:: 具名资源
// 或持有 Environment。合法例外必须在使用点 #[allow] 并写清用的是哪个资源。
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod ask_user;
pub mod builtin;
pub mod context;
pub mod cron_job;
pub mod defer_execute;
pub mod display;
pub mod file;
pub mod job;
pub mod media_generate;
pub mod media_understand;
pub mod parallel;
pub mod run_subagent;
pub mod skill;
pub mod terminal;
pub mod tool_search;
pub mod trigger_plugin_hooks;
mod terminal_askpass;
mod terminal_elevated;
pub mod terminal_prompt;
mod terminal_pty;
pub mod terminal_secret;
pub mod terminal_ssh;
pub mod tool_doc;
pub mod tool_md;
pub mod web_fetch;
pub mod web_search;

pub use display::{
    default_display, default_display_for, format_tool_display, format_tool_display_for, ToolDisplay,
    ToolDisplayFn,
};

pub use tool_doc::{
    doc_markdown_without_schema_fence, json_schema_from_markdown, load_tool_doc_and_schema,
};

use crate::models::ToolDef;
use anyhow::Result;
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// 工具实现：**显式接收会话上下文**。
///
/// 签名里带 `&SessionCtx` 是这次收口的关键：环境由分发点
/// （[`ToolRegistry::invoke`]）构造一次并传下来，工具子树不再向线程局部 /
/// 回合快照要环境（见 `docs/zh-CN/design/session-environment-context.md` §4.2）。
/// 拿不到上下文就报错，不按部署档位回落宿主。
pub type ToolHandler =
    Arc<dyn Fn(&crate::session_ctx::SessionCtx, serde_json::Value) -> Result<String> + Send + Sync>;

/// 按本次调用参数判定是否需要强制审批（例如 ondemand 插件条目自己声明）。
pub type ToolApprovalFn = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// 不需要会话上下文的处理器（工具自检 / 纯计算 / 已有自己的宿主状态）。
///
/// 显式声明「这里确实不用环境」，而不是让签名里多一个被忽略的参数。
pub fn plain_handler<F>(handler: F) -> ToolHandler
where
    F: Fn(serde_json::Value) -> Result<String> + Send + Sync + 'static,
{
    Arc::new(move |_ctx: &crate::session_ctx::SessionCtx, args| handler(args))
}

/// Parse model/provider `function.arguments` into a JSON value for tool handlers.
///
/// Some APIs return arguments as a JSON-encoded string (double encoding), or wrap the
/// payload in `arguments` / `params`. Markdown code fences around JSON also appear in the wild.
pub fn parse_tool_call_arguments_strict(raw: &str) -> Result<serde_json::Value> {
    use serde_json::Value;

    let cleaned = strip_optional_code_fence(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        anyhow::bail!("tool arguments are empty");
    }

    let mut v: Value = serde_json::from_str(trimmed)
        .map_err(|e| anyhow::anyhow!("invalid tool arguments JSON: {e}"))?;

    for _ in 0..3 {
        match &v {
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    anyhow::bail!("tool arguments are empty");
                }
                match serde_json::from_str(t) {
                    Ok(next) => v = next,
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }

    // 仅在顶层对象只含包装键本身时才解包；若同时带有兄弟字段（如 DeferExecuteTool 的
    // `tool_name`），`arguments` 是合法参数名，不能丢弃其余字段。
    if let Value::Object(map) = &v {
        if map.len() == 1 {
            for key in ["arguments", "params", "parameters", "input"] {
                if let Some(inner) = map.get(key) {
                    if inner.is_object() {
                        return Ok(inner.clone());
                    }
                    if let Value::String(s) = inner {
                        if let Ok(nested) = parse_tool_call_arguments_strict(s) {
                            if nested.is_object() {
                                return Ok(nested);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(v)
}

pub fn parse_tool_call_arguments(raw: &str) -> serde_json::Value {
    parse_tool_call_arguments_strict(raw).unwrap_or(serde_json::Value::Null)
}

/// Normalize `function.arguments` for OpenAI-compatible API requests.
///
/// DashScope and other providers reject empty or non-JSON argument strings with 400.
pub fn normalize_tool_call_arguments_for_api(raw: &str) -> String {
    let cleaned = strip_optional_code_fence(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string()),
        Err(e) => {
            log::warn!(
                "tool_call arguments not valid JSON; using {{}} for API wire: {e} (preview={})",
                truncate_for_log(trimmed, 120)
            );
            "{}".to_string()
        }
    }
}

fn truncate_for_log(s: &str, max_chars: usize) -> String {
    let n = s.chars().count();
    if n <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}…(+{} chars)", n - max_chars)
}

fn strip_optional_code_fence(s: &str) -> String {
    let s = s.trim();
    if !s.starts_with("```") {
        return s.to_string();
    }
    let mut lines: Vec<&str> = s.lines().collect();
    if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with('`'))
    {
        lines.remove(0);
    }
    while let Some(last) = lines.last() {
        let t = last.trim();
        if t == "```" || t.is_empty() {
            lines.pop();
        } else {
            break;
        }
    }
    lines.join("\n").trim().to_string()
}

/// 技能 `allowed-tools` 里 Claude / Codex 风格的工具别名 → Pointer 工具名。
///
/// 未知名字原样返回（保持 Pointer 原名与 MCP 工具名不变）。
fn map_skill_tool_alias(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "bash" => "terminal".to_string(),
        "read" => "file_read".to_string(),
        "write" => "file_write".to_string(),
        "edit" => "file_edit".to_string(),
        "glob" => "file_glob".to_string(),
        "grep" => "file_grep".to_string(),
        "ls" | "list" => "file_list".to_string(),
        "task" => "run_subagent".to_string(),
        _ => name.trim().to_string(),
    }
}

/// 解析一个技能 allowed-tools 条目为 `(Pointer 工具名, 可选的命令模式)`。
///
/// - `Bash(browser-use:*)` → `("terminal", Some("browser-use:*"))`
/// - `Bash(*)` → `("terminal", Some("*"))`
/// - `Read` → `("file_read", None)`
/// - `terminal` / `file_read` 等原名原样保留
pub fn parse_skill_tool_entry(raw: &str) -> (String, Option<String>) {
    let entry = raw.trim();
    if let Some(open) = entry.find('(') {
        if let Some(inner) = entry.strip_suffix(')') {
            let name = &entry[..open];
            let pattern = inner[open + 1..].trim();
            return (map_skill_tool_alias(name), Some(pattern.to_string()));
        }
    }
    (map_skill_tool_alias(entry), None)
}

/// 把技能 allowed-tools 条目映射成 Pointer 工具名（保留 `terminal(pattern)` 形式）。
pub fn map_skill_tool_entries(entries: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        let mapped = match parse_skill_tool_entry(entry) {
            (tool, Some(pattern)) => format!("{tool}({pattern})"),
            (tool, None) => tool,
        };
        if !mapped.is_empty() && !out.contains(&mapped) {
            out.push(mapped);
        }
    }
    out
}

/// `Bash(pattern)` 的命令匹配：`*` 任意；后缀 `*` 为前缀通配；否则精确匹配。
pub fn command_matches_bash_pattern(pattern: &str, command: &str) -> bool {
    let pat = pattern.trim();
    let cmd = command.trim();
    if pat == "*" {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix('*') {
        return cmd.starts_with(prefix);
    }
    cmd == pat
}

fn tool_matches_allow_entry(registry_tool_id: &str, allow_entry: &str) -> bool {
    let allow = allow_entry.trim();
    if registry_tool_id == allow {
        return true;
    }
    // 技能别名 / `Bash(pattern)`：按工具名匹配（保证工具可见），命令级约束在调用期校验。
    let (mapped, _pattern) = parse_skill_tool_entry(allow);
    if !mapped.is_empty() && mapped == registry_tool_id {
        return true;
    }
    if let Some(fam) =
        crate::agents::computer::input::timing::desktop_tool_family_id(registry_tool_id)
    {
        if fam == allow {
            return true;
        }
    }
    if allow == "task_board" && registry_tool_id.starts_with("task_board_") {
        return true;
    }
    if allow == "file" && registry_tool_id.starts_with("file_") {
        return true;
    }
    if allow == "skill" && registry_tool_id.starts_with("skill_") {
        return true;
    }
    false
}

/// Whether `registry_tool_id` is permitted by an allow list (exact id or family name).
pub fn registry_tool_in_allow_list(allowed: &[String], registry_tool_id: &str) -> bool {
    if allowed.is_empty() {
        return true;
    }
    allowed
        .iter()
        .any(|a| tool_matches_allow_entry(registry_tool_id, a))
}

/// 调用期白名单校验（P0-10）：支持技能别名与 `Bash(pattern)` 命令模式。
///
/// - `entries` 为空 → 允许（未配置白名单）。
/// - 非 `terminal` 工具 → 走 `registry_tool_in_allow_list`。
/// - `terminal`：有精确 `terminal` / `Bash` / `Bash(*)` 等无限定条目 → 允许；
///   否则要求至少一个 `Bash(pattern)` / `terminal(pattern)` 匹配 `command`（也接受 `cmd`）。
pub fn tool_call_allowed_by_entries(
    entries: &[String],
    tool_id: &str,
    args: &serde_json::Value,
) -> bool {
    if entries.is_empty() {
        return true;
    }
    let base = registry_tool_base_name(tool_id);
    if base != "terminal" {
        return registry_tool_in_allow_list(entries, base);
    }
    let command = args
        .get("command")
        .or_else(|| args.get("cmd"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    for entry in entries {
        let (mapped, pattern) = parse_skill_tool_entry(entry);
        if mapped != "terminal" {
            // 非 terminal 条目（family 等）不能放行 terminal。
            if !tool_matches_allow_entry("terminal", entry) {
                continue;
            }
            // 精确 `terminal`（无 pattern）→ 允许任意命令。
            if pattern.is_none() {
                return true;
            }
        }
        match pattern.as_deref().map(str::trim) {
            None => return true,
            Some("*") => return true,
            Some(pat) => {
                if command_matches_bash_pattern(pat, command) {
                    return true;
                }
            }
        }
    }
    false
}

/// 从 `session_tools` 里挑出技能声明的可识别工具条目（去掉 `skill_import` / `skill_read`）。
///
/// 可识别：已知别名（`Read` / `Bash(...)` 等）或注册表里存在的工具名。
pub fn skill_allowed_tool_entries(
    session_tools: &[String],
    available: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for raw in session_tools {
        let entry = raw.trim();
        if entry.is_empty() || entry == "skill_import" || entry == "skill_read" {
            continue;
        }
        let (mapped, pattern) = parse_skill_tool_entry(entry);
        let is_alias = mapped != entry;
        let recognized = is_alias
            || pattern.is_some()
            || available.contains(mapped.as_str());
        if recognized && !out.iter().any(|e: &String| e == entry) {
            out.push(entry.to_string());
        }
    }
    out
}

/// 技能 allowed-tools 对 policy 工具列表做交集收窄（只收窄，不扩权）。
///
/// - policy 为空或技能没声明工具 → 原样返回 policy。
/// - 仅保留被技能条目匹配到的 policy 工具。
/// - 若 policy 对 `terminal` 无限制而技能给了 `Bash(pattern)`（非 `*`），
///   用技能的模式条目替换裸 `terminal`，保留命令级约束。
pub fn narrow_tools_by_skill_entries(policy: &[String], skill_entries: &[String]) -> Vec<String> {
    if policy.is_empty() || skill_entries.is_empty() {
        return policy.to_vec();
    }
    let terminal_patterns: Vec<String> = skill_entries
        .iter()
        .filter_map(|entry| {
            let (mapped, pattern) = parse_skill_tool_entry(entry);
            match pattern {
                Some(pat) if mapped == "terminal" && pat.trim() != "*" && !pat.trim().is_empty() => {
                    Some(format!("terminal({})", pat.trim()))
                }
                _ => None,
            }
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    for entry in policy {
        let (policy_tool, policy_pattern) = parse_skill_tool_entry(entry);
        let permitted = skill_entries.iter().any(|skill_entry| {
            let (skill_tool, skill_pattern) = parse_skill_tool_entry(skill_entry);
            if skill_tool != policy_tool {
                return false;
            }
            match (&policy_pattern, &skill_pattern) {
                (_, None) => true,
                (_, Some(p)) if p.trim() == "*" => true,
                (Some(pp), Some(sp)) => pp.trim() == sp.trim(),
                (None, Some(_)) => true,
            }
        });
        if !permitted {
            continue;
        }
        if policy_tool == "terminal" && policy_pattern.is_none() && !terminal_patterns.is_empty() {
            for pat in &terminal_patterns {
                if !out.contains(pat) {
                    out.push(pat.clone());
                }
            }
        } else if !out.contains(entry) {
            out.push(entry.clone());
        }
    }
    out
}

/// 若白名单里对 `terminal` 既有 `Bash(pattern)`（非 `*`）又有裸 `terminal`，
/// 裸名会让调用期放行任意命令；去掉裸名（可见性仍由 pattern 条目匹配）。
pub fn strip_unrestricted_terminal_allow(names: &mut Vec<String>) {
    let has_restricted_pattern = names.iter().any(|entry| {
        let (mapped, pattern) = parse_skill_tool_entry(entry);
        mapped == "terminal"
            && pattern
                .as_deref()
                .map(|p| {
                    let p = p.trim();
                    !p.is_empty() && p != "*"
                })
                .unwrap_or(false)
    });
    if !has_restricted_pattern {
        return;
    }
    names.retain(|entry| {
        let (mapped, pattern) = parse_skill_tool_entry(entry);
        !(mapped == "terminal" && pattern.is_none())
    });
}

/// Expand family allow entries (e.g. `mouse`, `input`) into flat registry tool ids.
pub fn expand_family_allow_names(
    names: &[String],
    available: &std::collections::HashSet<String>,
) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for allow_entry in names {
        let allow = allow_entry.trim();
        if available.contains(allow) {
            out.push(allow.to_string());
        }
        // 技能 `Bash(pattern)` / `terminal(pattern)`：保留带模式的条目（调用期按命令校验），
        // 同时展开出对应工具名以便模型可见。
        let (mapped, pattern) = parse_skill_tool_entry(allow);
        if pattern.is_some()
            && !mapped.is_empty()
            && !out.iter().any(|existing| existing == allow)
        {
            out.push(allow.to_string());
        }
        for reg in available {
            if tool_matches_allow_entry(reg, allow) {
                out.push(reg.clone());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Map retired split computer tool ids to unified family names for allow lists.
///
/// `input_at` / `input_focused` stay in the collapse list on purpose: an
/// allow list that names one of them has always meant the whole `input`
/// family, and widening is the direction this migration is allowed to go.
pub fn remap_split_computer_tool_allow_names(names: &mut Vec<String>) {
    const TO_FAMILY: &[(&str, &str)] = &[
        ("mouse_at", "mouse"),
        ("mouse_current", "mouse"),
        ("input_at", "input"),
        ("input_focused", "input"),
        ("modified_click_at", "modified_click"),
    ];
    for &(from, to) in TO_FAMILY {
        if names.iter().any(|n| registry_tool_base_name(n) == from)
            && !names.iter().any(|n| registry_tool_base_name(n) == to)
        {
            names.push(to.to_string());
        }
    }
    names.retain(|n| {
        let base = registry_tool_base_name(n);
        !matches!(
            base,
            "verify_report"
                | "mouse_at"
                | "mouse_current"
                | "input_at"
                | "input_focused"
                | "modified_click_at"
        )
    });
}

/// Keep allow-list entries that exist in the registry; inject exact registry ids when needed.
pub fn normalize_allowed_tool_names(
    names: &mut Vec<String>,
    available: &std::collections::HashSet<String>,
) {
    remap_split_computer_tool_allow_names(names);
    names.retain(|name| {
        let base = registry_tool_base_name(name);
        available.contains(base)
            || available
                .iter()
                .any(|reg| tool_matches_allow_entry(reg, base))
    });
    let extras: Vec<String> = names
        .iter()
        .map(|n| registry_tool_base_name(n).to_string())
        .filter(|base| available.contains(base.as_str()) && !names.contains(base))
        .collect();
    names.extend(extras);
    names.sort();
    names.dedup();
}

/// 允许列表里出现 deferred 工具时，自动补上 `ToolSearch` / `DeferExecuteTool`，
/// 否则模型无法加载/执行这些延迟注册的 MCP 工具。
pub fn ensure_deferred_executor_tools(names: &mut Vec<String>, tools: &ToolRegistry) {
    let has_deferred = names.iter().any(|n| tools.is_deferred(n));
    if !has_deferred {
        return;
    }
    for executor in [
        crate::tools::tool_search::TOOL_SEARCH_NAME,
        crate::tools::defer_execute::DEFER_EXECUTE_NAME,
    ] {
        if tools.is_registered(executor) && !names.iter().any(|n| n == executor) {
            names.push(executor.to_string());
        }
    }
}

/// MCP 工具简要信息（UI 展示用）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolBrief {
    pub name: String,
    pub description: String,
}

impl ToolRegistry {
    /// 某 MCP server（plugin_id + server 名）当前已注册的工具。
    /// 按 doc_source `plugin:{plugin_id}:mcp:{server}:{tool}` 前缀匹配。
    pub fn mcp_tools_for_server(&self, plugin_id: &str, server: &str) -> Vec<McpToolBrief> {
        let g = self.inner.read();
        let prefix = format!("plugin:{plugin_id}:mcp:{server}:");
        let mut out: Vec<McpToolBrief> = g
            .values()
            .filter(|e| {
                e.plugin_id.as_deref() == Some(plugin_id)
                    && e.doc_source.starts_with(prefix.as_str())
            })
            .map(|e| McpToolBrief {
                name: e.def.name.clone(),
                description: e.doc_markdown.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

/// Registry tool id (trimmed); must match the flat name registered in [`ToolRegistry`].
pub fn registry_tool_base_name(raw: &str) -> &str {
    raw.trim()
}

/// Flat `file_write` / `file_edit` need approval; other file tools are low risk.
pub fn file_tool_effective_risk_level(tool_name: &str, _args: &Value) -> &'static str {
    match tool_name.trim() {
        "file_write" | "file_edit" => "high",
        _ => "low",
    }
}

/// Normalize tool id from a provider tool call (flat registry name only).
pub fn normalize_tool_invoke_name(raw_name: &str, args: Value) -> (String, Value) {
    (raw_name.trim().to_string(), args)
}

/// MCP 工具元数据（由 `doc_source` 解析：`plugin:{id}:mcp:{server}:{tool}`）。
#[derive(Debug, Clone)]
pub struct McpToolMeta {
    pub plugin_id: String,
    pub server: String,
    pub tool: String,
}

/// One registered tool: identity ([`ToolDef`]), OpenAI/XML documentation, approval policy, handler.
#[derive(Clone)]
pub struct ToolEntry {
    pub def: ToolDef,
    pub risk_level: String,
    pub requires_approval: bool,
    /// When true, the tool may only appear inside `<sidecar_tools>` / `<call>`, not as the root
    /// `<tool_name>` when any sidecar calls are present (see sidecar tool docs).
    pub is_sidecar: bool,
    /// Repo-relative path under `crates/pointer-core/src/` to the tool prompt `.md`.
    /// Dedup key for [`crate::tools_system_appendix::generate_tools_system_appendix`].
    /// Plugin tools use a dynamic key (`plugin:{plugin_id}:{tool}`) instead of a static path.
    pub doc_source: std::borrow::Cow<'static, str>,
    pub doc_markdown: String,
    /// Standalone JSON Schema; when present, used instead of extracting from `doc_markdown`
    /// YAML frontmatter. Set when tools are registered from `.schema.yaml` files.
    pub schema: Option<serde_json::Value>,
    pub handler: ToolHandler,
    /// Optional UI label/summary formatter for chat tool cards.
    pub display: Option<ToolDisplayFn>,
    /// When true, a lone successful invocation ends the agent run and the host delivers
    /// the tool output as the final assistant message (e.g. `video_generate`).
    pub final_reply: bool,
    /// When true, the tool may run concurrently with other eligible tools in the same batch.
    pub parallel_eligible: bool,
    /// One-line purpose, used as the native `function.description` when set.
    pub description: Option<String>,
    /// Conflict class for batch scheduling (path, subagent, media, …).
    pub conflict_class: parallel::ToolConflictClass,
    /// Explicit subagent inheritance policy. `None` defaults to inheritable.
    pub inherit_to_subagent: Option<bool>,
    /// Plugin provenance: set when the tool is registered by a plugin (P1).
    pub plugin_id: Option<String>,
    /// When true, the tool requires user approval even when global `tool_approval_mode`
    /// is `auto` (e.g. MCP per-tool `approval_mode=prompt`).
    pub force_approval: bool,
    /// Per-invocation forced approval; overrides static `force_approval` when set.
    pub invocation_forces_approval: Option<ToolApprovalFn>,
}

impl ToolEntry {
    pub fn new(
        name: impl Into<String>,
        doc_source: impl Into<std::borrow::Cow<'static, str>>,
        risk_level: impl Into<String>,
        requires_approval: bool,
        doc_markdown: impl Into<String>,
        handler: ToolHandler,
    ) -> Self {
        Self::new_inner(
            name,
            doc_source,
            risk_level,
            requires_approval,
            false,
            doc_markdown,
            handler,
        )
    }

    /// Sidecar-only tools (`task_board`, …): enforced by [`ToolRegistry::is_sidecar_tool`] / envelope validation; long-form docs live in `doc_markdown` (`generate_tools_system_appendix`).
    pub fn new_sidecar(
        name: impl Into<String>,
        doc_source: impl Into<std::borrow::Cow<'static, str>>,
        risk_level: impl Into<String>,
        requires_approval: bool,
        doc_markdown: impl Into<String>,
        handler: ToolHandler,
    ) -> Self {
        Self::new_inner(
            name,
            doc_source,
            risk_level,
            requires_approval,
            true,
            doc_markdown,
            handler,
        )
    }

    fn new_inner(
        name: impl Into<String>,
        doc_source: impl Into<std::borrow::Cow<'static, str>>,
        risk_level: impl Into<String>,
        requires_approval: bool,
        is_sidecar: bool,
        doc_markdown: impl Into<String>,
        handler: ToolHandler,
    ) -> Self {
        let name = name.into();
        let (parallel_eligible, conflict_class) =
            parallel::infer_parallel_metadata(&name, is_sidecar);
        Self {
            def: ToolDef { name },
            risk_level: risk_level.into(),
            requires_approval,
            is_sidecar,
            doc_source: doc_source.into(),
            doc_markdown: doc_markdown.into(),
            schema: None,
            handler,
            display: None,
            final_reply: false,
            parallel_eligible,
            conflict_class,
            inherit_to_subagent: None,
            plugin_id: None,
            description: None,
            force_approval: false,
            invocation_forces_approval: None,
        }
    }

    /// One-line "what this tool does", sent as the native `function.description`.
    ///
    /// Without it, tools that share a prompt file fall back to
    /// `"<name>: parameters in schema; full usage in system Tools appendix."` —
    /// a placeholder that leaves the model choosing by name alone.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        let s = description.into();
        let s = s.trim();
        if !s.is_empty() {
            self.description = Some(s.to_string());
        }
        self
    }

    /// Register a tool with a standalone JSON Schema (from `.schema.yaml`), bypassing
    /// `doc_markdown` YAML frontmatter extraction.
    pub fn with_schema(mut self, schema: serde_json::Value) -> Self {
        self.schema = Some(schema);
        self
    }

    pub fn with_display(mut self, display: ToolDisplayFn) -> Self {
        self.display = Some(display);
        self
    }

    pub fn with_final_reply(mut self, final_reply: bool) -> Self {
        self.final_reply = final_reply;
        self
    }

    pub fn with_parallel_metadata(
        mut self,
        parallel_eligible: bool,
        conflict_class: parallel::ToolConflictClass,
    ) -> Self {
        self.parallel_eligible = parallel_eligible;
        self.conflict_class = conflict_class;
        self
    }

    pub fn with_subagent_inheritance(mut self, inherit: bool) -> Self {
        self.inherit_to_subagent = Some(inherit);
        self
    }

    /// Mark the tool as provided by a plugin (P1 provenance for allowlist / observability).
    pub fn with_plugin_id(mut self, plugin_id: impl Into<String>) -> Self {
        self.plugin_id = Some(plugin_id.into());
        self
    }

    /// Force approval for this tool regardless of global `tool_approval_mode`.
    pub fn with_force_approval(mut self, force: bool) -> Self {
        self.force_approval = force;
        self
    }

    /// Decide forced approval from the concrete invocation arguments.
    pub fn with_invocation_forces_approval<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&Value) -> bool + Send + Sync + 'static,
    {
        self.invocation_forces_approval = Some(Arc::new(predicate));
        self
    }
}

#[derive(Debug, Clone)]
pub struct XmlToolDescriptor {
    pub name: String,
    pub doc_source: std::borrow::Cow<'static, str>,
    pub doc_markdown: String,
}

#[derive(Default)]
pub struct ToolRegistry {
    inner: RwLock<HashMap<String, ToolEntry>>,
    /// 连接器工具按 wire 名共享一个条目（模型可见名稳定），这里记录每个工具
    /// 被哪些会话用户（`user_key`）启用；注销只移除当前用户归属，空集合才删条目。
    connector_owners: RwLock<HashMap<String, std::collections::HashSet<String>>>,
    /// 延迟注册（deferred）工具的规范名：默认不进模型工具列表，需 `ToolSearch` 加载。
    deferred: RwLock<std::collections::HashSet<String>>,
    /// 别名 → 规范 deferred 工具名（裸工具名 / 旧 `mcp.<server>.<tool>`）。
    deferred_aliases: RwLock<HashMap<String, String>>,
    /// 已加载 deferred 工具：key = `(conversation_id, agent_instance_id)`（缺 instance 时只用 conversation_id）。
    /// 仅内存，不落盘；子智能体默认不继承父级已加载集合。
    loaded: RwLock<HashMap<String, std::collections::HashSet<String>>>,
    /// MCP 工具刷新钩子：key 区分 plugin/global/connector server；由
    /// [`Self::refresh_mcp_tools_if_changed`] 触发，钩子内部检查 client 的
    /// `tools_changed` 标记并在有变化时重新 `tools/list` + 更新注册表。
    mcp_refresh_hooks: RwLock<HashMap<String, McpRefreshHook>>,
}

/// MCP 工具刷新钩子（注册表由参数传入，不捕获 `Arc<ToolRegistry>`）。
pub type McpRefreshHook = Arc<dyn Fn(&ToolRegistry) + Send + Sync>;

/// `ToolSearch` 返回的 deferred 工具描述。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeferredToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// 把 MCP server / tool 名清洗成 wire 名片段（只保留 ASCII 字母数字、`_`、`-`）。
pub fn sanitize_mcp_component(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "tool".to_string()
    } else {
        trimmed
    }
}

/// 规范 MCP 工具名：`mcp__<sanitized server>__<sanitized tool>`（≤64 字符，超长带 hash）。
pub fn canonical_mcp_tool_name(server: &str, tool: &str) -> String {
    let raw = format!(
        "mcp__{}__{}",
        sanitize_mcp_component(server),
        sanitize_mcp_component(tool)
    );
    if raw.len() <= 64 {
        return raw;
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    let suffix = &digest[..8];
    let mut head: String = raw.chars().take(55).collect();
    head = head.trim_end_matches('_').to_string();
    format!("{head}_{suffix}")
}

/// 兼容别名：裸工具名 + 旧 `mcp.<server>.<tool>` + 旧 wire 名 `mcp_<server>_<tool>`。
pub fn mcp_tool_aliases(server: &str, tool: &str, canonical: &str) -> Vec<String> {
    let mut out = Vec::new();
    for alias in [
        tool.trim().to_string(),
        format!("mcp.{server}.{tool}"),
        crate::plugins::mcp::sanitize_mcp_wire_name(server, tool),
    ] {
        if !alias.is_empty() && alias != canonical && !out.contains(&alias) {
            out.push(alias);
        }
    }
    out
}

thread_local! {
    /// 当前线程正在执行的 `ToolRegistry`（`ToolSearch` / `DeferExecuteTool` 等需要
    /// 读取注册表的 handler 使用）。只在 `ToolRegistry::invoke` 调用栈内有效。
    static CURRENT_REGISTRY: std::cell::Cell<*const ToolRegistry> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

struct CurrentRegistryGuard(*const ToolRegistry);

impl Drop for CurrentRegistryGuard {
    fn drop(&mut self) {
        CURRENT_REGISTRY.with(|c| c.set(self.0));
    }
}

/// 在当前 `ToolRegistry::invoke` 调用栈内访问注册表；不在工具执行上下文时返回 `None`。
pub fn with_current_registry<R>(f: impl FnOnce(&ToolRegistry) -> R) -> Option<R> {
    let ptr = CURRENT_REGISTRY.with(|c| c.get());
    if ptr.is_null() {
        return None;
    }
    // SAFETY: 指针只在 `invoke` 的同步调用栈内设置，`CurrentRegistryGuard` 在
    // `invoke` 返回前恢复上一个值；handler 是同步函数，不会跨线程持有该指针。
    let reg = unsafe { &*ptr };
    Some(f(reg))
}

type ConversationCleanupHook = Arc<dyn Fn(&str) + Send + Sync>;

static CONVERSATION_CLEANUP_HOOKS: std::sync::OnceLock<
    std::sync::Mutex<Vec<ConversationCleanupHook>>,
> = std::sync::OnceLock::new();

/// 注册“会话被删除时清理内存态”的回调（`AppState` 用它挂上 `ToolRegistry` 的
/// loaded 集合清理）。store 层拿不到 `AppState`，因此经这个进程级钩子转达。
pub fn register_conversation_cleanup_hook(hook: ConversationCleanupHook) {
    let hooks = CONVERSATION_CLEANUP_HOOKS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut g) = hooks.lock() {
        g.push(hook);
    }
}

/// 会话删除时由 `session_env::release_for_deleted_conversation` 调用。
pub fn clear_loaded_for_deleted_conversation(conversation_id: &str) {
    // P0-7：释放该会话下沙箱 stdio MCP 的长驻进程（不依赖是否注册了其它钩子）。
    crate::plugins::mcp::forget_stdio_sessions_for_conversation(conversation_id);
    let Some(hooks) = CONVERSATION_CLEANUP_HOOKS.get() else {
        return;
    };
    let hooks = match hooks.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    for hook in hooks {
        hook(conversation_id);
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn user_owner_key(session_user_id: &str) -> String {
        crate::user_key::user_key(session_user_id)
    }

    pub fn register(&self, entry: ToolEntry) {
        self.inner.write().insert(entry.def.name.clone(), entry);
    }

    /// 注册/替换一个 MCP 工具刷新钩子（key 见 `mcp_refresh_hook_key` /
    /// `connector_mcp_refresh_hook_key`）。
    pub fn set_mcp_refresh_hook(&self, key: impl Into<String>, hook: McpRefreshHook) {
        self.mcp_refresh_hooks.write().insert(key.into(), hook);
    }

    /// 移除一个 MCP 刷新钩子（避免持有旧 client `Arc` 导致进程/连接不释放）。
    pub fn remove_mcp_refresh_hook(&self, key: &str) {
        self.mcp_refresh_hooks.write().remove(key);
    }

    fn remove_mcp_refresh_hooks_with_prefix(&self, prefix: &str) {
        self.mcp_refresh_hooks
            .write()
            .retain(|k, _| !k.starts_with(prefix));
    }

    /// 当前已注册的刷新钩子 key（排序；测试 / 诊断用）。
    pub fn mcp_refresh_hook_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.mcp_refresh_hooks.read().keys().cloned().collect();
        keys.sort();
        keys
    }

    /// 触发所有 MCP 刷新钩子：钩子内部检查对应 client 的 `tools_changed`
    /// 标记，无变化时立即返回（无通知时不发任何请求）。
    ///
    /// 先快照钩子列表再逐个调用（不持锁），避免钩子更新注册表时重入死锁；
    /// 单个钩子 panic 只记日志，不中断其余 server 与对话主流程。
    pub fn refresh_mcp_tools_if_changed(&self) {
        let hooks: Vec<McpRefreshHook> = self
            .mcp_refresh_hooks
            .read()
            .values()
            .cloned()
            .collect();
        if hooks.is_empty() {
            return;
        }
        for hook in hooks {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(self))).is_err() {
                log::warn!("mcp: 工具刷新钩子执行异常，已忽略");
            }
        }
    }

    /// 解析 MCP `doc_source`（`plugin:{id}:mcp:{server}:{tool}` 或
    /// `connector:{id}:mcp:{server}:{tool}`）里的 server 名。
    fn mcp_doc_source_server(doc: &str) -> Option<&str> {
        let mut parts = doc.split(':');
        if !matches!(parts.next(), Some("plugin") | Some("connector")) {
            return None;
        }
        parts.next()?; // plugin_id / connector_id
        if parts.next() != Some("mcp") {
            return None;
        }
        parts.next()
    }

    /// 注册连接器 MCP 工具：同名 wire 名共享一个条目，追加当前用户的启用归属。
    ///
    /// handler 按当前调用的会话用户路由到各自 MCP client，因此多用户同时启用同一
    /// 连接器时不需要（也不能）让后注册者覆盖条目。
    pub fn register_connector_tool(&self, entry: ToolEntry, session_user_id: &str) {
        let owner = Self::user_owner_key(session_user_id);
        let name = entry.def.name.clone();
        let mut g = self.inner.write();
        g.insert(name.clone(), entry);
        self.connector_owners
            .write()
            .entry(name)
            .or_default()
            .insert(owner);
    }

    /// 延迟注册一个工具：默认不进入模型工具列表，需 `ToolSearch` 加载后才可见。
    ///
    /// `aliases` 为兼容别名（裸工具名、旧 `mcp.<server>.<tool>`）；别名不会覆盖
    /// 已真实注册的工具名，也不会覆盖先登记的别名。
    pub fn register_deferred(&self, entry: ToolEntry, aliases: &[String]) {
        let name = entry.def.name.clone();
        self.inner.write().insert(name.clone(), entry);
        self.deferred.write().insert(name.clone());
        self.register_deferred_aliases(&name, aliases);
    }

    fn register_deferred_aliases(&self, name: &str, aliases: &[String]) {
        let existing: std::collections::HashSet<String> =
            self.inner.read().keys().cloned().collect();
        let mut amap = self.deferred_aliases.write();
        for alias in aliases {
            let alias = alias.trim();
            if alias.is_empty() || alias == name || existing.contains(alias) {
                continue;
            }
            amap.entry(alias.to_string())
                .or_insert_with(|| name.to_string());
        }
    }

    /// 注册连接器 MCP 工具（deferred 版本）：共享 wire 名条目 + 当前用户归属 + 别名。
    pub fn register_connector_tool_deferred(
        &self,
        entry: ToolEntry,
        session_user_id: &str,
        aliases: &[String],
    ) {
        let owner = Self::user_owner_key(session_user_id);
        let name = entry.def.name.clone();
        {
            let mut g = self.inner.write();
            g.insert(name.clone(), entry);
            self.connector_owners
                .write()
                .entry(name.clone())
                .or_default()
                .insert(owner);
        }
        self.deferred.write().insert(name.clone());
        self.register_deferred_aliases(&name, aliases);
    }

    /// `(conversation_id, agent_instance_id)` 拼成 loaded 集合 key；无 instance 时退回 conversation_id。
    pub fn session_loaded_key(conversation_id: &str, agent_instance_id: Option<&str>) -> String {
        let cid = conversation_id.trim();
        match agent_instance_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(inst) => format!("{cid}::{inst}"),
            None => cid.to_string(),
        }
    }

    /// 工具名是否是 deferred（默认不进模型工具列表）。
    pub fn is_deferred(&self, name: &str) -> bool {
        self.deferred.read().contains(name)
    }

    pub fn is_registered(&self, name: &str) -> bool {
        self.inner.read().contains_key(name)
    }

    pub fn plugin_id_of(&self, name: &str) -> Option<String> {
        let key = self.resolve_lookup_name(name);
        self.inner.read().get(&key).and_then(|e| e.plugin_id.clone())
    }

    /// 按名查表时使用的真实键：真实注册名优先；否则把旧裸名 / 旧 wire 名按
    /// deferred alias 映射到规范名。两者都没有时原样返回（保持原报错文案）。
    fn resolve_lookup_name(&self, raw: &str) -> String {
        if self.inner.read().contains_key(raw) {
            return raw.to_string();
        }
        if let Some(canonical) = self.resolve_deferred_name(raw) {
            return canonical;
        }
        raw.to_string()
    }

    /// 把裸工具名 / 旧 `mcp.<server>.<tool>` 别名解析成规范 deferred 工具名。
    pub fn resolve_deferred_name(&self, raw: &str) -> Option<String> {
        let name = raw.trim();
        if name.is_empty() {
            return None;
        }
        let deferred = self.deferred.read();
        if deferred.contains(name) {
            return Some(name.to_string());
        }
        // 真实注册名优先：同名 alias 不得覆盖真实工具。
        if self.inner.read().contains_key(name) {
            return None;
        }
        let aliases = self.deferred_aliases.read();
        let canonical = aliases.get(name)?;
        if deferred.contains(canonical.as_str()) {
            Some(canonical.clone())
        } else {
            None
        }
    }

    /// 当前注册的 deferred 规范工具名（排序）。
    pub fn deferred_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.deferred.read().iter().cloned().collect();
        names.sort();
        names
    }

    /// deferred 工具的模型可见描述（name / description / input_schema）。
    pub fn deferred_tool_info(&self, name: &str) -> Option<DeferredToolInfo> {
        let key = self.resolve_lookup_name(name);
        let g = self.inner.read();
        let entry = g.get(&key)?;
        let description = entry
            .description
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| entry.doc_markdown.trim().chars().take(1024).collect());
        let input_schema = entry
            .schema
            .clone()
            .filter(|s| s.is_object())
            .unwrap_or_else(|| {
                json_schema_from_markdown(&entry.doc_markdown).unwrap_or_else(|_| {
                    serde_json::json!({"type": "object", "properties": {}})
                })
            });
        Some(DeferredToolInfo {
            name: entry.def.name.clone(),
            description,
            input_schema,
        })
    }

    /// 标记某 session（`(conversation_id, agent_instance_id)`）已加载的 deferred 工具。
    pub fn mark_loaded(&self, key: &str, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let mut loaded = self.loaded.write();
        let set = loaded.entry(key.to_string()).or_default();
        for name in names {
            if self.deferred.read().contains(name.as_str()) {
                set.insert(name.clone());
            }
        }
        if set.is_empty() {
            loaded.remove(key);
        }
    }

    /// 某 session 已加载的 deferred 工具集合。
    pub fn loaded_for(&self, key: &str) -> std::collections::HashSet<String> {
        self.loaded.read().get(key).cloned().unwrap_or_default()
    }

    /// 清理某会话（含所有 agent instance）的已加载集合。
    pub fn clear_loaded_for_conversation(&self, conversation_id: &str) {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return;
        }
        let prefix = format!("{cid}::");
        self.loaded
            .write()
            .retain(|k, _| k != cid && !k.starts_with(&prefix));
    }

    /// 模型可见的 allow 列表：非 deferred 全部可见；deferred 仅在已加载时可见。
    ///
    /// `allow` 为空沿用既有语义（全部允许），此时返回全部可见工具名。
    pub fn filter_visible_tool_names(
        &self,
        allow: &[String],
        loaded: &std::collections::HashSet<String>,
    ) -> Vec<String> {
        let deferred = self.deferred.read();
        if allow.is_empty() {
            let inner = self.inner.read();
            let mut out: Vec<String> = inner
                .keys()
                .filter(|n| !deferred.contains(*n) || loaded.contains(*n))
                .cloned()
                .collect();
            out.sort();
            return out;
        }
        allow
            .iter()
            .filter(|n| !deferred.contains(n.as_str()) || loaded.contains(n.as_str()))
            .cloned()
            .collect()
    }

    fn forget_deferred_name(&self, name: &str) {
        self.deferred.write().remove(name);
        self.deferred_aliases.write().retain(|_, v| v != name);
        let mut loaded = self.loaded.write();
        for set in loaded.values_mut() {
            set.remove(name);
        }
        loaded.retain(|_, set| !set.is_empty());
    }

    /// 注销某用户对某连接器的工具归属；只移除该用户，其他用户仍可见时保留条目。
    /// 返回该用户失去可见性的工具数。同时移除该用户该连接器的全部刷新钩子。
    pub fn unregister_connector_by_user(&self, session_user_id: &str, connector_id: &str) -> usize {
        self.unregister_connector_tools_by_user(session_user_id, connector_id, None)
    }

    /// 只注销某用户在某连接器某 MCP server 下的工具（`notifications/tools/list_changed`
    /// 刷新用）；其他用户以及同用户其他 server 的工具/归属保持不变。
    pub fn unregister_connector_server_by_user(
        &self,
        session_user_id: &str,
        connector_id: &str,
        server: &str,
    ) -> usize {
        self.unregister_connector_tools_by_user(session_user_id, connector_id, Some(server))
    }

    fn unregister_connector_tools_by_user(
        &self,
        session_user_id: &str,
        connector_id: &str,
        server: Option<&str>,
    ) -> usize {
        let owner = Self::user_owner_key(session_user_id);
        let plugin_id = crate::connectors::runtime::connector_session_key(connector_id);
        let mut g = self.inner.write();
        let names: Vec<String> = g
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(plugin_id.as_str()))
            .filter(|e| e.doc_source.as_ref().contains(":mcp:"))
            .filter(|e| {
                server.is_none_or(|s| Self::mcp_doc_source_server(e.doc_source.as_ref()) == Some(s))
            })
            .map(|e| e.def.name.clone())
            .collect();
        let mut owners = self.connector_owners.write();
        let mut removed_for_user = 0;
        let mut removed_names = Vec::new();
        for name in names {
            let mut entry_removed = false;
            if let Some(set) = owners.get_mut(&name) {
                if set.remove(&owner) {
                    removed_for_user += 1;
                }
                if set.is_empty() {
                    owners.remove(&name);
                    entry_removed = true;
                }
            } else {
                // 兼容没有归属记录的旧条目：仅当 plugin_id 与当前用户 scoped key 匹配时移除。
                let scoped = crate::connectors::runtime::connector_session_key_for(
                    session_user_id,
                    connector_id,
                );
                if g.get(&name)
                    .and_then(|e| e.plugin_id.as_deref())
                    .is_some_and(|id| id == scoped)
                {
                    entry_removed = true;
                    removed_for_user += 1;
                }
            }
            if entry_removed {
                g.remove(&name);
                removed_names.push(name);
            }
        }
        drop(owners);
        drop(g);
        for name in removed_names {
            self.forget_deferred_name(&name);
        }
        if server.is_none() {
            let prefix = format!(
                "connector:{}:{}:",
                crate::user_key::user_key(session_user_id),
                connector_id
            );
            self.remove_mcp_refresh_hooks_with_prefix(&prefix);
        }
        removed_for_user
    }

    /// Remove a tool by exact registry name. Returns whether it was present.
    pub fn unregister(&self, name: &str) -> bool {
        let removed = self.inner.write().remove(name).is_some();
        if removed {
            self.forget_deferred_name(name);
        }
        removed
    }

    /// Remove every tool provided by a plugin (plugin disable/uninstall lifecycle).
    /// Returns the number of removed tools.
    pub fn unregister_by_plugin(&self, plugin_id: &str) -> usize {
        let mut g = self.inner.write();
        let names: Vec<String> = g
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(plugin_id))
            .map(|e| e.def.name.clone())
            .collect();
        let n = names.len();
        for name in &names {
            g.remove(name);
        }
        drop(g);
        for name in &names {
            self.forget_deferred_name(name);
        }
        // 插件禁用/卸载：移除该插件的 MCP 刷新钩子，释放旧 client Arc。
        self.remove_mcp_refresh_hooks_with_prefix(&format!("plugin:{plugin_id}:"));
        n
    }

    /// Remove only MCP-provided tools of a plugin (MCP restart keeps sidecar tools).
    /// Returns the number of removed tools. Also drops the plugin's refresh hooks.
    pub fn unregister_mcp_by_plugin(&self, plugin_id: &str) -> usize {
        let mut g = self.inner.write();
        let names: Vec<String> = g
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(plugin_id))
            .filter(|e| e.doc_source.as_ref().contains(":mcp:"))
            .map(|e| e.def.name.clone())
            .collect();
        let n = names.len();
        for name in &names {
            g.remove(name);
        }
        drop(g);
        for name in &names {
            self.forget_deferred_name(name);
        }
        self.remove_mcp_refresh_hooks_with_prefix(&format!("plugin:{plugin_id}:"));
        // P0-7：插件 / 全局 MCP 注销时释放其沙箱 stdio 长驻会话。
        crate::plugins::mcp::forget_stdio_sessions_for_plugin(plugin_id);
        n
    }

    /// 只注销某 plugin（插件 / 全局 / 连接器 `plugin_id`）下某个 MCP server 的工具，
    /// 保留同 plugin 其他 server 的工具。`notifications/tools/list_changed` 刷新用
    /// （不触碰刷新钩子本身）。
    /// 返回移除的工具数。
    pub fn unregister_mcp_server(&self, plugin_id: &str, server: &str) -> usize {
        let mut g = self.inner.write();
        let names: Vec<String> = g
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(plugin_id))
            .filter(|e| Self::mcp_doc_source_server(e.doc_source.as_ref()) == Some(server))
            .map(|e| e.def.name.clone())
            .collect();
        let n = names.len();
        for name in &names {
            g.remove(name);
        }
        drop(g);
        for name in &names {
            self.forget_deferred_name(name);
        }
        n
    }

    /// 若该工具是插件 MCP 工具，返回其元数据（供 McpRequest Span 埋点）。
    pub fn mcp_tool_meta(&self, name: &str) -> Option<McpToolMeta> {
        let key = self.resolve_lookup_name(name);
        let g = self.inner.read();
        let entry = g.get(&key)?;
        let doc = entry.doc_source.as_ref();
        // 格式：plugin:{id}:mcp:{server}:{tool} 或 connector:{id}:mcp:{server}:{tool}
        let mut parts = doc.split(':');
        if !matches!(parts.next(), Some("plugin") | Some("connector")) {
            return None;
        }
        let plugin_id = parts.next()?.to_string();
        if parts.next() != Some("mcp") {
            return None;
        }
        let server = parts.next()?.to_string();
        let tool = parts.next()?.to_string();
        Some(McpToolMeta {
            plugin_id,
            server,
            tool,
        })
    }

    /// Tool names registered by a plugin (for re-register / UI listing).
    pub fn tool_names_by_plugin(&self, plugin_id: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .inner
            .read()
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(plugin_id))
            .map(|e| e.def.name.clone())
            .collect();
        names.sort();
        names
    }

    /// 插件自己声明的工具名（sidecar `[[tools.tool]]` + MCP 工具）。
    ///
    /// 专家插件会话召唤时，插件可能未全局启用；其 agent 的工具解析按 plugin_id
    /// 追加这些工具，保证专家在会话里能用到自带能力。
    pub fn plugin_tool_names(&self, plugin_id: &str) -> Vec<String> {
        let pid = plugin_id.trim();
        if pid.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<String> = self
            .inner
            .read()
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(pid))
            .map(|e| e.def.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// 插件 MCP 工具名（`doc_source` 含 `:mcp:` 的那部分）。
    pub fn plugin_mcp_tool_names(&self, plugin_id: &str) -> Vec<String> {
        let pid = plugin_id.trim();
        if pid.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<String> = self
            .inner
            .read()
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(pid))
            .filter(|e| e.doc_source.as_ref().contains(":mcp:"))
            .map(|e| e.def.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn is_inheritable_to_subagent(&self, name: &str) -> bool {
        let key = self.resolve_lookup_name(name);
        self.inner
            .read()
            .get(&key)
            .map(|entry| entry.inherit_to_subagent.unwrap_or(true))
            .unwrap_or(false)
    }

    /// 全局 MCP 工具名（`mcp.<server>.<tool>`，plugin_id = `__global__`）。
    /// 对话工具解析在 allow_tools 为空时默认追加它们（注册即生效，无需显式配置）。
    pub fn global_mcp_tool_names(&self) -> Vec<String> {
        self.inner
            .read()
            .values()
            .filter(|e| e.plugin_id.as_deref() == Some(crate::plugins::mcp::GLOBAL_MCP_KEY))
            .map(|e| e.def.name.clone())
            .collect()
    }

    /// 连接器 MCP 工具名（全部用户；`plugin_id` 以 `connector:` 开头）。
    ///
    /// 对话 / agent 的默认可见性必须用 [`Self::connector_tool_names_for`] 按当前会话用户过滤；
    /// 本方法只用于管理端展示与测试。
    pub fn connector_tool_names(&self) -> Vec<String> {
        self.inner
            .read()
            .values()
            .filter(|e| {
                e.plugin_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(crate::connectors::runtime::CONNECTOR_PLUGIN_PREFIX))
            })
            .map(|e| e.def.name.clone())
            .collect()
    }

    /// 某个会话用户可见的连接器 MCP 工具名。
    ///
    /// 共享条目按 `connector_owners` 判断归属；另兼容直接以用户 scoped `plugin_id`
    /// 注册的连接器工具（历史内置连接器遗留路径）。
    pub fn connector_tool_names_for(&self, session_user_id: &str) -> Vec<String> {
        let owner = Self::user_owner_key(session_user_id);
        let prefix = crate::connectors::runtime::connector_plugin_prefix_for(session_user_id);
        let inner = self.inner.read();
        let owners = self.connector_owners.read();
        inner
            .values()
            .filter(|e| {
                owners
                    .get(&e.def.name)
                    .is_some_and(|set| set.contains(&owner))
                    || e.plugin_id
                        .as_deref()
                        .is_some_and(|id| id.starts_with(&prefix))
            })
            .map(|e| e.def.name.clone())
            .collect()
    }

    /// 某个会话用户在某连接器下可见的工具名（连接器视图用）。
    pub fn connector_tool_names_for_connector(
        &self,
        session_user_id: &str,
        connector_id: &str,
    ) -> Vec<String> {
        let owner = Self::user_owner_key(session_user_id);
        let plugin_id = crate::connectors::runtime::connector_session_key(connector_id);
        let scoped = crate::connectors::runtime::connector_session_key_for(
            session_user_id,
            connector_id,
        );
        let inner = self.inner.read();
        let owners = self.connector_owners.read();
        let mut names: Vec<String> = inner
            .values()
            .filter(|e| {
                let pid = e.plugin_id.as_deref();
                let same_connector =
                    pid == Some(plugin_id.as_str()) || pid == Some(scoped.as_str());
                same_connector
                    && (owners
                        .get(&e.def.name)
                        .is_some_and(|set| set.contains(&owner))
                        || pid == Some(scoped.as_str()))
            })
            .map(|e| e.def.name.clone())
            .collect();
        names.sort();
        names
    }

    pub fn is_parallel_eligible(&self, raw_name: &str) -> bool {
        let base = registry_tool_base_name(raw_name);
        let key = self.resolve_lookup_name(base);
        self.inner
            .read()
            .get(&key)
            .map(|e| e.parallel_eligible)
            .unwrap_or(false)
    }

    pub fn tool_conflict_class(&self, raw_name: &str) -> parallel::ToolConflictClass {
        let base = registry_tool_base_name(raw_name);
        let key = self.resolve_lookup_name(base);
        self.inner
            .read()
            .get(&key)
            .map(|e| e.conflict_class)
            .unwrap_or(parallel::ToolConflictClass::SerialOnly)
    }

    pub fn list_defs(&self) -> Vec<ToolDef> {
        self.inner.read().values().map(|e| e.def.clone()).collect()
    }

    pub fn get_def(&self, name: &str) -> Option<ToolDef> {
        let key = self.resolve_lookup_name(name);
        self.inner.read().get(&key).map(|e| e.def.clone())
    }

    pub fn tool_risk_level(&self, name: &str) -> Option<String> {
        let key = self.resolve_lookup_name(name);
        self.inner.read().get(&key).map(|e| e.risk_level.clone())
    }

    /// Risk for a concrete invocation.
    pub fn tool_risk_level_for_invocation(
        &self,
        raw_tool_name: &str,
        _args: &Value,
    ) -> Option<String> {
        let base = registry_tool_base_name(raw_tool_name);
        self.tool_risk_level(base)
    }

    pub fn tool_requires_approval(&self, name: &str) -> bool {
        let key = self.resolve_lookup_name(name);
        self.inner
            .read()
            .get(&key)
            .is_some_and(|e| e.requires_approval)
    }

    /// Whether the tool forces approval even when global `tool_approval_mode=auto`.
    /// Accepts canonical names and deferred aliases.
    pub fn tool_forces_approval(&self, name: &str) -> bool {
        let key = self.resolve_lookup_name(name);
        self.inner
            .read()
            .get(&key)
            .is_some_and(|e| e.force_approval)
    }

    /// Whether this concrete invocation forces approval even in auto mode.
    /// Static `force_approval` wins; otherwise the per-invocation predicate runs.
    pub fn tool_invocation_forces_approval(&self, name: &str, args: &Value) -> bool {
        let key = self.resolve_lookup_name(name);
        let guard = self.inner.read();
        guard.get(&key).is_some_and(|entry| {
            entry.force_approval
                || entry
                    .invocation_forces_approval
                    .as_ref()
                    .is_some_and(|predicate| predicate(args))
        })
    }

    /// For merged `file` tool, only `write` and `edit` need approval; other tools use registry flag.
    /// Now that file_write / file_edit are separate tools, the `file` special case is removed.
    pub fn tool_invocation_needs_approval(&self, tool_id: &str, _args: &Value) -> bool {
        self.tool_requires_approval(tool_id)
    }

    /// Whether the base registry name is registered as a sidecar-only tool.
    pub fn is_sidecar_tool(&self, raw_name: &str) -> bool {
        let base = registry_tool_base_name(raw_name);
        let key = self.resolve_lookup_name(base);
        self.inner.read().get(&key).is_some_and(|e| e.is_sidecar)
    }

    /// Whether the tool is registered with [`ToolEntry::final_reply`].
    pub fn is_final_reply_tool(&self, raw_name: &str) -> bool {
        let base = registry_tool_base_name(raw_name);
        let key = self.resolve_lookup_name(base);
        self.inner.read().get(&key).is_some_and(|e| e.final_reply)
    }

    /// Lone successful `final_reply` tool — host should end the run and deliver output directly.
    pub fn should_finalize_after_success(
        &self,
        tool_calls: &[crate::models::ToolCall],
        tool_id: &str,
        ok: bool,
    ) -> bool {
        ok && tool_calls.len() == 1 && self.is_final_reply_tool(tool_id)
    }

    pub fn xml_tool_descriptors(&self, allow: &[String]) -> Vec<XmlToolDescriptor> {
        let mut out: Vec<XmlToolDescriptor> = self
            .inner
            .read()
            .values()
            .filter(|e| registry_tool_allowed(&e.def.name, allow))
            .map(|e| XmlToolDescriptor {
                name: e.def.name.clone(),
                doc_source: e.doc_source.clone(),
                doc_markdown: e.doc_markdown.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub fn invoke(
        &self,
        ctx: &crate::tools::context::ToolContext,
        name: &str,
        args: serde_json::Value,
    ) -> Result<String> {
        // 会话上下文在分发点构造**一次**，随调用传给工具实现。工具体不再查线程局部
        // / 回合快照要环境（`ctx.io()` 就是唯一答案）。
        //
        // `ToolContextGuard` 仍然保留：它负责身份（`session_user_id`）与工作区覆盖，
        // 这些还是线程局部；`tools/` 之外的层（`media` / `skills` / `plugins`）也还在
        // 读它。等阶段 3 全线推完再删。
        let session_ctx = ctx.to_session_ctx();
        let _ctx_guard = crate::tools::context::ToolContextGuard::enter(ctx.clone());
        let _registry_guard = CurrentRegistryGuard(CURRENT_REGISTRY.with(|c| {
            c.replace(self as *const ToolRegistry)
        }));
        let lookup_name = self.resolve_lookup_name(name);
        let g = self.inner.read();
        let entry = g
            .get(&lookup_name)
            .ok_or_else(|| anyhow::anyhow!("未注册的工具: {name}"))?;
        let handler = entry.handler.clone();
        drop(g);
        // A handler panic must not unwind into the agent loop: it would kill the run
        // task before it can write a terminal status, leaving the session stuck with
        // no error surfaced. Convert it into a normal tool failure instead.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handler(&session_ctx, args)
        })) {
            Ok(result) => result,
            Err(payload) => {
                let detail = crate::logging::panic_payload_message(payload.as_ref());
                log::error!("tool_invoke: handler panicked name={name}: {detail}");
                Err(anyhow::anyhow!("工具 {name} 执行异常：{detail}"))
            }
        }
    }

    /// UI display label + parameter summary for a tool invocation (not sent to the LLM).
    pub fn format_display(&self, raw_name: &str, args: &serde_json::Value) -> ToolDisplay {
        self.format_display_for(raw_name, args, crate::i18n::current_ui_locale())
    }

    /// Let a tool replace its own arguments before the UI ever sees them.
    ///
    /// `ask_user` accepts `{"file": "..."}` and only learns the questions when
    /// the tool runs — which is *after* the tool call was emitted, so the card
    /// had nothing to draw. Expanding here keeps the emitted arguments and the
    /// executed arguments the same payload.
    ///
    /// Returns `None` when the payload needs no rewrite, so callers can leave
    /// every other tool's raw argument text untouched.
    pub fn expand_args_for(
        &self,
        raw_name: &str,
        args: &serde_json::Value,
        env: &dyn crate::env::Environment,
        workspace_root: &str,
    ) -> Option<serde_json::Value> {
        if registry_tool_base_name(raw_name) != "ask_user" {
            return None;
        }
        match crate::tools::ask_user::expand_file_args(args, env, workspace_root) {
            Ok(expanded) => expanded,
            Err(err) => {
                // The tool reports this failure itself; the UI keeps the raw
                // arguments so the error is not hidden behind a silent rewrite.
                log::warn!("ask_user: 展开 file 失败，按原始参数发出: {err:#}");
                None
            }
        }
    }

    /// UI display label + parameter summary for an explicit UI locale.
    pub fn format_display_for(
        &self,
        raw_name: &str,
        args: &serde_json::Value,
        locale: crate::i18n::UiLocale,
    ) -> ToolDisplay {
        let base = registry_tool_base_name(raw_name);
        let key = self.resolve_lookup_name(base);
        let custom = self.inner.read().get(&key).and_then(|e| e.display.clone());
        format_tool_display_for(raw_name, args, custom.as_ref(), locale)
    }

    pub fn openai_tools(&self, allow: &[String]) -> Vec<serde_json::Value> {
        let g = self.inner.read();
        let allowed: Vec<&ToolEntry> = g
            .values()
            .filter(|e| registry_tool_allowed(&e.def.name, allow))
            .collect();

        let mut source_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for e in &allowed {
            *source_counts.entry(e.doc_source.as_ref()).or_default() += 1;
        }

        let mut out: Vec<serde_json::Value> = Vec::new();
        for e in allowed {
            let peers = *source_counts.get(e.doc_source.as_ref()).unwrap_or(&1);
            out.push(openai_tool_entry(
                &e.def.name,
                &openai_description_for_entry(
                    &e.def.name,
                    &e.doc_markdown,
                    peers,
                    e.doc_source.as_ref(),
                    e.description.as_deref(),
                ),
                openai_parameters_from_doc_or_builtin(
                    &e.def.name,
                    &e.doc_markdown,
                    e.schema.as_ref(),
                ),
            ));
        }
        out.sort_by(|a, b| {
            a["function"]["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["function"]["name"].as_str().unwrap_or(""))
        });
        out
    }
}

/// Whether a registry tool id is allowed (exact id or family entry in `allow`).
fn registry_tool_allowed(registry_name: &str, allow: &[String]) -> bool {
    registry_tool_in_allow_list(allow, registry_name)
}

fn openai_tool_entry(name: &str, description: &str, parameters: Value) -> Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters
        }
    })
}

/// Validate multi-call batch semantics:
/// - sidecar tools may appear multiple times and in any order,
/// - non-sidecar ("primary") tools may appear at most once per batch.
pub fn validate_envelope_tool_batch(
    tools: &ToolRegistry,
    batch: &[crate::models::ToolCall],
) -> Result<(), String> {
    let primary: Vec<&str> = batch
        .iter()
        .filter(|tc| !tools.is_sidecar_tool(&tc.name))
        .map(|tc| tc.name.as_str())
        .collect();
    if primary.len() > 1 {
        return Err(format!(
            "at most one non-sidecar tool is allowed per batch; got {}",
            primary.join(", ")
        ));
    }
    Ok(())
}

/// The short `function.description` used whenever the full doc lives in the
/// system Tools appendix. Public so benchmarks can send the same string the
/// model actually receives instead of a hand-copied one.
pub fn openai_compact_description(tool_name: &str) -> String {
    format!("{tool_name}: parameters in schema; full usage in system Tools appendix.")
}

/// OpenAI `function.description`: compact when doc is shared or long; appendix holds full docs.
/// MCP 工具例外：没有内置 md 文档，完整 description 是模型识别其用途的唯一依据（保留至 1024）。
fn openai_description_for_entry(
    name: &str,
    doc: &str,
    peers_sharing_doc_source: usize,
    doc_source: &str,
    description: Option<&str>,
) -> String {
    // 显式的一句话用途优先：这是模型选工具时唯一会读到的元数据。
    if let Some(s) = description.map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_string();
    }
    if peers_sharing_doc_source > 1 {
        return openai_compact_description(name);
    }
    let t = doc.trim();
    if t.is_empty() {
        return openai_compact_description(name);
    }
    if doc_source.contains(":mcp:") {
        return t.chars().take(1024).collect();
    }
    const SHORT_DOC_MAX: usize = 240;
    if t.chars().count() <= SHORT_DOC_MAX {
        return t.to_string();
    }
    openai_compact_description(name)
}

fn openai_parameters_from_doc_or_builtin(
    name: &str,
    doc: &str,
    schema: Option<&serde_json::Value>,
) -> serde_json::Value {
    // Prefer standalone schema (from .schema.yaml) over YAML frontmatter extraction.
    if let Some(s) = schema {
        if s.is_object() {
            return s.clone();
        }
    }
    match json_schema_from_markdown(doc) {
        Ok(s) if s.is_object() => s,
        _ => panic!("Tool `{name}` missing valid schema in doc_markdown frontmatter"),
    }
}

#[cfg(test)]
mod parse_args_tests {
    use super::file_tool_effective_risk_level;
    use super::normalize_tool_invoke_name;
    use super::registry_tool_base_name;
    use super::{parse_tool_call_arguments, parse_tool_call_arguments_strict};

    #[test]
    fn unwraps_json_string_payload() {
        let inner = r#"{"path":"crates/x.rs","content":"fn main(){}"}"#;
        let double = serde_json::to_string(inner).unwrap();
        let v = parse_tool_call_arguments(&double);
        assert_eq!(v["path"], "crates/x.rs");
        assert!(v["content"].as_str().is_some());
    }

    #[test]
    fn unwraps_arguments_wrapper() {
        let raw = r#"{"arguments":{"path":"a.txt","content":"z"}}"#;
        let v = parse_tool_call_arguments(raw);
        assert_eq!(v["path"], "a.txt");
    }

    #[test]
    fn keeps_arguments_when_sibling_fields_exist() {
        // DeferExecuteTool 的 `arguments` 是合法参数名，与 `tool_name` 同级，不能被当作包装键解包。
        let raw = r#"{"tool_name":"mcp__pointer-admin__admin_help","arguments":{}}"#;
        let v = parse_tool_call_arguments(raw);
        assert_eq!(v["tool_name"], "mcp__pointer-admin__admin_help");
        assert!(v["arguments"].is_object());
    }

    #[test]
    fn strips_markdown_fence() {
        let raw = "```json\n{\"path\":\"b\",\"content\":\"c\"}\n```";
        let v = parse_tool_call_arguments(raw);
        assert_eq!(v["path"], "b");
    }

    #[test]
    fn strict_parser_preserves_invalid_json_error() {
        let raw = r#"{"mode":"image","refs":["C:\Users\photo.png"]}"#;
        let err = parse_tool_call_arguments_strict(raw)
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid tool arguments JSON"));
        assert!(err.contains("escape"));
    }

    #[test]
    fn normalize_tool_call_arguments_for_api_wire() {
        use super::normalize_tool_call_arguments_for_api;
        assert_eq!(normalize_tool_call_arguments_for_api(""), "{}");
        assert_eq!(normalize_tool_call_arguments_for_api("   "), "{}");
        assert_eq!(
            normalize_tool_call_arguments_for_api(r#"{"index":3}"#),
            r#"{"index":3}"#
        );
        assert_eq!(normalize_tool_call_arguments_for_api("not-json"), "{}");
    }

    #[test]
    fn registry_tool_base_name_is_trimmed_flat_id() {
        assert_eq!(
            registry_tool_base_name("mouse_click_index"),
            "mouse_click_index"
        );
        assert_eq!(registry_tool_base_name("  file_read  "), "file_read");
    }

    #[test]
    fn normalize_tool_invoke_name_trims_only() {
        let args = serde_json::json!({"goal": "g"});
        let (id, out) = normalize_tool_invoke_name("  mouse_click_index  ", args.clone());
        assert_eq!(id, "mouse_click_index");
        assert_eq!(out, args);
    }

    #[test]
    fn file_risk_high_only_write_edit() {
        assert_eq!(
            file_tool_effective_risk_level("file_write", &serde_json::json!({})),
            "high"
        );
        assert_eq!(
            file_tool_effective_risk_level("file_edit", &serde_json::json!({})),
            "high"
        );
        assert_eq!(
            file_tool_effective_risk_level("file_read", &serde_json::json!({})),
            "low"
        );
        assert_eq!(
            file_tool_effective_risk_level("file_grep", &serde_json::json!({})),
            "low"
        );
    }
}

#[cfg(test)]
mod openai_tools_schema_tests {
    use super::ToolEntry;
    use super::ToolRegistry;
    use std::sync::Arc;

    #[test]
    fn final_reply_tool_finalize_only_when_lone_success() {
        let reg = ToolRegistry::new();
        reg.register(
            ToolEntry::new(
                "video_generate",
                "test:video",
                "medium",
                true,
                "doc",
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_final_reply(true),
        );
        let one = vec![crate::models::ToolCall {
            id: "tc1".into(),
            name: "video_generate".into(),
            arguments: "{}".into(),
            status: "pending".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            resolved_arguments: None,
            display_summary: None,
        }];
        assert!(reg.should_finalize_after_success(&one, "video_generate", true));
        assert!(!reg.should_finalize_after_success(&one, "video_generate", false));
        assert!(!reg.should_finalize_after_success(&[], "video_generate", true));
        assert!(!reg.is_final_reply_tool("file_read"));
    }

    #[test]
    fn openai_tools_flat_file_tool_uses_standalone_schema() {
        let reg = ToolRegistry::new();
        let doc = "### `file_read`\nShared file doc.";
        // Without schema, test will panic (no YAML frontmatter). Provide one.
        reg.register(
            ToolEntry::new(
                "file_read",
                "test:file_read",
                "low",
                false,
                doc,
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_schema(serde_json::json!({
                "type": "object",
                "properties": { "paths": { "type": "array" } },
                "required": ["paths"]
            })),
        );

        let tools = reg.openai_tools(&[]);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "file_read");
        let params = &tools[0]["function"]["parameters"];
        // Without schema, panics; with standalone schema field set, uses it.
        assert!(params["required"].as_array().is_some());
    }

    #[test]
    fn openai_tools_file_with_standalone_schema() {
        let reg = ToolRegistry::new();
        let doc = "### `file_write`\n-";
        reg.register(
            ToolEntry::new(
                "file_write",
                "test:file_write",
                "high",
                true,
                doc,
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_schema(serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "content": {} },
                "required": ["path", "content"]
            })),
        );

        let tools = reg.openai_tools(&[]);
        assert_eq!(tools.len(), 1);
        let params = &tools[0]["function"]["parameters"];
        assert_eq!(params["required"][0], "path");
    }

    #[test]
    fn openai_tools_skill_flat_uses_name() {
        let reg = ToolRegistry::new();
        reg.register(
            ToolEntry::new(
                "skill_read",
                "test:skill_read",
                "low",
                false,
                "### `skill_read`\n-",
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_schema(serde_json::json!({
                "type": "object",
                "properties": { "skill_id": { "type": "string" }, "path": { "type": "string" } },
                "required": ["skill_id", "path"]
            })),
        );
        let tools = reg.openai_tools(&[]);
        assert_eq!(tools[0]["function"]["name"], "skill_read");
    }

    #[test]
    fn openai_tools_task_board_flat_uses_name() {
        let reg = ToolRegistry::new();
        reg.register(
            ToolEntry::new(
                "task_board_patch",
                "test:task_board_patch",
                "low",
                false,
                "### `task_board_patch`\n-",
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_schema(serde_json::json!({
                "type": "object",
                "properties": { "items": {} },
                "required": []
            })),
        );
        let tools = reg.openai_tools(&[]);
        assert_eq!(tools[0]["function"]["name"], "task_board_patch");
    }

    #[test]
    fn normalize_allowed_accepts_flat_name() {
        use super::normalize_allowed_tool_names;
        use std::collections::HashSet;

        let available: HashSet<String> = ["task_board_patch".into(), "file_read".into()]
            .into_iter()
            .collect();
        let mut names = vec!["task_board_patch".into(), "file_read".into()];
        normalize_allowed_tool_names(&mut names, &available);
        assert!(names.contains(&"task_board_patch".to_string()));
        assert!(names.contains(&"file_read".to_string()));
    }

    #[test]
    fn registry_tool_in_allow_list_accepts_qualified_entry() {
        use super::registry_tool_in_allow_list;
        let allow = vec!["task_board_patch".into()];
        assert!(registry_tool_in_allow_list(&allow, "task_board_patch"));
        assert!(!registry_tool_in_allow_list(&allow, "terminal"));
    }

    #[test]
    fn registry_tool_in_allow_list_accepts_modified_click_family_for_flat_ids() {
        use super::registry_tool_in_allow_list;
        let allow = vec!["modified_click".into()];
        assert!(registry_tool_in_allow_list(&allow, "modified_click_select_at"));
        assert!(!registry_tool_in_allow_list(&allow, "mouse_click_at"));
    }

    #[test]
    fn registry_tool_in_allow_list_accepts_input_family_for_flat_ids() {
        use super::registry_tool_in_allow_list;
        let allow = vec!["input".into()];
        assert!(registry_tool_in_allow_list(&allow, "input_at"));
        assert!(registry_tool_in_allow_list(&allow, "input_focused"));
        assert!(!registry_tool_in_allow_list(&allow, "mouse_click_at"));
    }

    #[test]
    fn normalize_allowed_retains_desktop_tool_families() {
        use super::{normalize_allowed_tool_names, registry_tool_in_allow_list};
        use std::collections::HashSet;

        let available: HashSet<String> = [
            "mouse_click_index".into(),
            "input_at".into(),
            "input_focused".into(),
            "hotkey".into(),
        ]
        .into_iter()
        .collect();
        let mut names = vec![
            "mouse".into(),
            "input".into(),
            "mouse_click_index".into(),
            "input_at".into(),
            "hotkey".into(),
        ];
        normalize_allowed_tool_names(&mut names, &available);
        assert!(
            names.contains(&"input".to_string()),
            "family allow entry must survive normalize"
        );
        assert!(names.contains(&"mouse".to_string()));
        assert!(
            !names.contains(&"input_at".to_string()),
            "flat input ids collapse to family"
        );
        assert!(registry_tool_in_allow_list(&names, "input_at"));
        assert!(registry_tool_in_allow_list(&names, "input_focused"));
    }

    #[test]
    fn normalize_computer_agent_allowlist_permits_all_tool_families() {
        use super::{
            expand_family_allow_names, normalize_allowed_tool_names, registry_tool_in_allow_list,
        };
        use std::collections::HashSet;

        let available: HashSet<String> = [
            "mouse_click_index",
            "mouse_click_at",
            "mouse_scroll_current",
            "input_at",
            "input_focused",
            "modified_click_select_at",
            "clipboard_read",
            "clipboard_write",
            "hotkey",
            "wait",
            "task_board_patch",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let mut names = vec![
            "mouse".into(),
            "hotkey".into(),
            "input".into(),
            "modified_click".into(),
            "wait".into(),
            "clipboard".into(),
            "task_board".into(),
        ];
        names = expand_family_allow_names(&names, &available);
        normalize_allowed_tool_names(&mut names, &available);

        for tool in [
            "mouse_click_index",
            "input_at",
            "input_focused",
            "clipboard_read",
            "hotkey",
            "wait",
            "task_board_patch",
        ] {
            assert!(
                registry_tool_in_allow_list(&names, tool),
                "tool {tool} must be allowed; allowlist={names:?}"
            );
        }
    }

    #[test]
    fn openai_tools_modified_click_family_allow_exposes_flat_tools_with_schema() {
        use super::ToolEntry;
        use super::ToolRegistry;
        use std::collections::HashSet;
        use std::sync::Arc;

        // 走真实加载路径：`action` 由 load_desktop_schemas 注入，YAML 里没有。
        let yaml = include_str!("../agents/computer/tools/prompts/modified_click.schema.yaml");
        let schemas = crate::agents::computer::tools::load_desktop_schemas(yaml).unwrap();
        let doc = include_str!("../agents/computer/tools/prompts/modified_click.md");
        let reg = ToolRegistry::new();
        for name in [
            "modified_click_select_at",
            "modified_click_range_select_at",
        ] {
            let schema = schemas.get(name).cloned().unwrap();
            reg.register(
                ToolEntry::new(
                    name,
                    "agents/computer/tools/prompts/modified_click.md",
                    "low",
                    false,
                    doc,
                    Arc::new(|_ctx, _| Ok(String::new())),
                )
                .with_schema(schema),
            );
        }
        let allow = vec!["modified_click".into()];
        let tools = reg.openai_tools(&allow);
        assert_eq!(tools.len(), 2);
        let names: HashSet<_> = tools
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(names.contains("modified_click_select_at"));
        let click = tools
            .iter()
            .find(|t| t["function"]["name"] == "modified_click_select_at")
            .unwrap();
        // `action` 是唯一的目的字段（`goal` 已并入它）。
        let req = click["function"]["parameters"]["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "action"), "{req:?}");
        assert!(!req.iter().any(|v| v == "goal"), "{req:?}");
    }

    #[test]
    fn openai_tools_uses_compact_description_when_doc_source_shared() {
        use super::ToolEntry;
        use super::ToolRegistry;
        use std::sync::Arc;

        const MOUSE_DOC_SOURCE: &str = "agents/computer/tools/prompts/mouse.md";
        let reg = ToolRegistry::new();
        let shared =
            "### mouse family\nShared mouse doc body that would bloat API tools if repeated.";
        for name in ["mouse_click_index", "mouse_click_at", "mouse_hover_index"] {
            reg.register(
                ToolEntry::new(
                    name,
                    MOUSE_DOC_SOURCE,
                    "low",
                    false,
                    shared,
                    Arc::new(|_ctx, _| Ok(String::new())),
                )
                .with_schema(serde_json::json!({
                    "type": "object",
                    "properties": { "goal": { "type": "string" } },
                    "required": ["goal"]
                })),
            );
        }

        let allow = vec!["mouse".into()];
        let tools = reg.openai_tools(&allow);
        assert_eq!(tools.len(), 3);
        for t in &tools {
            let desc = t["function"]["description"].as_str().unwrap();
            assert!(!desc.contains("Shared mouse doc"));
            assert!(desc.contains("system Tools appendix"));
            assert!(desc.starts_with("mouse_"));
        }
        let descs: std::collections::HashSet<_> = tools
            .iter()
            .filter_map(|t| t["function"]["description"].as_str())
            .collect();
        assert_eq!(
            descs.len(),
            3,
            "each flat tool keeps a distinct compact description"
        );
    }

    #[test]
    fn openai_tools_uses_builtin_schema_when_doc_has_no_json_fence() {
        let reg = ToolRegistry::new();
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string" },
                "target_index": { "type": "integer" },
                "is_slider": { "type": "boolean" },
                "is_click_block": { "type": "boolean" }
            },
            "required": ["action", "is_slider", "target_index", "is_click_block"]
        });
        reg.register(
            ToolEntry::new(
                "sample_desktop_action",
                "test:sample_desktop_action",
                "high",
                false,
                "plain doc without schema fence",
                Arc::new(|_ctx, _| Ok(String::new())),
            )
            .with_schema(schema),
        );

        let tools = reg.openai_tools(&[]);
        assert_eq!(tools.len(), 1);
        let params = &tools[0]["function"]["parameters"];
        assert_eq!(params["required"][0], "action");
        assert_eq!(params["required"][2], "target_index");
        assert_eq!(
            params["properties"]["target_index"]["type"],
            "integer"
        );
        assert_eq!(params["properties"]["is_slider"]["type"], "boolean");
    }
}

#[cfg(test)]
mod parallel_metadata_tests {
    use super::parallel::ToolConflictClass;
    use super::ToolRegistry;
    use std::sync::Arc;

    #[test]
    fn registry_parallel_metadata_for_file_and_terminal() {
        let reg = ToolRegistry::new();
        let store = Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&reg, store);
        assert!(reg.is_parallel_eligible("file_read"));
        assert!(reg.is_parallel_eligible("file_write"));
        assert!(reg.is_parallel_eligible("terminal"));
        assert!(reg.is_parallel_eligible("web_search"));
        assert!(!reg.is_parallel_eligible("read_lints"));
        assert!(!reg.is_parallel_eligible("task_board_patch"));
        assert_eq!(
            reg.tool_conflict_class("file_read"),
            ToolConflictClass::FilePath
        );
        assert_eq!(
            reg.tool_conflict_class("terminal"),
            ToolConflictClass::Terminal
        );
    }

    #[test]
    fn default_parallel_limit_respects_cap() {
        use super::parallel::{default_parallel_limit, PARALLEL_LIMIT_CAP};
        let n = default_parallel_limit();
        assert!(n >= 1);
        assert!(n <= PARALLEL_LIMIT_CAP);
    }
}

#[cfg(test)]
mod subagent_inheritance_tests {
    use super::{ToolEntry, ToolRegistry};
    use std::sync::Arc;

    fn test_entry(name: &str) -> ToolEntry {
        ToolEntry::new(
            name,
            "test:subagent_inheritance",
            "low",
            false,
            "test doc",
            Arc::new(|_ctx, _| Ok(String::new())),
        )
    }

    #[test]
    fn tools_default_to_subagent_inheritable() {
        let entry = test_entry("file_read");
        assert!(entry.inherit_to_subagent.unwrap_or(true));
    }

    #[test]
    fn tools_can_disable_subagent_inheritance() {
        let entry = test_entry("run_subagent").with_subagent_inheritance(false);
        assert_eq!(entry.inherit_to_subagent, Some(false));
    }

    #[test]
    fn registry_reports_only_registered_inheritable_tools() {
        let registry = ToolRegistry::new();
        registry.register(test_entry("file_read"));
        registry.register(test_entry("run_subagent").with_subagent_inheritance(false));

        assert!(registry.is_inheritable_to_subagent("file_read"));
        assert!(!registry.is_inheritable_to_subagent("run_subagent"));
        assert!(!registry.is_inheritable_to_subagent("missing"));
    }
}

#[cfg(test)]
mod invoke_panic_tests {
    use super::{ToolEntry, ToolHandler, ToolRegistry};
    use std::sync::Arc;

    #[test]
    fn handler_panic_becomes_tool_error() {
        let registry = ToolRegistry::new();
        let handler: ToolHandler = Arc::new(|_ctx, _args| panic!("boom inside handler"));
        registry.register(ToolEntry::new(
            "panicking_tool",
            "test",
            "low",
            false,
            "doc",
            handler,
        ));

        let err = registry
            .invoke(&crate::tools::context::ToolContext::local_default(),"panicking_tool", serde_json::json!({}))
            .expect_err("panic must surface as an error, not unwind");
        let text = err.to_string();
        assert!(text.contains("panicking_tool"), "{text}");
        assert!(text.contains("boom inside handler"), "{text}");
    }

    #[test]
    fn registry_stays_usable_after_handler_panic() {
        let registry = ToolRegistry::new();
        let panicking: ToolHandler = Arc::new(|_ctx, _args| panic!("boom"));
        let healthy: ToolHandler = Arc::new(|_ctx, _args| Ok("ok".to_string()));
        registry.register(ToolEntry::new(
            "panicking_tool",
            "test",
            "low",
            false,
            "doc",
            panicking,
        ));
        registry.register(ToolEntry::new(
            "healthy_tool",
            "test",
            "low",
            false,
            "doc",
            healthy,
        ));

        assert!(registry
            .invoke(&crate::tools::context::ToolContext::local_default(),"panicking_tool", serde_json::json!({}))
            .is_err());
        assert_eq!(
            registry
                .invoke(&crate::tools::context::ToolContext::local_default(),"healthy_tool", serde_json::json!({}))
                .expect("healthy tool"),
            "ok"
        );
    }
}

#[cfg(test)]
mod envelope_validation_tests {
    use super::validate_envelope_tool_batch;
    use super::ToolRegistry;
    use crate::models::ToolCall;
    use std::sync::Arc;

    fn reg() -> ToolRegistry {
        let r = ToolRegistry::new();
        let store = Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&r, store);
        r
    }

    fn tc(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: "{}".into(),
            status: "pending".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            resolved_arguments: None,
            display_summary: None,
        }
    }

    #[test]
    fn batch_sidecar_then_terminal_ok() {
        let tools = reg();
        let batch = vec![tc("a", "task_board_patch"), tc("b", "terminal")];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_ok());
    }

    #[test]
    fn batch_single_task_board_ok() {
        let tools = reg();
        let batch = vec![tc("a", "task_board_patch")];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_ok());
    }

    #[test]
    fn batch_rejects_non_sidecar_prefix() {
        let tools = reg();
        let batch = vec![tc("a", "terminal"), tc("b", "file_read")];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_err());
    }

    #[test]
    fn batch_all_sidecars_ok() {
        let tools = reg();
        let batch = vec![tc("a", "task_board_patch"), tc("b", "task_board_replace")];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_ok());
    }

    #[test]
    fn batch_allows_sidecar_calls_around_single_primary() {
        let tools = reg();
        let batch = vec![
            tc("a", "task_board_patch"),
            tc("b", "terminal"),
            tc("c", "task_board_replace"),
        ];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_ok());
    }

    #[test]
    fn batch_rejects_more_than_one_primary_tool() {
        let tools = reg();
        let batch = vec![
            tc("a", "terminal"),
            tc("b", "file_read"),
            tc("c", "task_board_patch"),
        ];
        assert!(validate_envelope_tool_batch(&tools, &batch).is_err());
    }
}

#[cfg(test)]
mod connector_registry_tests {
    // 测试代码在宿主临时目录造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    fn connector_entry() -> ToolEntry {
        let clients: std::collections::HashMap<&'static str, &'static str> =
            [("alice", "client-a"), ("bob", "client-b")]
                .into_iter()
                .collect();
        let handler: ToolHandler = Arc::new(move |ctx, _| {
            let uid = crate::tools::context::current_tool_context()
                .map(|tc| tc.session_user_id().to_string())
                .unwrap_or_else(|| ctx.user_id().to_string());
            Ok(clients.get(uid.as_str()).copied().unwrap_or("missing").to_string())
        });
        ToolEntry::new(
            "mcp__getnote__search_notes",
            "connector:getnote:mcp:getnote:search_notes",
            "low",
            false,
            "search notes",
            handler,
        )
        .with_plugin_id("connector:getnote")
    }

    #[test]
    fn two_users_sharing_connector_tool_keep_owner_and_route_by_session_user() {
        let dir = tempfile::tempdir().unwrap();
        let tools = ToolRegistry::new();
        tools.register_connector_tool(connector_entry(), "alice");
        tools.register_connector_tool(connector_entry(), "bob");

        let name = "mcp__getnote__search_notes".to_string();
        assert_eq!(tools.connector_tool_names_for("alice"), vec![name.clone()]);
        assert_eq!(tools.connector_tool_names_for("bob"), vec![name.clone()]);
        assert_eq!(
            tools.connector_tool_names_for_connector("alice", "getnote"),
            vec![name.clone()]
        );
        assert_eq!(
            tools.connector_tool_names_for_connector("bob", "getnote"),
            vec![name.clone()]
        );
        assert_eq!(tools.tool_names_by_plugin("connector:getnote"), vec![name.clone()]);

        let session_a =
            crate::env::SessionEnv::open_roots("alice", dir.path(), dir.path(), dir.path())
                .unwrap();
        let session_b =
            crate::env::SessionEnv::open_roots("bob", dir.path(), dir.path(), dir.path())
                .unwrap();
        let ctx_a = crate::tools::context::ToolContext::new(
            "conv-a",
            "alice",
            session_a,
            dir.path(),
        );
        let ctx_b =
            crate::tools::context::ToolContext::new("conv-b", "bob", session_b, dir.path());
        assert_eq!(
            tools.invoke(&ctx_a, &name, serde_json::json!({})).unwrap(),
            "client-a"
        );
        assert_eq!(
            tools.invoke(&ctx_b, &name, serde_json::json!({})).unwrap(),
            "client-b"
        );

        // B 禁用只移除 B 的归属，A 仍可见且可调用。
        assert_eq!(tools.unregister_connector_by_user("bob", "getnote"), 1);
        assert!(tools.connector_tool_names_for("bob").is_empty());
        assert_eq!(tools.connector_tool_names_for("alice"), vec![name.clone()]);
        assert_eq!(
            tools.connector_tool_names_for_connector("bob", "getnote"),
            Vec::<String>::new()
        );
        assert_eq!(
            tools.invoke(&ctx_a, &name, serde_json::json!({})).unwrap(),
            "client-a"
        );

        // A 禁用后条目才真正移除。
        assert_eq!(tools.unregister_connector_by_user("alice", "getnote"), 1);
        assert!(tools.connector_tool_names_for("alice").is_empty());
        assert!(tools.get_def(&name).is_none());
    }
}

#[cfg(test)]
mod deferred_tool_tests {
    use super::context::ToolContext;
    use super::{ToolEntry, ToolHandler, ToolRegistry};
    use std::collections::HashSet;
    use std::sync::Arc;

    fn deferred_entry(name: &str, plugin_id: &str) -> ToolEntry {
        let owned = name.to_string();
        let handler: ToolHandler = Arc::new(move |_ctx, _args| Ok(format!("ok:{owned}")));
        ToolEntry::new(
            name,
            format!("plugin:{plugin_id}:mcp:srv:{name}"),
            "low",
            false,
            "doc",
            handler,
        )
        .with_plugin_id(plugin_id)
        .with_schema(serde_json::json!({"type": "object", "properties": {}}))
        .with_description("deferred mock")
    }

    fn ctx(user: &str, allowed: &[&str], instance: Option<&str>) -> ToolContext {
        ToolContext::local_default()
            .with_conversation("conv-x")
            .with_session_user(user)
            .with_allowed_tools(allowed.iter().map(|s| s.to_string()).collect())
            .with_agent_instance_id(instance.map(str::to_string))
    }

    #[test]
    fn deferred_tools_hidden_until_loaded_and_alias_does_not_shadow_real_tool() {
        let reg = ToolRegistry::new();
        super::tool_search::register_all(&reg);
        super::defer_execute::register_all(&reg);
        // 真实工具占用别名 `echo`：别名不得覆盖它。
        let real: ToolHandler = Arc::new(|_c, _a| Ok("real".into()));
        reg.register(
            ToolEntry::new("echo", "doc/echo.md", "low", false, "doc", real)
                .with_schema(serde_json::json!({"type": "object", "properties": {}})),
        );
        reg.register_deferred(
            deferred_entry("mcp__srv__echo", "plugin:p"),
            &["echo".to_string(), "mcp.srv.echo".to_string()],
        );
        // 真实 `echo` 占用了裸名：别名不得覆盖它（裸名不指向 deferred）。
        assert!(reg.resolve_deferred_name("echo").is_none());
        assert_eq!(
            reg.resolve_deferred_name("mcp.srv.echo").as_deref(),
            Some("mcp__srv__echo")
        );
        // 真实 `echo` 仍在
        assert_eq!(reg.get_def("echo").map(|d| d.name), Some("echo".to_string()));

        let allow = vec![
            "ToolSearch".to_string(),
            "DeferExecuteTool".to_string(),
            "mcp__srv__echo".to_string(),
        ];
        let hidden = reg.filter_visible_tool_names(&allow, &HashSet::new());
        assert!(!hidden.contains(&"mcp__srv__echo".to_string()));
        assert!(!reg.openai_tools(&hidden).iter().any(|t| {
            t["function"]["name"] == "mcp__srv__echo"
        }));

        let key = ToolRegistry::session_loaded_key("conv-x", Some("inst"));
        reg.mark_loaded(&key, &["mcp__srv__echo".to_string()]);
        let visible = reg.filter_visible_tool_names(&allow, &reg.loaded_for(&key));
        assert!(visible.contains(&"mcp__srv__echo".to_string()));
        assert!(reg.openai_tools(&visible).iter().any(|t| {
            t["function"]["name"] == "mcp__srv__echo"
        }));
    }

    #[test]
    fn unregister_mcp_by_plugin_cleans_deferred_alias_and_loaded() {
        let reg = ToolRegistry::new();
        reg.register_deferred(
            deferred_entry("mcp__srv__echo", "plugin:p"),
            &["mcp.srv.echo".to_string(), "echo".to_string()],
        );
        let key = ToolRegistry::session_loaded_key("conv-c", Some("i"));
        reg.mark_loaded(&key, &["mcp__srv__echo".to_string()]);
        assert_eq!(reg.unregister_mcp_by_plugin("plugin:p"), 1);
        assert!(!reg.is_deferred("mcp__srv__echo"));
        assert!(reg.resolve_deferred_name("mcp.srv.echo").is_none());
        assert!(reg.resolve_deferred_name("echo").is_none());
        assert!(reg.loaded_for(&key).is_empty());
        // 重新注册（重连）后必须重新加载
        reg.register_deferred(deferred_entry("mcp__srv__echo", "plugin:p"), &[]);
        assert!(!reg.filter_visible_tool_names(
            &["mcp__srv__echo".to_string()],
            &reg.loaded_for(&key)
        ).contains(&"mcp__srv__echo".to_string()));
    }

    #[test]
    fn connector_deferred_tools_are_isolated_per_user() {
        let reg = ToolRegistry::new();
        super::tool_search::register_all(&reg);
        let name = "mcp__getnote__echo";
        reg.register_connector_tool_deferred(
            deferred_entry(name, "connector:getnote"),
            "alice",
            &["echo".to_string()],
        );
        assert_eq!(reg.connector_tool_names_for("alice"), vec![name.to_string()]);
        assert!(reg.connector_tool_names_for("bob").is_empty());

        // bob 不能通过 ToolSearch 加载 alice 的连接器工具
        let bob = ctx("bob", &["ToolSearch", name], Some("i-bob"));
        let out = reg
            .invoke(&bob, super::tool_search::TOOL_SEARCH_NAME, serde_json::json!({"tool_names": [name]}))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["loaded"], serde_json::json!([]));

        let alice = ctx("alice", &["ToolSearch", name], Some("i-alice"));
        let out = reg
            .invoke(&alice, super::tool_search::TOOL_SEARCH_NAME, serde_json::json!({"tool_names": ["echo"]}))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["loaded"], serde_json::json!([name]));

        // 清理后 loaded 引用一并移除
        assert_eq!(reg.unregister_connector_by_user("alice", "getnote"), 1);
        let key = ToolRegistry::session_loaded_key("conv-x", Some("i-alice"));
        assert!(reg.loaded_for(&key).is_empty());
    }

    #[test]
    fn clear_loaded_for_conversation_drops_all_instances() {
        let reg = ToolRegistry::new();
        reg.register_deferred(deferred_entry("mcp__srv__echo", "plugin:p"), &[]);
        let k1 = ToolRegistry::session_loaded_key("conv-1", Some("a"));
        let k2 = ToolRegistry::session_loaded_key("conv-1", Some("b"));
        let k3 = ToolRegistry::session_loaded_key("conv-10", Some("a"));
        reg.mark_loaded(&k1, &["mcp__srv__echo".to_string()]);
        reg.mark_loaded(&k2, &["mcp__srv__echo".to_string()]);
        reg.mark_loaded(&k3, &["mcp__srv__echo".to_string()]);
        reg.clear_loaded_for_conversation("conv-1");
        assert!(reg.loaded_for(&k1).is_empty());
        assert!(reg.loaded_for(&k2).is_empty());
        assert!(reg.loaded_for(&k3).contains("mcp__srv__echo"));
    }

    fn deferred_entry_for_server(
        name: &str,
        plugin_id: &str,
        server: &str,
        tool: &str,
    ) -> ToolEntry {
        let owned = name.to_string();
        let handler: ToolHandler = Arc::new(move |_ctx, _args| Ok(format!("ok:{owned}")));
        ToolEntry::new(
            name,
            format!("plugin:{plugin_id}:mcp:{server}:{tool}"),
            "low",
            false,
            "doc",
            handler,
        )
        .with_plugin_id(plugin_id.to_string())
    }

    #[test]
    fn unregister_mcp_server_only_removes_target_server_and_cleans_loaded() {
        let reg = ToolRegistry::new();
        reg.register_deferred(
            deferred_entry_for_server("mcp__srv-a__one", "p", "srv-a", "one"),
            &["mcp.srv-a.one".to_string()],
        );
        reg.register_deferred(
            deferred_entry_for_server("mcp__srv-b__two", "p", "srv-b", "two"),
            &[],
        );
        reg.register_deferred(
            deferred_entry_for_server("mcp__srv-a__three", "other", "srv-a", "three"),
            &[],
        );
        let key = ToolRegistry::session_loaded_key("conv-s", Some("i"));
        reg.mark_loaded(
            &key,
            &[
                "mcp__srv-a__one".to_string(),
                "mcp__srv-b__two".to_string(),
            ],
        );

        assert_eq!(reg.unregister_mcp_server("p", "srv-a"), 1);
        assert!(!reg.is_registered("mcp__srv-a__one"));
        assert!(!reg.is_deferred("mcp__srv-a__one"));
        assert!(reg.resolve_deferred_name("mcp.srv-a.one").is_none());
        assert!(!reg.loaded_for(&key).contains("mcp__srv-a__one"));
        // 其他 server 与其他插件不受影响。
        assert!(reg.is_registered("mcp__srv-b__two"));
        assert!(reg.loaded_for(&key).contains("mcp__srv-b__two"));
        assert!(reg.is_registered("mcp__srv-a__three"));
    }

    #[test]
    fn unregister_mcp_by_plugin_removes_refresh_hooks_for_plugin_only() {
        let reg = ToolRegistry::new();
        let noop: super::McpRefreshHook = Arc::new(|_reg| {});
        reg.set_mcp_refresh_hook("plugin:p:srv-a", noop.clone());
        reg.set_mcp_refresh_hook("plugin:p:srv-b", noop.clone());
        reg.set_mcp_refresh_hook("plugin:q:srv-a", noop.clone());
        reg.set_mcp_refresh_hook("connector:u1:c:srv", noop.clone());
        assert_eq!(reg.mcp_refresh_hook_keys().len(), 4);

        reg.unregister_mcp_by_plugin("p");
        assert_eq!(
            reg.mcp_refresh_hook_keys(),
            vec![
                "connector:u1:c:srv".to_string(),
                "plugin:q:srv-a".to_string()
            ]
        );

        reg.remove_mcp_refresh_hook("plugin:q:srv-a");
        assert_eq!(
            reg.mcp_refresh_hook_keys(),
            vec!["connector:u1:c:srv".to_string()]
        );
    }

    /// 旧裸名 / 旧 wire 名经 deferred alias 兼容查找、调用与 meta 解析；
    /// 真实注册名永远优先。
    #[test]
    fn legacy_mcp_aliases_resolve_in_lookup_invoke_and_meta() {
        let reg = ToolRegistry::new();
        let handler: ToolHandler = Arc::new(|_ctx, _args| Ok("from-deferred".to_string()));
        let entry = ToolEntry::new(
            "mcp__srv__echo",
            "plugin:p:mcp:srv:echo",
            "high",
            true,
            "doc",
            handler,
        )
        .with_plugin_id("p")
        .with_schema(serde_json::json!({"type": "object", "properties": {}}))
        .with_description("echo")
        .with_force_approval(true);
        reg.register_deferred(
            entry,
            &[
                "mcp_echo".to_string(),
                "mcp.srv.echo".to_string(),
                "mcp_srv_echo".to_string(),
            ],
        );

        for alias in ["mcp_echo", "mcp.srv.echo", "mcp_srv_echo", "mcp__srv__echo"] {
            assert_eq!(
                reg.get_def(alias).map(|d| d.name),
                Some("mcp__srv__echo".to_string()),
                "get_def({alias})"
            );
            assert_eq!(reg.tool_risk_level(alias).as_deref(), Some("high"));
            assert!(reg.tool_requires_approval(alias), "requires({alias})");
            assert!(reg.tool_forces_approval(alias), "forces({alias})");
            assert_eq!(reg.plugin_id_of(alias).as_deref(), Some("p"));
            assert!(reg.is_inheritable_to_subagent(alias));
            let meta = reg.mcp_tool_meta(alias).expect("meta");
            assert_eq!(meta.plugin_id, "p");
            assert_eq!(meta.server, "srv");
            assert_eq!(meta.tool, "echo");
            let c = ctx("alice", &[alias], Some("i"));
            assert_eq!(
                reg.invoke(&c, alias, serde_json::json!({})).unwrap(),
                "from-deferred",
                "invoke({alias})"
            );
        }
        // 未知名保持原样报错。
        assert!(reg.get_def("nope").is_none());
        assert!(reg.invoke(&ctx("alice", &["nope"], Some("i")), "nope", serde_json::json!({}))
            .is_err());

        // 真实工具名优先于同名 alias：注册后按真实条目解析与调用。
        let real_handler: ToolHandler = Arc::new(|_ctx, _args| Ok("from-real".to_string()));
        reg.register(
            ToolEntry::new("mcp_echo", "doc/real.md", "low", false, "doc", real_handler)
                .with_plugin_id("real-plugin"),
        );
        assert_eq!(
            reg.get_def("mcp_echo").map(|d| d.name),
            Some("mcp_echo".to_string())
        );
        assert_eq!(reg.plugin_id_of("mcp_echo").as_deref(), Some("real-plugin"));
        assert_eq!(reg.tool_risk_level("mcp_echo").as_deref(), Some("low"));
        assert!(!reg.tool_requires_approval("mcp_echo"));
        assert!(!reg.tool_forces_approval("mcp_echo"));
        assert!(reg.mcp_tool_meta("mcp_echo").is_none());
        assert_eq!(
            reg.invoke(
                &ctx("alice", &["mcp_echo"], Some("i")),
                "mcp_echo",
                serde_json::json!({})
            )
            .unwrap(),
            "from-real"
        );
        // 其他 alias 仍指向规范 deferred 条目。
        assert_eq!(
            reg.get_def("mcp.srv.echo").map(|d| d.name),
            Some("mcp__srv__echo".to_string())
        );
        assert!(reg.resolve_deferred_name("mcp_echo").is_none());
        assert_eq!(
            reg.resolve_deferred_name("mcp.srv.echo").as_deref(),
            Some("mcp__srv__echo")
        );
    }
}

#[cfg(test)]
mod skill_allowed_tools_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bash_pattern_matches_only_declared_prefix() {
        let entries = vec!["Bash(browser-use:*)".to_string()];
        assert!(tool_call_allowed_by_entries(
            &entries,
            "terminal",
            &json!({"command": "browser-use: navigate https://example.com"})
        ));
        assert!(tool_call_allowed_by_entries(
            &entries,
            "terminal",
            &json!({"cmd": "browser-use:open"})
        ));
        assert!(!tool_call_allowed_by_entries(
            &entries,
            "terminal",
            &json!({"command": "rm -rf /"})
        ));
        assert!(!tool_call_allowed_by_entries(
            &entries,
            "terminal",
            &json!({"command": "ls"})
        ));
    }

    #[test]
    fn bash_star_and_plain_terminal_allow_any_command() {
        for entries in [
            vec!["Bash(*)".to_string()],
            vec!["Bash".to_string()],
            vec!["terminal".to_string()],
            vec!["terminal(*)".to_string()],
        ] {
            assert!(tool_call_allowed_by_entries(
                &entries,
                "terminal",
                &json!({"command": "anything"})
            ));
        }
        // 空列表 = 未配置白名单。
        assert!(tool_call_allowed_by_entries(&[], "terminal", &json!({"command": "x"})));
        // 精确命令匹配。
        let exact = vec!["Bash(git status)".to_string()];
        assert!(tool_call_allowed_by_entries(
            &exact,
            "terminal",
            &json!({"command": "git status"})
        ));
        assert!(!tool_call_allowed_by_entries(
            &exact,
            "terminal",
            &json!({"command": "git status --short"})
        ));
    }

    #[test]
    fn skill_aliases_map_and_match_allow_entries() {
        assert_eq!(parse_skill_tool_entry("Read"), ("file_read".into(), None));
        assert_eq!(parse_skill_tool_entry("Write"), ("file_write".into(), None));
        assert_eq!(parse_skill_tool_entry("Edit"), ("file_edit".into(), None));
        assert_eq!(parse_skill_tool_entry("Glob"), ("file_glob".into(), None));
        assert_eq!(parse_skill_tool_entry("Grep"), ("file_grep".into(), None));
        assert_eq!(parse_skill_tool_entry("LS"), ("file_list".into(), None));
        assert_eq!(parse_skill_tool_entry("List"), ("file_list".into(), None));
        assert_eq!(parse_skill_tool_entry("Task"), ("run_subagent".into(), None));
        assert_eq!(
            parse_skill_tool_entry("Bash(browser-use:*)"),
            ("terminal".into(), Some("browser-use:*".into()))
        );
        assert_eq!(
            parse_skill_tool_entry("terminal(browser-use:*)"),
            ("terminal".into(), Some("browser-use:*".into()))
        );

        let entries = vec!["Read".to_string()];
        assert!(tool_call_allowed_by_entries(&entries, "file_read", &json!({})));
        assert!(!tool_call_allowed_by_entries(&entries, "file_write", &json!({})));
        // Bash(pattern) 仍让 terminal 工具可见，但调用期按命令校验。
        let bash = vec!["Bash(browser-use:*)".to_string()];
        assert!(registry_tool_in_allow_list(&bash, "terminal"));
        assert!(!tool_call_allowed_by_entries(
            &bash,
            "terminal",
            &json!({"command": "echo hi"})
        ));
    }

    #[test]
    fn map_skill_tool_entries_maps_aliases_and_keeps_patterns() {
        let mapped = map_skill_tool_entries(&[
            "Read".to_string(),
            "Bash(browser-use:*)".to_string(),
            "terminal".to_string(),
            "Read".to_string(),
        ]);
        assert_eq!(
            mapped,
            vec![
                "file_read".to_string(),
                "terminal(browser-use:*)".to_string(),
                "terminal".to_string()
            ]
        );
    }

    #[test]
    fn narrow_tools_by_skill_entries_only_narrows_policy() {
        let policy = vec![
            "terminal".to_string(),
            "file_read".to_string(),
            "file_write".to_string(),
        ];
        let skill = vec!["Read".to_string(), "Bash(browser-use:*)".to_string()];
        let narrowed = narrow_tools_by_skill_entries(&policy, &skill);
        assert_eq!(
            narrowed,
            vec!["terminal(browser-use:*)".to_string(), "file_read".to_string()]
        );
        assert!(!narrowed.contains(&"file_write".to_string()));
        assert!(!narrowed.contains(&"terminal".to_string()));

        // 技能没声明工具：不改 policy。
        assert_eq!(narrow_tools_by_skill_entries(&policy, &[]), policy);
        // 技能声明了 policy 之外的工具：不扩权。
        let extra = vec!["Grep".to_string()];
        assert!(narrow_tools_by_skill_entries(&policy, &extra).is_empty());
        // 技能给 Bash(*)：policy 的 terminal 保留为裸名。
        let star = vec!["Bash(*)".to_string()];
        let out = narrow_tools_by_skill_entries(&policy, &star);
        assert_eq!(out, vec!["terminal".to_string()]);
    }

    #[test]
    fn strip_unrestricted_terminal_allow_removes_bare_terminal() {
        let mut names = vec![
            "terminal".to_string(),
            "terminal(browser-use:*)".to_string(),
            "file_read".to_string(),
        ];
        strip_unrestricted_terminal_allow(&mut names);
        assert_eq!(
            names,
            vec!["terminal(browser-use:*)".to_string(), "file_read".to_string()]
        );

        let mut unrestricted = vec!["terminal".to_string(), "file_read".to_string()];
        strip_unrestricted_terminal_allow(&mut unrestricted);
        assert_eq!(
            unrestricted,
            vec!["terminal".to_string(), "file_read".to_string()]
        );
    }

    #[test]
    fn skill_allowed_tool_entries_filters_skill_meta_and_unknown() {
        let mut available = std::collections::HashSet::new();
        available.insert("terminal".to_string());
        available.insert("file_read".to_string());
        let entries = skill_allowed_tool_entries(
            &[
                "skill_import".to_string(),
                "skill_read".to_string(),
                "Read".to_string(),
                "Bash(git:*)".to_string(),
                "NotARealTool".to_string(),
            ],
            &available,
        );
        assert_eq!(
            entries,
            vec!["Read".to_string(), "Bash(git:*)".to_string()]
        );
    }
}
