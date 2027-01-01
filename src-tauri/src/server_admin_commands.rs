use pointer_core::chat_service::AppState;
use pointer_core::server_admin_settings;
use serde::Serialize;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerPluginHooksView {
    pub enabled: bool,
}

fn require_admin(state: &AppState) -> Result<(), String> {
    if state.is_admin_session() {
        Ok(())
    } else {
        Err("仅管理员可以修改插件钩子设置".to_string())
    }
}

#[tauri::command]
pub fn get_trigger_plugin_hooks_enabled(
    state: State<'_, Arc<AppState>>,
) -> Result<TriggerPluginHooksView, String> {
    require_admin(&state)?;
    Ok(TriggerPluginHooksView {
        enabled: server_admin_settings::effective_trigger_plugin_hooks_enabled(),
    })
}

#[tauri::command]
pub fn set_trigger_plugin_hooks_enabled(
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<TriggerPluginHooksView, String> {
    require_admin(&state)?;
    let enabled = server_admin_settings::set_trigger_plugin_hooks_enabled(&state.tools, enabled)
        .map_err(|err| format!("保存服务端管理员设置失败：{err:#}"))?;
    log::info!("server admin settings: trigger_plugin_hooks_enabled={enabled}");
    Ok(TriggerPluginHooksView { enabled })
}
