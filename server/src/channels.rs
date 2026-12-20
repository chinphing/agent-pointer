use crate::ServerState;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use pointer_channels::{
    config::{
        account_runtime_connected, load_global_settings, save_global_settings,
        ChannelGlobalSettings, ChannelsConfig, OwnerId,
    },
    registration::RegistrationSession,
    traits::WebhookContext,
    webhook::guards::WebhookGuards,
    webhook::handler::WebhookQuery,
};
use serde::Deserialize;

static WEBHOOK_GUARDS: std::sync::OnceLock<WebhookGuards> = std::sync::OnceLock::new();
static GLOBAL_SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn guards() -> &'static WebhookGuards {
    WEBHOOK_GUARDS.get_or_init(WebhookGuards::new)
}

fn global_settings_guard() -> std::sync::MutexGuard<'static, ()> {
    GLOBAL_SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Resolve the caller's channel owner exactly once at the HTTP boundary.
///
/// An empty identity is rejected (fail closed): every owner-scoped read/write
/// below must carry a real Pointer user id, never a fallback account.
fn owner_from_session_user_id(user_id: &str) -> Result<OwnerId, StatusCode> {
    let owner = OwnerId::new(user_id);
    if owner.is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(owner)
}

fn current_channel_owner(state: &ServerState) -> Result<OwnerId, StatusCode> {
    crate::require_platform_access_status(state)?;
    owner_from_session_user_id(&crate::platform_session_user_id(state))
}

/// Admin always; ordinary users only when the deployment-wide switch is on.
fn channels_access_allowed(is_admin: bool, allow_ordinary_users: bool) -> bool {
    is_admin || allow_ordinary_users
}

fn ordinary_user_channels_enabled() -> bool {
    match load_global_settings() {
        Ok(settings) => settings.allow_ordinary_users,
        Err(e) => {
            log::warn!("channels: failed to load global settings (fail closed): {e:#}");
            false
        }
    }
}

/// Channel management is admin-always, ordinary-user-only-when-enabled.
/// Admins still get their own owner; there is no cross-owner access.
fn require_channels_access(state: &ServerState) -> Result<OwnerId, StatusCode> {
    let owner = current_channel_owner(state)?;
    if channels_access_allowed(
        state.core.is_admin_session(),
        ordinary_user_channels_enabled(),
    ) {
        Ok(owner)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelGlobalSettingsView {
    public_base_url: String,
    allow_ordinary_users: bool,
    is_admin: bool,
    can_manage_channels: bool,
}

fn global_settings_view(
    is_admin: bool,
    settings: ChannelGlobalSettings,
) -> ChannelGlobalSettingsView {
    ChannelGlobalSettingsView {
        public_base_url: settings.public_base_url,
        allow_ordinary_users: settings.allow_ordinary_users,
        is_admin,
        can_manage_channels: is_admin || settings.allow_ordinary_users,
    }
}

pub async fn channel_webhook(
    State(state): State<ServerState>,
    Path((channel, token)): Path<(String, String)>,
    Query(query): Query<WebhookQuery>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let rate_key = format!("{channel}:{token}");
    if !guards().check_rate(&rate_key) {
        return (StatusCode::TOO_MANY_REQUESTS, "rate limited").into_response();
    }
    if !WebhookGuards::check_body_size(body.len()) {
        return (StatusCode::PAYLOAD_TOO_LARGE, "body too large").into_response();
    }

    let gateway = state.channel_gateway.clone();
    let Some((owner, account_id, account)) = gateway.resolve_webhook_token(&channel, &token)
    else {
        log::warn!("webhook unknown token channel={channel}");
        return (StatusCode::NOT_FOUND, "unknown webhook").into_response();
    };
    if !account.enabled {
        return (StatusCode::SERVICE_UNAVAILABLE, "account disabled").into_response();
    }

    let plugin = match gateway.registry().get(&channel) {
        Some(p) => p,
        None => return (StatusCode::NOT_FOUND, "unknown channel").into_response(),
    };

    let query_str = build_query_string(&query);
    let ctx = WebhookContext {
        channel: plugin.channel_id(),
        account_id: &account_id,
        account: &account,
        headers: &headers,
        raw_body: &body,
        method: method.as_str(),
        query: &query_str,
    };

    let response = match plugin.webhook.handle_webhook(ctx).await {
        Ok(resp) => resp,
        Err(e) => {
            log::error!(
                "webhook handler error channel={channel} owner={} account={account_id}: {e:#}",
                owner.as_str()
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "handler error").into_response();
        }
    };

    if response.status >= 400 {
        log::warn!(
            "webhook rejected channel={channel} owner={} account={account_id} status={}",
            owner.as_str(),
            response.status
        );
        return webhook_response_to_axum(response);
    }

    let replay = pointer_channels::webhook::handler::webhook_replay_key(
        &channel,
        &token,
        &query,
        &headers,
        method.as_str(),
    );
    if !replay.is_empty() && !guards().check_replay(&replay) {
        log::warn!(
            "webhook replay dropped channel={channel} owner={} account={account_id}",
            owner.as_str()
        );
        return webhook_response_to_axum(response);
    }

    let inbound = pointer_channels::webhook::payload::parse_inbound_payload(
        &owner,
        &channel,
        &body,
        &account_id,
        &account,
        &plugin,
    );

    if let Some(msg) = inbound {
        tokio::spawn(async move {
            if let Err(e) = gateway.process_inbound(&owner, msg).await {
                log::error!("channel process_inbound failed: {e:#}");
            }
        });
    }
    webhook_response_to_axum(response)
}

fn webhook_response_to_axum(resp: pointer_channels::WebhookResponse) -> axum::response::Response {
    let mut builder = axum::response::Response::builder().status(resp.status);
    if !resp.content_type.is_empty() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, resp.content_type);
    }
    builder
        .body(axum::body::Body::from(resp.body))
        .unwrap()
        .into_response()
}

fn build_query_string(q: &WebhookQuery) -> String {
    let mut parts = Vec::new();
    if !q.msg_signature.is_empty() {
        parts.push(format!("msg_signature={}", q.msg_signature));
    }
    if !q.timestamp.is_empty() {
        parts.push(format!("timestamp={}", q.timestamp));
    }
    if !q.nonce.is_empty() {
        parts.push(format!("nonce={}", q.nonce));
    }
    if !q.echostr.is_empty() {
        parts.push(format!("echostr={}", q.echostr));
    }
    parts.join("&")
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelsStatusResponse {
    channels: Vec<ChannelStatusItem>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStatusItem {
    channel: String,
    account_id: String,
    enabled: bool,
    connected: bool,
    webhook_url: String,
}

/// Deployment-wide channel settings. Readable by any signed-in user (the UI
/// needs `allowOrdinaryUsers` to decide whether channels are available), but
/// writable only by an administrator.
pub async fn get_channel_global_settings(
    State(state): State<ServerState>,
) -> Result<Json<ChannelGlobalSettingsView>, StatusCode> {
    let _owner = current_channel_owner(&state)?;
    let settings = load_global_settings().map_err(|e| {
        log::error!("load channel global settings failed: {e:#}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(global_settings_view(
        state.core.is_admin_session(),
        settings,
    )))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateChannelGlobalSettingsPayload {
    #[serde(default)]
    allow_ordinary_users: Option<bool>,
    #[serde(default)]
    public_base_url: Option<String>,
}

pub async fn update_channel_global_settings(
    State(state): State<ServerState>,
    Json(payload): Json<UpdateChannelGlobalSettingsPayload>,
) -> Result<Json<ChannelGlobalSettingsView>, StatusCode> {
    let owner = current_channel_owner(&state)?;
    if !state.core.is_admin_session() {
        return Err(StatusCode::FORBIDDEN);
    }
    let _guard = global_settings_guard();
    let mut settings = load_global_settings().map_err(|e| {
        log::error!("load channel global settings failed: {e:#}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if let Some(allow) = payload.allow_ordinary_users {
        settings.allow_ordinary_users = allow;
    }
    if let Some(base) = payload.public_base_url {
        settings.public_base_url = base;
    }
    save_global_settings(&settings).map_err(|e| {
        log::error!("save channel global settings failed: {e:#}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    log::info!(
        "channel global settings updated owner={} allow_ordinary_users={}",
        owner.as_str(),
        settings.allow_ordinary_users
    );
    Ok(Json(global_settings_view(
        state.core.is_admin_session(),
        settings,
    )))
}

pub async fn get_channels_config(
    State(state): State<ServerState>,
) -> Result<Json<ChannelsConfig>, StatusCode> {
    let owner = require_channels_access(&state)?;
    Ok(Json(state.channel_gateway.config_for(&owner)))
}

pub async fn list_channels(
    State(state): State<ServerState>,
) -> Result<Json<ChannelsStatusResponse>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let cfg = state.channel_gateway.config_for(&owner);
    let mut channels = Vec::new();
    for (channel, map) in [
        ("feishu", &cfg.feishu),
        ("dingtalk", &cfg.dingtalk),
        ("wecom", &cfg.wecom),
        ("weixin", &cfg.weixin),
    ] {
        for (account_id, account) in map {
            channels.push(ChannelStatusItem {
                channel: channel.into(),
                account_id: account_id.clone(),
                enabled: account.enabled,
                connected: account_runtime_connected(&owner, channel, account_id, account),
                webhook_url: cfg.webhook_url(channel, account_id),
            });
        }
    }
    Ok(Json(ChannelsStatusResponse { channels }))
}

#[derive(Deserialize)]
pub struct UpdateChannelsQuery {
    #[serde(default, rename = "restartMonitors")]
    restart_monitors: bool,
}

pub async fn update_channels(
    State(state): State<ServerState>,
    Query(query): Query<UpdateChannelsQuery>,
    Json(cfg): Json<ChannelsConfig>,
) -> Result<StatusCode, StatusCode> {
    let owner = require_channels_access(&state)?;
    if query.restart_monitors {
        state
            .channel_gateway
            .update_config_and_restart(&owner, cfg, state.channel_monitors.as_ref())
            .map_err(|e| {
                log::error!("update channels config failed: {e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
    } else {
        state
            .channel_gateway
            .update_config(&owner, cfg)
            .map_err(|e| {
                log::error!("update channels config failed: {e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_channel_webhook_url(
    State(state): State<ServerState>,
    Path((channel, account_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let cfg = state.channel_gateway.config_for(&owner);
    Ok(Json(serde_json::json!({
        "webhookUrl": cfg.webhook_url(&channel, &account_id)
    })))
}

pub async fn start_weixin_login(
    State(state): State<ServerState>,
    Path(account_id): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let session = state
        .qr_login
        .start(&owner, &account_id)
        .await
        .map_err(|e| {
            log::error!("weixin login start failed: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(serde_json::json!(session)))
}

pub async fn weixin_login_status(
    State(state): State<ServerState>,
    Path(account_id): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let session = state.qr_login.get(&owner, &account_id).await;
    Ok(Json(serde_json::json!(session)))
}

pub async fn start_channel_registration(
    State(state): State<ServerState>,
    Path((channel, account_id)): Path<(String, String)>,
) -> Result<Json<RegistrationSession>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let session = state
        .registration
        .start(&owner, &channel, &account_id)
        .await
        .map_err(|e| {
            log::error!("channel registration start failed channel={channel}: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(session))
}

pub async fn channel_registration_status(
    State(state): State<ServerState>,
    Path((channel, account_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let session = state
        .registration
        .get(&owner, &channel, &account_id)
        .await;
    Ok(Json(serde_json::json!(session)))
}

#[derive(Deserialize)]
pub struct ApprovePayload {
    code: String,
}

pub async fn approve_channel_pairing(
    State(state): State<ServerState>,
    Path((channel, account_id)): Path<(String, String)>,
    Json(payload): Json<ApprovePayload>,
) -> Result<StatusCode, StatusCode> {
    let owner = require_channels_access(&state)?;
    let ok = state
        .channel_gateway
        .pairing
        .approve(&owner, &channel, &account_id, &payload.code)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub async fn list_channel_pairing_pending(
    State(state): State<ServerState>,
    Path((channel, account_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let owner = require_channels_access(&state)?;
    let pending: Vec<serde_json::Value> = state
        .channel_gateway
        .pairing
        .list_pending(&owner, &channel, &account_id)
        .into_iter()
        .map(|(code, sender_id, issued_at)| {
            serde_json::json!({
                "code": code,
                "senderId": sender_id,
                "issuedAt": issued_at,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "pending": pending })))
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    #[test]
    fn blank_session_identity_is_rejected() {
        assert_eq!(
            owner_from_session_user_id("").unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            owner_from_session_user_id("   ").unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            owner_from_session_user_id("alice").unwrap().as_str(),
            "alice"
        );
    }

    #[test]
    fn ordinary_users_need_global_switch_but_admins_do_not() {
        assert!(channels_access_allowed(true, false));
        assert!(!channels_access_allowed(false, false));
        assert!(channels_access_allowed(false, true));
        assert!(channels_access_allowed(true, true));
    }

    #[test]
    fn global_settings_view_reports_can_manage_channels() {
        let disabled = ChannelGlobalSettings {
            public_base_url: "https://pointer.example".into(),
            allow_ordinary_users: false,
        };
        let admin = global_settings_view(true, disabled.clone());
        assert!(admin.is_admin);
        assert!(admin.can_manage_channels);
        assert_eq!(admin.public_base_url, "https://pointer.example");

        let ordinary = global_settings_view(false, disabled);
        assert!(!ordinary.is_admin);
        assert!(!ordinary.can_manage_channels);

        let enabled = global_settings_view(
            false,
            ChannelGlobalSettings {
                public_base_url: String::new(),
                allow_ordinary_users: true,
            },
        );
        assert!(enabled.can_manage_channels);
    }

    #[test]
    fn update_global_settings_payload_accepts_camel_case() {
        let payload: UpdateChannelGlobalSettingsPayload =
            serde_json::from_str(r#"{"allowOrdinaryUsers":true}"#).unwrap();
        assert_eq!(payload.allow_ordinary_users, Some(true));
        assert!(payload.public_base_url.is_none());
    }
}
