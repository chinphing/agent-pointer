//! Monitor selection and launch_app capture follow.

use crate::agents::computer::screen;
use crate::agents::computer::tools::tool_app_access;
use crate::chat_service::app_state::AppState;
use crate::chat_service::emit::emit;
use crate::chat_service::StreamTx;
use crate::models::{ModelSettings, StreamEvent};
use serde_json::Value;

fn computer_agent_show_monitor_picker(state: &AppState) -> bool {
    let Some(exec) = state.agents().get("computer") else {
        return false;
    };
    crate::agents::agent_ui::resolve_agent_ui(&exec.def()).show_computer_monitor_picker
}

/// Whether **`run_subagent` → computer** should block on the frontend monitor/permissions flow
/// (same gate as Computer lead send — includes auto-switch; macOS permissions run in UI).
pub fn computer_subagent_monitor_flow_required(state: &AppState, settings: &ModelSettings) -> bool {
    if !settings.computer_show_monitor_picker {
        return false;
    }
    computer_agent_show_monitor_picker(state)
}

/// Apply primary monitor when auto-switch mode is enabled (skip manual picker).
pub fn ensure_primary_monitor_when_auto(
    stream: &StreamTx,
    state: &AppState,
    settings: &ModelSettings,
    conversation_id: &str,
) -> anyhow::Result<()> {
    if !settings.computer_auto_switch_monitor {
        return Ok(());
    }
    if !computer_monitor_picker_enabled(state, settings) {
        return Ok(());
    }
    if state
        .computer_state
        .is_monitor_selection_done(conversation_id)
    {
        return Ok(());
    }
    // 桌面由执行环境提供时只有一块虚拟屏，采集编号由 `capture_screen` 固定，
    // 「选主屏」没有意义；宿主 `xcap` 枚举还会在没有显示服务器的服务端上失败。
    if crate::agents::computer::control::sandbox_env_for(conversation_id).is_some() {
        log::info!(
            "computer_monitor_pick: container desktop has a single display, auto-switch skipped \
             conversation_id={conversation_id}"
        );
        return Ok(());
    }
    crate::agents::computer::control::require_host_display(&format!(
        "ensure_primary_monitor_when_auto conversation_id={conversation_id}"
    ))?;
    let id = screen::primary_monitor_id()?;
    state
        .computer_state
        .set_conversation_monitor(conversation_id, Some(id.clone()));
    emit_monitor_updated(stream, conversation_id, Some(id));
    log::info!(
        "computer_monitor_pick: auto-switch mode selected primary monitor conversation_id={conversation_id}"
    );
    Ok(())
}

/// 只有这两个工具会改变「该采集哪块屏」：`launch_app` 跟随新启动的应用所在屏
/// （受 `computer_auto_switch_monitor` 开关限制），`use_screen` 是模型显式换屏
/// （不受开关限制）。普通鼠标 / 键盘 / 滚动工具不在这里换屏——即使它们把前台应用
/// 带到了另一块屏。
pub fn tool_triggers_auto_monitor_switch(tool_id: &str) -> bool {
    matches!(tool_id, "launch_app" | "use_screen")
}

/// After a successful desktop tool, follow the active app window to its display when auto-switch is on.
pub fn maybe_auto_switch_capture_monitor_after_tool(
    stream: &StreamTx,
    state: &AppState,
    settings: &ModelSettings,
    conversation_id: &str,
    tool_id: &str,
    ok: bool,
    args: &Value,
) {
    // `use_screen` 是模型显式要求换屏，不受「自动跟随」开关限制；
    // 其余工具只在自动跟随打开时才跟着活动窗口走。
    let explicit = tool_id == "use_screen";
    if !ok || (!settings.computer_auto_switch_monitor && !explicit) {
        return;
    }
    // 白名单：只有 `launch_app` / `use_screen` 触发自动换屏；普通输入工具一律不动采集屏。
    if !tool_triggers_auto_monitor_switch(tool_id) {
        return;
    }

    // 桌面由执行环境提供（容器 / 远程沙箱）时，采集编号是 `capture_screen` 固定写死的
    // `container:desktop`，只有一块虚拟屏，没有可切的目标。更要紧的是宿主那套解析
    // （`NSWorkspace` / `CGDisplayBounds`）是同步 hop 到 AppKit 主线程：服务端进程没有
    // 主循环，`exec_sync` 永远不返回，整个回合卡死在这里。这条路径必须走不到宿主。
    let desktop_from_env =
        crate::agents::computer::control::sandbox_env_for(conversation_id).is_some();
    if desktop_from_env {
        log::info!(
            "auto monitor switch: container desktop has a single display, nothing to follow \
             conversation_id={conversation_id} tool={tool_id}"
        );
        return;
    }

    let new_id = tool_app_access::resolve_monitor_for_tool(tool_id, args, false);

    let Some(new_id) = new_id else {
        log::warn!(
            "auto monitor switch: display unavailable conversation_id={conversation_id} tool={tool_id} app={}",
            args.get("app").and_then(|v| v.as_str()).unwrap_or("")
        );
        return;
    };

    let current = state
        .computer_state
        .conversation_monitor_id(conversation_id);
    if current.as_deref() == Some(new_id.as_str()) {
        log::info!(
            "auto monitor switch: already on monitor_id={new_id} conversation_id={conversation_id} tool={tool_id}"
        );
        return;
    }

    state
        .computer_state
        .set_conversation_monitor(conversation_id, Some(new_id.clone()));
    emit_monitor_updated(stream, conversation_id, Some(new_id.clone()));
    log::info!(
        "auto monitor switch: switched capture monitor conversation_id={conversation_id} tool={tool_id} monitor_id={new_id}"
    );
}

fn computer_monitor_picker_enabled(state: &AppState, settings: &ModelSettings) -> bool {
    if !settings.computer_show_monitor_picker {
        return false;
    }
    let Some(exec) = state.agents().get("computer") else {
        return false;
    };
    let def = exec.def();
    crate::agents::agent_ui::resolve_agent_ui(&def).show_computer_monitor_picker
}

fn emit_monitor_updated(stream: &StreamTx, conversation_id: &str, monitor_id: Option<String>) {
    emit(
        stream,
        StreamEvent::ComputerMonitorUpdated {
            conversation_id: conversation_id.to_string(),
            monitor_id,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::tool_triggers_auto_monitor_switch;

    #[test]
    fn only_launch_app_and_use_screen_trigger_auto_switch() {
        assert!(tool_triggers_auto_monitor_switch("launch_app"));
        assert!(tool_triggers_auto_monitor_switch("use_screen"));
    }

    /// 普通鼠标 / 键盘 / 滚动工具即使把前台应用带到另一块屏，也不许动采集屏。
    #[test]
    fn ordinary_desktop_input_tools_do_not_trigger_auto_switch() {
        for id in [
            "mouse_scroll_current",
            "mouse_click_at",
            "mouse_click_index",
            "move_to",
            "hotkey",
            "keyboard_type",
            "input_at",
            "modified_click_at",
            "modified_click_select_at",
            "clipboard_read",
            "wait",
        ] {
            assert!(
                !tool_triggers_auto_monitor_switch(id),
                "{id} 不该触发自动换屏"
            );
        }
    }
}
