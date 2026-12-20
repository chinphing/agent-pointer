use crate::channel_monitor::ChannelMonitorHandle;
use pointer_channels::adapters::weixin::ilink_client::WeixinCredentials;
use pointer_channels::adapters::weixin::qr_login::{QrLoginSession, QrLoginState};
use pointer_channels::config::{
    account_runtime_connected, load_global_settings, save_global_settings, ChannelsConfig,
    OwnerId,
};
use pointer_channels::credentials::load_encrypted_json;
use pointer_channels::registration::{ChannelRegistrationState, RegistrationSession};
use pointer_channels::ChannelGateway;
use serde::Serialize;
use std::sync::Arc;
use tauri::State;

/// Desktop is the single-user local-admin surface; legacy channel data is
/// migrated into this owner.
fn desktop_owner() -> OwnerId {
    OwnerId::local_admin()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelsStatusResponse {
    pub channels: Vec<ChannelStatusItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStatusItem {
    pub channel: String,
    pub account_id: String,
    pub enabled: bool,
    pub connected: bool,
    pub webhook_url: String,
}

fn build_status(owner: &OwnerId, cfg: &ChannelsConfig) -> ChannelsStatusResponse {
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
                connected: account_runtime_connected(owner, channel, account_id, account),
                webhook_url: cfg.webhook_url(channel, account_id),
            });
        }
    }
    ChannelsStatusResponse { channels }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelGlobalSettingsView {
    pub public_base_url: String,
    pub allow_ordinary_users: bool,
    pub is_admin: bool,
    pub can_manage_channels: bool,
}

fn global_settings_view(
    settings: pointer_channels::config::ChannelGlobalSettings,
) -> ChannelGlobalSettingsView {
    ChannelGlobalSettingsView {
        public_base_url: settings.public_base_url,
        allow_ordinary_users: settings.allow_ordinary_users,
        is_admin: true,
        can_manage_channels: true,
    }
}

#[tauri::command]
pub fn get_channel_global_settings() -> Result<ChannelGlobalSettingsView, String> {
    let settings =
        load_global_settings().map_err(|e| format!("加载通道全局设置失败: {e:#}"))?;
    Ok(global_settings_view(settings))
}

#[tauri::command]
pub fn update_channel_global_settings(
    allow_ordinary_users: Option<bool>,
    public_base_url: Option<String>,
) -> Result<ChannelGlobalSettingsView, String> {
    let mut settings =
        load_global_settings().map_err(|e| format!("加载通道全局设置失败: {e:#}"))?;
    if let Some(allow) = allow_ordinary_users {
        settings.allow_ordinary_users = allow;
    }
    if let Some(base) = public_base_url {
        settings.public_base_url = base;
    }
    save_global_settings(&settings).map_err(|e| format!("保存通道全局设置失败: {e:#}"))?;
    Ok(global_settings_view(settings))
}

#[tauri::command]
pub fn get_channels_config(
    gateway: State<'_, Arc<ChannelGateway>>,
) -> Result<ChannelsConfig, String> {
    Ok(gateway.config_for(&desktop_owner()))
}

#[tauri::command]
pub fn update_channels_config(
    gateway: State<'_, Arc<ChannelGateway>>,
    monitors: State<'_, Arc<ChannelMonitorHandle>>,
    cfg: ChannelsConfig,
    restart_monitors: Option<bool>,
) -> Result<(), String> {
    let owner = desktop_owner();
    if restart_monitors.unwrap_or(false) {
        gateway
            .update_config_and_restart(&owner, cfg, monitors.supervisor().as_ref())
            .map_err(|e| format!("保存通道配置失败: {e:#}"))?;
        log::info!("channel monitors restarted after explicit connect");
    } else {
        gateway
            .update_config(&owner, cfg)
            .map_err(|e| format!("保存通道配置失败: {e:#}"))?;
    }
    Ok(())
}

#[tauri::command]
pub fn list_channel_status(
    gateway: State<'_, Arc<ChannelGateway>>,
) -> Result<ChannelsStatusResponse, String> {
    let owner = desktop_owner();
    let cfg = gateway.config_for(&owner);
    Ok(build_status(&owner, &cfg))
}

#[tauri::command]
pub fn get_channel_webhook_url(
    gateway: State<'_, Arc<ChannelGateway>>,
    channel: String,
    account_id: String,
) -> Result<String, String> {
    let cfg = gateway.config_for(&desktop_owner());
    Ok(cfg.webhook_url(&channel, &account_id))
}

#[tauri::command]
pub async fn start_weixin_login(
    qr: State<'_, Arc<QrLoginState>>,
    account_id: String,
) -> Result<QrLoginSession, String> {
    qr.start(&desktop_owner(), &account_id)
        .await
        .map_err(|e| format!("微信扫码登录启动失败: {e:#}"))
}

#[tauri::command]
pub async fn get_weixin_login_status(
    qr: State<'_, Arc<QrLoginState>>,
    account_id: String,
) -> Result<Option<QrLoginSession>, String> {
    Ok(qr.get(&desktop_owner(), &account_id).await)
}

#[tauri::command]
pub fn has_weixin_credentials(account_id: String) -> Result<bool, String> {
    let creds = load_encrypted_json::<WeixinCredentials>(
        &desktop_owner(),
        "weixin",
        &account_id,
    )
    .map_err(|e| format!("读取微信凭证失败: {e:#}"))?;
    Ok(creds.is_some())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingPendingResponse {
    pub pending: Vec<PairingPendingItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingPendingItem {
    pub code: String,
    pub sender_id: String,
    pub issued_at: i64,
}

#[tauri::command]
pub fn approve_channel_pairing(
    gateway: State<'_, Arc<ChannelGateway>>,
    channel: String,
    account_id: String,
    code: String,
) -> Result<(), String> {
    log::info!(
        "pairing approve request channel={channel} account={account_id} code={}",
        code.trim()
    );
    let ok = gateway
        .pairing
        .approve(&desktop_owner(), &channel, &account_id, &code)
        .map_err(|e| format!("配对审批失败: {e:#}"))?;
    if ok {
        Ok(())
    } else {
        Err("配对码无效或已过期（请确认点击了正确通道的批准按钮，或使用最新收到的配对码）".into())
    }
}

#[tauri::command]
pub async fn start_channel_registration(
    registration: State<'_, Arc<ChannelRegistrationState>>,
    channel: String,
    account_id: String,
) -> Result<RegistrationSession, String> {
    registration
        .start(&desktop_owner(), &channel, &account_id)
        .await
        .map_err(|e| format!("{channel} 扫码注册启动失败: {e:#}"))
}

#[tauri::command]
pub async fn get_channel_registration_status(
    registration: State<'_, Arc<ChannelRegistrationState>>,
    channel: String,
    account_id: String,
) -> Result<Option<RegistrationSession>, String> {
    Ok(registration
        .get(&desktop_owner(), &channel, &account_id)
        .await)
}

#[tauri::command]
pub fn list_channel_pairing_pending(
    gateway: State<'_, Arc<ChannelGateway>>,
    channel: String,
    account_id: String,
) -> Result<PairingPendingResponse, String> {
    let pending = gateway
        .pairing
        .list_pending(&desktop_owner(), &channel, &account_id)
        .into_iter()
        .map(|(code, sender_id, issued_at)| PairingPendingItem {
            code,
            sender_id,
            issued_at,
        })
        .collect();
    Ok(PairingPendingResponse { pending })
}
