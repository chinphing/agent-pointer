//! 服务端管理员设置接口（部署级开关）。

use crate::ServerState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerPluginHooksView {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTriggerPluginHooksPayload {
    enabled: bool,
}

fn require_admin(state: &ServerState) -> Result<(), StatusCode> {
    crate::require_platform_access_status(state)?;
    if state.core.is_admin_session() {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

pub async fn get_trigger_plugin_hooks_enabled(
    State(state): State<ServerState>,
) -> Result<Json<TriggerPluginHooksView>, StatusCode> {
    require_admin(&state)?;
    Ok(Json(TriggerPluginHooksView {
        enabled: pointer_core::server_admin_settings::effective_trigger_plugin_hooks_enabled(),
    }))
}

pub async fn set_trigger_plugin_hooks_enabled(
    State(state): State<ServerState>,
    Json(payload): Json<SetTriggerPluginHooksPayload>,
) -> Result<Json<TriggerPluginHooksView>, StatusCode> {
    require_admin(&state)?;
    let enabled = pointer_core::server_admin_settings::set_trigger_plugin_hooks_enabled(
        &state.core.tools,
        payload.enabled,
    )
    .map_err(|err| {
        log::error!("save server admin settings failed: {err:#}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    log::info!("server admin settings: trigger_plugin_hooks_enabled={enabled}");
    Ok(Json(TriggerPluginHooksView { enabled }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_requires_enabled_bool() {
        let payload: SetTriggerPluginHooksPayload =
            serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(payload.enabled);
        assert!(serde_json::from_str::<SetTriggerPluginHooksPayload>(r#"{}"#).is_err());
    }

    #[test]
    fn view_serializes_camel_case() {
        let raw = serde_json::to_string(&TriggerPluginHooksView { enabled: false }).unwrap();
        assert_eq!(raw, r#"{"enabled":false}"#);
    }
}
