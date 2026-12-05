//! Computer-use **tool handlers** registered with [`crate::tools::ToolRegistry`].
//!
//! Sibling modules (`actions`, `screen`, [`crate::agents::computer::ComputerState`], etc.) live in the parent [`crate::agents::computer`] package.

mod app_access_container;
pub mod args_util;
pub mod method_route;
#[cfg(test)]
pub(crate) mod test_env;
pub(crate) mod tool_app_access;
mod tool_clipboard;
mod tool_hotkey;
pub(crate) mod tool_input;
mod tool_keyboard;
pub(crate) mod tool_modified_click;
pub(crate) mod tool_mouse;
pub(crate) mod tool_use_screen;
mod tool_wait;

pub use tool_app_access::{
    app_access_host_pass_summary, parse_app_access_host_outcome, AppAccessHostOutcome,
};
pub use tool_clipboard::{clipboard_host_verify_kind, ClipboardHostVerifyKind};

use crate::agents::computer::ComputerState;
use crate::platform::run_synthetic_input;
use crate::tools::tool_doc::load_tools_from_schema_yaml;
use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
pub(crate) use method_route::{InputBackend, ModifiedClickBackend, MouseBackend};
use std::collections::HashMap;
use std::sync::Arc;
use tool_input::InputTool;

/// Run synthetic input on the platform main thread when required.
///
/// **只有宿主桌面需要这一跳**：`enigo` 走 Carbon Text Input Source，必须在 AppKit
/// 主线程上跑。容器 / 远程沙箱的键鼠是 `SandboxControl`，走 `env.exec`（`xdotool`），
/// 从任意线程都行——而服务端进程没有 AppKit 主循环，跳一下就会永远等不到主队列
/// drain。所以这一跳**带超时**：主线程不跑就返回错误，而不是把整个回合挂死。
fn run_desktop_tool<R, F>(conversation_id: &str, f: F) -> anyhow::Result<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let desktop_from_env =
        crate::agents::computer::control::sandbox_env_for(conversation_id).is_some();
    if !desktop_tool_needs_main_thread_hop(desktop_from_env) {
        return Ok(f());
    }
    // 宿主桌面前先过准入：headless 等沙箱档位在这里就该被拒。
    // 先跳主线程再判的话，连"拒绝"都要先卡在 AppKit 上（服务端进程没有主循环）。
    // 拒绝时照常执行闭包，让 `control_for_conversation` 给出真正的那条错误。
    if crate::env::ensure_host_execution_allowed(conversation_id, "键鼠桌面操作").is_err() {
        return Ok(f());
    }
    run_synthetic_input(f).map_err(|err| {
        anyhow::anyhow!("键鼠操作需要 macOS 主线程，但主线程没有运行提交的任务：{err}")
    })
}

/// `run_desktop_tool` 的判据本体，单独拎出来便于用例断言：
/// 桌面由执行环境提供时，**不需要**主线程跳转。
fn desktop_tool_needs_main_thread_hop(desktop_from_env: bool) -> bool {
    !desktop_from_env
}

/// Extract the authoritative `_conversation_id` from tool arguments injected by `chat_service`.
fn conversation_id_from_args(args: &serde_json::Value) -> Option<&str> {
    args.as_object()
        .and_then(|m| m.get("_conversation_id"))
        .and_then(|v| v.as_str())
}

/// 把 desktop 工具共有的 `action` 字段注入一份 schema。
///
/// **只管结构**（`type: string` + 进 `required`），这里不放任何提示词。
/// 这个字段该写什么、用哪种语言、给谁看，权威在
/// `prompts/communication.md` → `## Tool call shape`。
pub fn inject_action_field(schema: &mut serde_json::Value) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    let props = obj
        .entry("properties")
        .or_insert_with(|| serde_json::json!({}));
    if !props.is_object() {
        *props = serde_json::json!({});
    }
    if let Some(props) = props.as_object_mut() {
        props.insert(
            "action".into(),
            serde_json::json!({
                "type": "string",
                "description": "What this call is for, one clause, in the user's language. Shown as the card title and used as verify's anchor."
            }),
        );
    }
    let required = obj
        .entry("required")
        .or_insert_with(|| serde_json::json!([]));
    if !required.is_array() {
        *required = serde_json::json!([]);
    }
    if let Some(required) = required.as_array_mut() {
        if !required.iter().any(|v| v == "action") {
            required.push(serde_json::json!("action"));
        }
    }
}

/// 一份 schema YAML 解析出的两样东西：参数结构 + 一句话用途。
///
/// 两者写在同一份文件里（一个工具的定义应该在一处），但去向不同：
/// `parameters` 进 `function.parameters`，`descriptions` 进 `function.description`。
pub struct DesktopToolSet {
    pub parameters: HashMap<String, serde_json::Value>,
    pub descriptions: HashMap<String, String>,
}

/// 加载 desktop 工具定义：YAML 里不写 `action`，由这里统一注入结构。
pub fn load_desktop_tool_set(yaml: &str) -> anyhow::Result<DesktopToolSet> {
    let mut parameters = HashMap::new();
    let mut descriptions = HashMap::new();
    for (name, mut schema) in load_tools_from_schema_yaml(yaml)? {
        // `description` 是工具的一句话用途（进 native `function.description`），
        // 不是 JSON Schema 的字段说明，不能留在 `parameters` 里。
        if let Some(obj) = schema.as_object_mut() {
            if let Some(d) = obj
                .remove("description")
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let d = d.trim().to_string();
                if !d.is_empty() {
                    descriptions.insert(name.clone(), d);
                }
            }
        }
        inject_action_field(&mut schema);
        parameters.insert(name, schema);
    }
    Ok(DesktopToolSet {
        parameters,
        descriptions,
    })
}

/// 只要参数结构时的便捷入口。
pub fn load_desktop_schemas(yaml: &str) -> anyhow::Result<HashMap<String, serde_json::Value>> {
    load_desktop_tool_set(yaml).map(|s| s.parameters)
}

/// Register all computer-use tools.
pub fn register_all(reg: &ToolRegistry, state: Arc<ComputerState>) {
    // ── mouse (flat tools) ────────────────────────────────────────────────
    {
        const MOUSE_DOC_SOURCE: &str = "agents/computer/tools/prompts/mouse.md";
        const MOUSE_SCHEMA_YAML: &str = include_str!("prompts/mouse.schema.yaml");
        let mouse_tools =
            load_desktop_tool_set(MOUSE_SCHEMA_YAML).expect("mouse.schema.yaml must be valid");
        let mouse_schemas = mouse_tools.parameters;
        let mouse_descriptions = mouse_tools.descriptions;

        let doc = include_str!("prompts/mouse.md").trim().to_string();
        let mouse_handlers: &[(&str, Option<(MouseBackend, &str)>)] = &[
            ("mouse_click_at", Some((MouseBackend::At, "click"))),
            (
                "mouse_double_click_at",
                Some((MouseBackend::At, "double_click")),
            ),
            (
                "mouse_right_click_at",
                Some((MouseBackend::At, "right_click")),
            ),
            ("move_to", Some((MouseBackend::At, "hover"))),
            // `target_desc` is optional here, but the sync handler cannot ground
            // and cannot move the pointer — so this must go through the async
            // dispatch path even when the caller omits a target.
            (
                "mouse_scroll_current",
                Some((MouseBackend::At, "scroll_current")),
            ),
            (
                "mouse_drag_from_to_at",
                Some((MouseBackend::At, "drag_from_to")),
            ),
            ("mouse_down", Some((MouseBackend::At, "mouse_down"))),
            ("mouse_up", Some((MouseBackend::At, "mouse_up"))),
        ];

        for (name, backend_method) in mouse_handlers {
            let ms = state.clone();
            let prompt = doc.clone();
            let tool_name = name.to_string();
            let backend_method = *backend_method;

            let err_name = tool_name.clone();
            let handler: ToolHandler = Arc::new(move |_ctx, args| {
                let cid = conversation_id_from_args(&args)
                    .unwrap_or_default()
                    .to_string();

                if let Some((_backend, _method)) = backend_method {
                    // These run on the chat runtime async path: they accept a
                    // `description` and may have to ground first, and grounding
                    // needs the agent's provider — which this closure does not
                    // carry. See dispatch/mouse.rs.
                    let _ = (&ms, &cid);
                    Err(anyhow::anyhow!(
                        "{} is executed by the chat runtime async path, not synchronous invoke",
                        err_name
                    ))
                } else {
                    // Unreachable in practice: every mouse name carries a
                    // `backend_method`, so this branch never runs. Kept as a
                    // fallback. Note that scrolling takes `notches_x` /
                    // `notches_y` — wheel notches, not pixel deltas.
                    let control = crate::agents::computer::control::control_for_conversation(
                        &ms.control,
                        &cid,
                    )?;
                    run_desktop_tool(&cid, move || tool_mouse::scroll_current(&control, &args))?
                }
            });

            let schema = mouse_schemas
                .get(*name)
                .cloned()
                .unwrap_or_else(|| panic!("mouse.schema.yaml missing entry for {name}"));

            reg.register(
                ToolEntry::new(tool_name, MOUSE_DOC_SOURCE, "low", false, prompt, handler)
                    .with_schema(schema)
                    .with_description(mouse_descriptions.get(*name).cloned().unwrap_or_default())
                    .with_subagent_inheritance(false),
            );
        }
    }

    // ── hotkey ───────────────────────────────────────────────────────────
    {
        const HOTKEY_DOC_SOURCE: &str = "agents/computer/tools/prompts/hotkey.md";
        let hotkey_state = state.clone();
        let doc = include_str!("prompts/hotkey.md").trim();
        reg.register(
            ToolEntry::new(
                "hotkey",
                HOTKEY_DOC_SOURCE,
                "low",
                false,
                doc,
                Arc::new(move |ctx, args| {
                    let hotkey_state = hotkey_state.clone();
                    let cid = ctx.conversation_id().to_string();
                    // 闭包里要用会话 id 选控制后端；外层那份留给「要不要跳主线程」。
                    let tool_cid = cid.clone();
                    run_desktop_tool(&cid, move || {
                        let control = crate::agents::computer::control::control_for_conversation(
                            &hotkey_state.control,
                            &tool_cid,
                        )?;
                        let tool = tool_hotkey::HotkeyTool::new(control);
                        tool.execute("hotkey", &args)
                    })?
                }),
            )
            .with_description("Press a key combination such as Cmd+S or Ctrl+Shift+T.")
            .with_subagent_inheritance(false),
        );
    }

    // ── input (flat tools) ─────────────────────────────────────────────
    {
        const INPUT_DOC_SOURCE: &str = "agents/computer/tools/prompts/input.md";
        const INPUT_SCHEMA_YAML: &str = include_str!("prompts/input.schema.yaml");
        let input_tools =
            load_desktop_tool_set(INPUT_SCHEMA_YAML).expect("input.schema.yaml must be valid");
        let input_schemas = input_tools.parameters;
        let input_descriptions = input_tools.descriptions;

        let doc = include_str!("prompts/input.md").trim().to_string();
        let input_handlers: &[(&str, InputBackend)] = &[
            ("input_at", InputBackend::At),
            ("input_focused", InputBackend::Focused),
        ];

        for (name, backend) in input_handlers {
            let st = state.clone();
            let prompt = doc.clone();
            let tool_name = name.to_string();
            let backend = *backend;
            let schema = input_schemas
                .get(*name)
                .cloned()
                .unwrap_or_else(|| panic!("input.schema.yaml missing entry for {name}"));

            let err_name = tool_name.clone();
            let handler: ToolHandler = Arc::new(move |_ctx, args| {
                let cid = conversation_id_from_args(&args)
                    .unwrap_or_default()
                    .to_string();
                match backend {
                    // input_at takes {target_desc, bbox} and grounds first, which
                    // needs the agent's provider — see dispatch/input.rs.
                    InputBackend::At => {
                        let _ = (&st, &cid);
                        Err(anyhow::anyhow!(
                            "{} is executed by the chat runtime async path, not synchronous invoke",
                            err_name
                        ))
                    }
                    InputBackend::Focused => {
                        let vision = st.vision_state_for_conversation(&cid);
                        let control = crate::agents::computer::control::control_for_conversation(
                            &st.control,
                            &cid,
                        )?;
                        let tool = InputTool::new(control, vision);
                        run_desktop_tool(&cid, move || tool.execute_with(backend, &args))?
                    }
                }
            });

            reg.register(
                ToolEntry::new(tool_name, INPUT_DOC_SOURCE, "low", false, prompt, handler)
                    .with_schema(schema)
                    .with_description(input_descriptions.get(*name).cloned().unwrap_or_default())
                    .with_subagent_inheritance(false),
            );
        }
    }

    // ── keyboard (flat tools: PRESS / KEY_DOWN / KEY_UP / TYPING) ─────────
    {
        const KEYBOARD_DOC_SOURCE: &str = "agents/computer/tools/prompts/keyboard.md";
        const KEYBOARD_SCHEMA_YAML: &str = include_str!("prompts/keyboard.schema.yaml");
        let keyboard_tools = load_desktop_tool_set(KEYBOARD_SCHEMA_YAML)
            .expect("keyboard.schema.yaml must be valid");
        let keyboard_schemas = keyboard_tools.parameters;
        let keyboard_descriptions = keyboard_tools.descriptions;

        let doc = include_str!("prompts/keyboard.md").trim().to_string();
        let keyboard_handlers: &[&str] = &["key_press", "key_down", "key_up", "keyboard_type"];

        for name in keyboard_handlers {
            let st = state.clone();
            let prompt = doc.clone();
            let tool_name = name.to_string();
            let method = name.to_string();

            let handler: ToolHandler = Arc::new(move |ctx, args| {
                let cid = ctx.conversation_id().to_string();
                let control =
                    crate::agents::computer::control::control_for_conversation(&st.control, &cid)?;
                let tool = tool_keyboard::KeyboardTool::new(control);
                let method = method.clone();
                run_desktop_tool(&cid, move || tool.execute(&method, &args))?
            });

            let schema = keyboard_schemas
                .get(*name)
                .cloned()
                .unwrap_or_else(|| panic!("keyboard.schema.yaml missing entry for {name}"));

            reg.register(
                ToolEntry::new(
                    tool_name,
                    KEYBOARD_DOC_SOURCE,
                    "low",
                    false,
                    prompt,
                    handler,
                )
                .with_schema(schema)
                .with_description(
                    keyboard_descriptions
                        .get(*name)
                        .cloned()
                        .unwrap_or_default(),
                )
                .with_subagent_inheritance(false),
            );
        }
    }

    // ── modified_click (flat tools) ─────────────────────────────────────────
    {
        const MODIFIED_CLICK_DOC_SOURCE: &str = "agents/computer/tools/prompts/modified_click.md";
        const MODIFIED_CLICK_SCHEMA_YAML: &str = include_str!("prompts/modified_click.schema.yaml");
        let modified_click_tools = load_desktop_tool_set(MODIFIED_CLICK_SCHEMA_YAML)
            .expect("modified_click.schema.yaml must be valid");
        let modified_click_schemas = modified_click_tools.parameters;
        let modified_click_descriptions = modified_click_tools.descriptions;

        let doc = include_str!("prompts/modified_click.md").trim().to_string();
        let mc_handlers: &[(&str, ModifiedClickBackend, &str)] = &[
            (
                "modified_click_select_at",
                ModifiedClickBackend::At,
                "select",
            ),
            (
                "modified_click_range_select_at",
                ModifiedClickBackend::At,
                "range_select",
            ),
        ];

        for (name, backend, method) in mc_handlers {
            let st = state.clone();
            let prompt = doc.clone();
            let tool_name = name.to_string();
            let backend = *backend;
            let method = method.to_string();

            let err_name = tool_name.clone();
            let handler: ToolHandler = Arc::new(move |_ctx, args| {
                let cid = conversation_id_from_args(&args)
                    .unwrap_or_default()
                    .to_string();
                // positions are {target_desc, bbox} now and each one has to be
                // grounded first — see dispatch/modified_click.rs.
                let _ = (&st, &cid, &method, &backend);
                Err(anyhow::anyhow!(
                    "{} is executed by the chat runtime async path, not synchronous invoke",
                    err_name
                ))
            });

            let schema = modified_click_schemas
                .get(*name)
                .cloned()
                .unwrap_or_else(|| panic!("modified_click.schema.yaml missing entry for {name}"));

            reg.register(
                ToolEntry::new(
                    tool_name,
                    MODIFIED_CLICK_DOC_SOURCE,
                    "low",
                    false,
                    prompt,
                    handler,
                )
                .with_schema(schema)
                .with_description(
                    modified_click_descriptions
                        .get(*name)
                        .cloned()
                        .unwrap_or_default(),
                )
                .with_subagent_inheritance(false),
            );
        }
    }

    // ── wait ─────────────────────────────────────────────────────────────
    {
        const WAIT_DOC_SOURCE: &str = "agents/computer/tools/prompts/wait.md";
        let doc = include_str!("prompts/wait.md").trim();
        reg.register(
            ToolEntry::new(
                "wait",
                WAIT_DOC_SOURCE,
                "low",
                false,
                doc,
                Arc::new(move |_ctx, args| {
                    let tool = tool_wait::WaitTool::new();
                    tool.execute("wait", &args)
                }),
            )
            .with_description("Pause for a moment while the UI settles before the next step.")
            .with_subagent_inheritance(false),
        );
    }

    // ── clipboard (flat tools) ────────────────────────────────────────────
    {
        const CLIPBOARD_DOC_SOURCE: &str = "agents/computer/tools/prompts/clipboard.md";
        const CLIPBOARD_SCHEMA_YAML: &str = include_str!("prompts/clipboard.schema.yaml");
        let clipboard_tools = load_desktop_tool_set(CLIPBOARD_SCHEMA_YAML)
            .expect("clipboard.schema.yaml must be valid");
        let clipboard_schemas = clipboard_tools.parameters;
        let clipboard_descriptions = clipboard_tools.descriptions;

        let doc = include_str!("prompts/clipboard.md").trim().to_string();
        let cb_handlers: &[(&str, &str)] =
            &[("clipboard_read", "read"), ("clipboard_write", "write")];
        let cb_state = state.clone();

        for (name, method) in cb_handlers {
            let prompt = doc.clone();
            let tool_name = name.to_string();
            let method = method.to_string();
            let handler_state = cb_state.clone();

            let handler: ToolHandler = Arc::new(move |_ctx, args| {
                // 剪贴板按会话取后端（容器 xclip / 宿主 platform::clipboard），
                // 工具层不再自己判档位。
                let tool = tool_clipboard::ClipboardTool::new(handler_state.clone());
                tool.execute(&method, &args)
            });

            let schema = clipboard_schemas
                .get(*name)
                .cloned()
                .unwrap_or_else(|| panic!("clipboard.schema.yaml missing entry for {name}"));

            reg.register(
                ToolEntry::new(
                    tool_name,
                    CLIPBOARD_DOC_SOURCE,
                    "low",
                    false,
                    prompt,
                    handler,
                )
                .with_schema(schema)
                .with_description(
                    clipboard_descriptions
                        .get(*name)
                        .cloned()
                        .unwrap_or_default(),
                )
                .with_subagent_inheritance(false),
            );
        }
    }

    // ── list_apps / launch_app (Codex Computer Use aligned) ───────────────
    {
        const LIST_APPS_DOC_SOURCE: &str = "agents/computer/tools/prompts/list_apps.md";
        const USE_SCREEN_SCHEMA_YAML: &str = include_str!("prompts/use_screen.schema.yaml");
        const USE_SCREEN_DOC_SOURCE: &str = "agents/computer/tools/prompts/use_screen.md";
        const LAUNCH_APP_DOC_SOURCE: &str = "agents/computer/tools/prompts/launch_app.md";
        const LIST_APPS_SCHEMA_YAML: &str = include_str!("prompts/list_apps.schema.yaml");
        const LAUNCH_APP_SCHEMA_YAML: &str = include_str!("prompts/launch_app.schema.yaml");
        let list_tools = load_desktop_tool_set(LIST_APPS_SCHEMA_YAML)
            .expect("list_apps.schema.yaml must be valid");
        let launch_tools = load_desktop_tool_set(LAUNCH_APP_SCHEMA_YAML)
            .expect("launch_app.schema.yaml must be valid");
        let list_schema = list_tools
            .parameters
            .get("list_apps")
            .cloned()
            .expect("list_apps.schema.yaml missing list_apps entry");
        let list_description = list_tools
            .descriptions
            .get("list_apps")
            .cloned()
            .unwrap_or_default();
        let launch_schema = launch_tools
            .parameters
            .get("launch_app")
            .cloned()
            .expect("launch_app.schema.yaml missing launch_app entry");
        let launch_description = launch_tools
            .descriptions
            .get("launch_app")
            .cloned()
            .unwrap_or_default();

        let list_doc = include_str!("prompts/list_apps.md").trim();
        reg.register(
            ToolEntry::new(
                "list_apps",
                LIST_APPS_DOC_SOURCE,
                "low",
                false,
                list_doc,
                Arc::new(move |ctx, args| {
                    tool_app_access::AppAccessTool::new()
                        .execute_list_apps(&ctx.io_arc(), &args)
                }),
            )
            .with_schema(list_schema)
            .with_description(list_description)
            .with_subagent_inheritance(false),
        );

        let launch_doc = include_str!("prompts/launch_app.md").trim();
        reg.register(
            ToolEntry::new(
                "launch_app",
                LAUNCH_APP_DOC_SOURCE,
                "low",
                false,
                launch_doc,
                Arc::new(move |ctx, args| {
                    tool_app_access::AppAccessTool::new()
                        .execute_launch_app(&ctx.io_arc(), &args)
                }),
            )
            .with_schema(launch_schema)
            .with_description(launch_description)
            .with_subagent_inheritance(false),
        );

        let use_screen_tools = load_desktop_tool_set(USE_SCREEN_SCHEMA_YAML)
            .expect("use_screen.schema.yaml must be valid");
        let use_screen_schema = use_screen_tools
            .parameters
            .get("use_screen")
            .cloned()
            .expect("use_screen.schema.yaml missing use_screen entry");
        let use_screen_description = use_screen_tools
            .descriptions
            .get("use_screen")
            .cloned()
            .unwrap_or_default();
        let use_screen_doc = include_str!("prompts/use_screen.md").trim();
        reg.register(
            ToolEntry::new(
                "use_screen",
                USE_SCREEN_DOC_SOURCE,
                "low",
                false,
                use_screen_doc,
                {
                    let use_screen_state = state.clone();
                    Arc::new(move |_ctx, args| {
                        tool_use_screen::UseScreenTool::new().execute(&use_screen_state, &args)
                    })
                },
            )
            .with_schema(use_screen_schema)
            .with_description(use_screen_description)
            .with_subagent_inheritance(false),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::parallel::ToolConflictClass;
    use crate::tools::ToolRegistry;
    use std::sync::Arc;

    fn registry_with_computer_tools() -> ToolRegistry {
        let reg = ToolRegistry::new();
        let state = Arc::new(ComputerState::default_for_test());
        register_all(&reg, state);
        reg
    }

    /// 每个桌面工具在 native tool list 里都必须有一句真实用途。
    ///
    /// 共用一份 prompt 文档的工具曾经全部退化成占位符
    /// （`"<name>: parameters in schema; ..."`），模型只能靠名字选工具 ——
    /// 于是出现给 `mouse_click_at` 传 `text` 这种错：名字里有 click，语义却是输入。
    #[test]
    fn every_computer_tool_has_a_real_description() {
        let reg = registry_with_computer_tools();
        let allow: Vec<String> = reg.list_defs().into_iter().map(|d| d.name).collect();
        let tools = reg.openai_tools(&allow);
        assert!(!tools.is_empty(), "computer tools should be registered");

        let mut missing: Vec<String> = Vec::new();
        for t in &tools {
            let name = t["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let desc = t["function"]["description"].as_str().unwrap_or_default();
            let placeholder = desc.contains("full usage in system Tools appendix");
            if desc.trim().is_empty() || placeholder {
                missing.push(name);
            }
        }
        assert!(
            missing.is_empty(),
            "these tools would fall back to a placeholder description: {missing:?}"
        );

        // 工具用途只属于 `function.description`，不能漏进 `parameters`：
        // 后者是 JSON Schema，"这个工具做什么"和"参数是什么形状"是两件事。
        let mut leaked: Vec<String> = Vec::new();
        for t in &tools {
            let name = t["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if t["function"]["parameters"].get("description").is_some() {
                leaked.push(name);
            }
        }
        assert!(
            leaked.is_empty(),
            "tool description leaked into parameters: {leaked:?}"
        );
    }

    /// 扫一遍注册表：任何工具的卡片标题都不该是裸工具名。
    ///
    /// 这是「掉进 display 兜底分支」的检测器 —— `move_to`、`key_press`、
    /// `image_generate` 都是这么漏的：没有前缀分支、没有 locale 键，就直接显示原名。
    #[test]
    fn no_tool_renders_its_raw_name() {
        let mut regs: Vec<ToolRegistry> = Vec::new();
        regs.push(registry_with_computer_tools());
        let builtin = ToolRegistry::new();
        crate::tools::builtin::register_all(
            &builtin,
            Arc::new(crate::task_board::TaskBoardStore::new()),
        );
        regs.push(builtin);

        let mut raw: Vec<String> = Vec::new();
        for reg in &regs {
            for def in reg.list_defs() {
                let d = reg.format_display_for(
                    &def.name,
                    &serde_json::json!({}),
                    crate::i18n::UiLocale::ZhCn,
                );
                if d.label == def.name {
                    raw.push(def.name.clone());
                }
            }
        }
        raw.sort();
        raw.dedup();
        assert!(
            raw.is_empty(),
            "这些工具的卡片标题还是裸工具名，缺 display 分支或 locale 键: {raw:?}"
        );
    }

    #[test]
    fn locate_element_is_not_registered() {
        // Grounding is internal now: pointing tools locate the target themselves,
        // so there is no standalone tool for the model to call first.
        let reg = registry_with_computer_tools();
        assert!(!reg.list_defs().iter().any(|d| d.name == "locate_element"));
        assert!(reg.openai_tools(&["locate_element".to_string()]).is_empty());
    }

    /// The six tools P4 adds on top of the existing surface (design §7.4).
    ///
    /// `mouse_drag_to` (OSWorld `DRAG_TO`) was dropped: its grab point is the
    /// current pointer, which the model cannot set. `mouse_drag_from_to_at`
    /// covers the same gesture with both ends grounded.
    const NEW_ACTION_TOOLS: &[&str] = &[
        "mouse_down",
        "mouse_up",
        "key_press",
        "key_down",
        "key_up",
        "keyboard_type",
    ];

    #[test]
    fn registers_the_new_action_tools_with_schemas() {
        let reg = registry_with_computer_tools();
        let names: Vec<String> = reg.list_defs().iter().map(|d| d.name.clone()).collect();
        for tool in NEW_ACTION_TOOLS {
            assert!(names.iter().any(|n| n == tool), "{tool} is not registered");
        }

        // Each new tool must reach the LLM with its own schema, through the
        // family allow entries the computer agent actually uses.
        let allow = vec!["mouse".to_string(), "keyboard".to_string()];
        let exposed = reg.openai_tools(&allow);
        let exposed_names: Vec<&str> = exposed
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for tool in NEW_ACTION_TOOLS {
            assert!(
                exposed_names.contains(tool),
                "{tool} missing from openai_tools: {exposed_names:?}"
            );
        }
    }

    #[test]
    fn new_action_tools_are_serial_computer_tools() {
        let reg = registry_with_computer_tools();
        for tool in NEW_ACTION_TOOLS {
            assert!(!reg.is_parallel_eligible(tool), "{tool} must be serial");
            assert_eq!(
                reg.tool_conflict_class(tool),
                ToolConflictClass::Computer,
                "{tool} must be classified as a Computer tool"
            );
        }
    }

    #[test]
    fn mouse_click_at_schema_exposes_button_and_clicks() {
        let reg = registry_with_computer_tools();
        let tools = reg.openai_tools(&["mouse_click_at".to_string()]);
        assert_eq!(tools.len(), 1);
        let props = &tools[0]["function"]["parameters"]["properties"];
        assert_eq!(
            props["button"]["enum"],
            serde_json::json!(["left", "middle", "right"])
        );
        assert_eq!(props["clicks"]["maximum"], 2);
        assert_eq!(props["clicks"]["minimum"], 1);
    }

    #[test]
    fn mouse_scroll_current_schema_is_notch_based() {
        let reg = registry_with_computer_tools();
        let tools = reg.openai_tools(&["mouse_scroll_current".to_string()]);
        assert_eq!(tools.len(), 1);
        let params = &tools[0]["function"]["parameters"];
        let props = &params["properties"];
        assert!(props.get("notches_x").is_some(), "{props}");
        assert!(props.get("notches_y").is_some(), "{props}");
        // The pixel-era names are gone on purpose: keeping them as aliases would
        // let the model keep sending `-900` forever.
        assert!(props.get("dx").is_none(), "{props}");
        assert!(props.get("dy").is_none(), "{props}");
        assert!(
            props.get("lines").is_none(),
            "line units were replaced by notches: {props}"
        );
        // `action` 与 `goal` 一起必填：verify 判的是单次调用的可见效果，
        // 滚动没有 target_desc，`action` 是它唯一能拿到手的操作描述。
        assert_eq!(params["required"], serde_json::json!(["action"]));
    }

    #[test]
    fn mouse_down_and_up_take_no_position() {
        // `MouseTool::mouse_down` / `mouse_up` press and release wherever the
        // pointer already is — their signatures take no coordinates. The schema
        // used to require `target_desc` + `bbox` and promise the tool would
        // "re-ground and click the confirmed centre", so every call spent a
        // locate LLM round and then reported a `point` nothing had used.
        let reg = registry_with_computer_tools();
        for name in ["mouse_down", "mouse_up"] {
            let tools = reg.openai_tools(&[name.to_string()]);
            assert_eq!(tools.len(), 1);
            let params = &tools[0]["function"]["parameters"];
            let props = &params["properties"];
            assert!(
                props.get("bbox").is_none(),
                "{name} must not take a box: {props}"
            );
            assert!(
                props.get("target_desc").is_none(),
                "{name} must not take a target description: {props}"
            );
            assert_eq!(params["required"], serde_json::json!(["action"]));
        }
    }

    /// 主线程跳转只给宿主桌面：容器 / 远程沙箱的键鼠走 `env.exec`，从任意线程都行。
    ///
    /// 反过来判断（容器也跳）就是真机卡死的原因：服务端进程没有 AppKit 主循环，
    /// `dispatch::exec_sync` 永远不返回，工具不返回、回合永久挂住。
    #[test]
    fn container_desktop_tool_skips_main_thread_hop() {
        assert!(
            !desktop_tool_needs_main_thread_hop(true),
            "容器档位不该跳 AppKit 主线程"
        );
        assert!(
            desktop_tool_needs_main_thread_hop(false),
            "宿主桌面的 enigo 必须在主线程上跑"
        );
    }

    /// 架构守卫：`tools/` 的生产代码里，宿主平台层只允许出现在「已经按环境分支过」
    /// 的出口里。
    ///
    /// 容器档位一旦直接调到这里，轻则读到宿主的东西（列的是 Mac 装了什么、点的是
    /// Mac 的屏），重则同步 hop 到 AppKit 主线程后永远不返回。真机复现过一次
    /// （`launch_app` 成功后卡死），这里把它锁死。
    #[test]
    fn host_platform_calls_stay_behind_the_env_branch() {
        // 符号 → 唯一允许出现的函数（出口本身负责判「桌面是不是执行环境提供的」）。
        const RULES: &[(&str, &[&str])] = &[
            ("run_synthetic_input", &["run_desktop_tool"]),
            (
                "platform::app_access::monitor_id_for_launched_app",
                &["host_monitor_for_launched_app"],
            ),
            (
                "platform::app_access::monitor_id_for_frontmost_app",
                &["host_monitor_for_frontmost_app"],
            ),
        ];

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("agents")
            .join("computer")
            .join("tools");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&root)
            .expect("tools 目录必须存在")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "rs"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "守卫不许空转：一个文件都没扫到");

        let mut problems: Vec<String> = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).expect("读源码");
            let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
            let mut current_fn = String::new();
            for (idx, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                // 只看生产代码：测试可以随便造宿主调用。
                if trimmed.starts_with("#[cfg(test)]") {
                    break;
                }
                // 注释与 `use` 行不是调用点。
                if trimmed.starts_with("//") || trimmed.starts_with("use ") {
                    continue;
                }
                if let Some(rest) = trimmed.split("fn ").nth(1) {
                    let ident: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !ident.is_empty() {
                        current_fn = ident;
                    }
                }
                for (symbol, allowed) in RULES {
                    if !line.contains(symbol) {
                        continue;
                    }
                    if !allowed.contains(&current_fn.as_str()) {
                        problems.push(format!(
                            "{name}:{} 在 `{current_fn}` 里调了 {symbol}：容器档位会因此落到\
                             宿主平台层（AppKit 同步 hop 会挂住回合）。只能从已按环境分支过的\
                             出口调用：{allowed:?}",
                            idx + 1
                        ));
                    }
                }
            }
        }
        assert!(
            problems.is_empty(),
            "宿主平台层调用点门禁不通过：\n{}",
            problems.join("\n")
        );
    }
}
