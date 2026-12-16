//! Block **`run_subagent` → computer** until the user picks a monitor (same rules as Computer lead send).

use crate::agents::computer::screen;
use crate::models::StreamEvent;
use anyhow::{anyhow, Result};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::app_state::AppState;
use super::computer_monitor_follow::{
    computer_subagent_monitor_flow_required, ensure_primary_monitor_when_auto,
};
use super::emit::emit;
use super::StreamTx;

/// 这个会话的桌面是不是宿主桌面。
///
/// 容器 / 远程沙箱的桌面由执行环境自己提供，只有一块虚拟屏：宿主那套显示器枚举
/// 与选择流程对它既无意义，又会在没有显示服务器的服务端进程上失败。
fn session_desktop_is_host(conversation_id: &str) -> bool {
    crate::agents::computer::control::sandbox_env_for(conversation_id).is_none()
}

/// Resolve monitor for a computer sub-agent; may block on UI pick.
pub async fn ensure_computer_monitor_for_subagent(
    stream: &StreamTx,
    state: &AppState,
    settings: &crate::models::ModelSettings,
    conversation_id: &str,
    message_id: &str,
    tool_call_id: &str,
    cancel: &CancellationToken,
) -> Result<()> {
    // 桌面由执行环境自己提供时（容器 / 远程沙箱），屏幕是那一块虚拟屏，编号由
    // 采集侧固定。这里如果照常枚举宿主显示器，用户看到的是 Mac 的屏，选完还会把
    // 会话的采集编号改成宿主编号 —— 下一帧仍然是容器桌面，选择等于无效。
    // 更要紧的是宿主的 `xcap` 枚举在没有显示服务器的服务端进程上直接失败，
    // 子代理会因为「未检测到可用屏幕」起不来。
    if !session_desktop_is_host(conversation_id) {
        log::info!(
            "computer_monitor_pick: container desktop has a single display, skipping picker \
             conversation_id={conversation_id}"
        );
        return Ok(());
    }

    if !computer_subagent_monitor_flow_required(state, settings) {
        if settings.computer_auto_switch_monitor {
            ensure_primary_monitor_when_auto(stream, state, settings, conversation_id)?;
        } else if !state
            .computer_state
            .is_monitor_selection_done(conversation_id)
        {
            crate::agents::computer::control::require_host_display(&format!(
                "computer_monitor_pick conversation_id={conversation_id}"
            ))?;
            let monitors = screen::list_monitors().map_err(|e| anyhow!("list monitors: {e}"))?;
            if monitors.len() == 1 {
                let id = monitors[0].id.clone();
                state
                    .computer_state
                    .set_conversation_monitor(conversation_id, Some(id.clone()));
                emit_monitor_updated(stream, conversation_id, Some(id));
            }
        }
        log::info!(
            "computer_monitor_pick: skipped (flow disabled) conversation_id={conversation_id}"
        );
        return Ok(());
    }

    crate::agents::computer::control::require_host_display(&format!(
        "computer_monitor_pick conversation_id={conversation_id}"
    ))?;
    let monitors = screen::list_monitors().map_err(|e| anyhow!("list monitors: {e}"))?;
    if monitors.is_empty() {
        return Err(anyhow!("未检测到可用屏幕"));
    }

    log::info!(
        "computer_monitor_pick: waiting for frontend flow conversation_id={conversation_id} monitors={}",
        monitors.len()
    );
    emit(
        stream,
        StreamEvent::ComputerMonitorPickRequired {
            conversation_id: conversation_id.to_string(),
            message_id: message_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            monitors,
        },
    );

    let (tx, rx) = oneshot::channel::<Result<(), String>>();
    state
        .monitor_picks
        .lock()
        .insert(crate::chat_service::app_state::wait_scope(conversation_id), tx);

    let outcome = tokio::select! {
        _ = cancel.cancelled() => {
            state
                .monitor_picks
                .lock()
                .remove(&crate::chat_service::app_state::wait_scope(conversation_id));
            Err(anyhow!(crate::i18n::generation_stopped_msg()))
        }
        v = rx => match v {
            Ok(Ok(())) => Ok(()),
            Ok(Err(msg)) => Err(anyhow!("{msg}")),
            Err(_) => Err(anyhow!("屏幕选择已取消")),
        },
    };

    outcome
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
    use super::super::computer_monitor_follow::computer_subagent_monitor_flow_required;
    use super::*;
    use crate::chat_service::AppState;

    /// 容器桌面会话不走宿主显示器流程：只有一块虚拟屏，宿主枚举对它无意义，
    /// 在没有显示服务器的服务端上还会直接失败。
    #[test]
    fn container_session_does_not_need_the_host_monitor_flow() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-container-monitor-pick";
        crate::agents::computer::tools::test_env::ContainerTestEnv::bind(cid);
        let host = session_desktop_is_host(cid);
        crate::env::session_env::release(cid);
        assert!(!host, "容器桌面会话不该去枚举宿主显示器");
    }

    /// 宿主会话（local 档位）仍然要走宿主显示器流程。
    #[test]
    fn local_session_needs_the_host_monitor_flow() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = tempfile::tempdir().unwrap();
        let cid = "conv-local-monitor-pick";
        crate::env::session_env::remember_local_for_test(cid, dir.path());
        let host = session_desktop_is_host(cid);
        crate::env::session_env::release(cid);
        assert!(host, "local 会话的桌面就是宿主桌面");
    }

    #[test]
    fn picker_disabled_when_platform_flag_off() {
        let state = AppState::new();
        let mut settings = state.effective_settings();
        settings.computer_show_monitor_picker = false;
        assert!(!computer_subagent_monitor_flow_required(&state, &settings));
    }

    #[test]
    fn subagent_flow_still_required_when_auto_switch_on() {
        let state = AppState::new();
        let mut settings = state.effective_settings();
        settings.computer_auto_switch_monitor = true;
        assert!(computer_subagent_monitor_flow_required(&state, &settings));
    }
}
