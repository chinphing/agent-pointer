use anyhow::Result;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Pointer user who owns a channel account / its credentials and delivery binding.
///
/// Empty owner ids are rejected by the storage layer; legacy unscoped data is
/// migrated explicitly to an owner instead of being served implicitly.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct OwnerId(pub String);

impl OwnerId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        self.0.trim()
    }

    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    /// Owner used by the single-user desktop/local-admin surface.
    pub fn local_admin() -> Self {
        Self("local-admin".into())
    }

    /// Channel owner for the desktop surface: the current logged-in Pointer
    /// user id, falling back to `local-admin` only when no identity exists
    /// (standalone builds resolve to `local` via `owner_user_id`).
    pub fn desktop(auth: &pointer_core::platform_auth::PlatformAuthManager) -> Self {
        pointer_core::platform_auth::owner_user_id(auth)
            .map(Self::new)
            .unwrap_or_else(Self::local_admin)
    }

    /// Filesystem-safe, collision-free encoding for owner-scoped paths.
    pub fn path_segment(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.as_str().as_bytes())
    }

    /// Reverse of [`Self::path_segment`] for owner segments embedded in
    /// scoped IM conversation ids.
    pub fn from_path_segment(segment: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(segment).ok()?;
        let raw = String::from_utf8(bytes).ok()?;
        let raw = raw.trim();
        if raw.is_empty() {
            None
        } else {
            Some(Self(raw.to_string()))
        }
    }
}

/// Canonical identity for one owner's channel account. Entry points resolve
/// this once; below the entry point we pass owner + channel + account together
/// instead of a bare `(channel, account_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedAccountKey {
    pub owner: OwnerId,
    pub channel: String,
    pub account_id: String,
}

impl ScopedAccountKey {
    pub fn new(owner: OwnerId, channel: impl Into<String>, account_id: impl Into<String>) -> Self {
        Self {
            owner,
            channel: channel.into(),
            account_id: account_id.into(),
        }
    }

    pub fn namespace(&self) -> String {
        format!(
            "{}:{}:{}",
            self.owner.path_segment(),
            self.channel,
            self.account_id
        )
    }
}

/// Deployment-wide channel settings. These are shared by all owners and are
/// writable only by an administrator.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChannelGlobalSettings {
    #[serde(default)]
    pub public_base_url: String,
    #[serde(default)]
    pub allow_ordinary_users: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImOutboundConfig {
    /// Push assistant text to IM after each model round completes.
    #[serde(default = "default_true", rename = "sendIntermediateText")]
    pub send_intermediate_text: bool,
    /// Push tool *invocation* lines to IM (`running` / `pending` only).
    /// Success / failure statuses are never pushed (too noisy next to final replies).
    #[serde(default = "default_true", rename = "sendToolCalls")]
    pub send_tool_calls: bool,
}

impl Default for ImOutboundConfig {
    fn default() -> Self {
        Self {
            send_intermediate_text: true,
            send_tool_calls: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelsMeta {
    #[serde(default)]
    pub public_base_url: String,
    #[serde(default)]
    pub session_reset: SessionResetConfig,
    #[serde(default, rename = "imOutbound")]
    pub im_outbound: ImOutboundConfig,
}

impl Default for ChannelsMeta {
    fn default() -> Self {
        Self {
            public_base_url: String::new(),
            session_reset: SessionResetConfig::default(),
            im_outbound: ImOutboundConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicAgentsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true", rename = "dmCreateAgent")]
    pub dm_create_agent: bool,
    #[serde(default = "default_true", rename = "groupEnabled")]
    pub group_enabled: bool,
    #[serde(default, rename = "adminUsers")]
    pub admin_users: Vec<String>,
}

impl Default for DynamicAgentsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dm_create_agent: true,
            group_enabled: true,
            admin_users: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChannelAccountConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_connection_mode")]
    pub connection_mode: String,
    // Feishu / generic
    #[serde(default, rename = "appId")]
    pub app_id: String,
    #[serde(default, rename = "appSecret")]
    pub app_secret: String,
    #[serde(default, rename = "encryptKey")]
    pub encrypt_key: String,
    #[serde(default, rename = "verificationToken")]
    pub verification_token: String,
    // DingTalk
    #[serde(default, rename = "clientId")]
    pub client_id: String,
    #[serde(default, rename = "clientSecret")]
    pub client_secret: String,
    // WeCom
    #[serde(default, rename = "corpId")]
    pub corp_id: String,
    #[serde(default, rename = "agentId")]
    pub agent_id: String,
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub token: String,
    #[serde(default, rename = "encodingAesKey")]
    pub encoding_aes_key: String,
    /// WeCom Bot mode (WebSocket)
    #[serde(default, rename = "botId")]
    pub bot_id: String,
    #[serde(default, rename = "websocketUrl")]
    pub websocket_url: String,
    // Policies
    #[serde(default = "default_pairing")]
    pub dm_policy: String,
    #[serde(default = "default_allowlist")]
    pub group_policy: String,
    #[serde(default = "default_true")]
    pub require_mention: bool,
    #[serde(default)]
    pub allow_from: Vec<String>,
    #[serde(default, rename = "groupAllowFrom")]
    pub group_allow_from: Vec<String>,
    #[serde(default, rename = "dynamicAgents")]
    pub dynamic_agents: DynamicAgentsConfig,
    /// Legacy per-account field; migrated to `meta.sessionReset` on load.
    #[serde(default, rename = "sessionReset", skip_serializing)]
    session_reset_legacy: SessionResetConfig,
    /// Optional "home channel" recipient for Run → IM delivery (cron / HTTP runs
    /// / webhook). When a deliver spec uses just the channel name (e.g.
    /// `"feishu"`) or `"all"`, the delivery hook routes the final reply to this
    /// recipient. Empty = no home channel for this account (callers must use
    /// an explicit `"<channel>:<recipient>"` spec).
    ///
    /// Product: one binding per channel account. DMs auto-update this to the
    /// last private-chat peer (see `ChannelGateway::set_home_binding_from_dm`).
    #[serde(default, rename = "homeRecipientId")]
    pub home_recipient_id: String,
    /// Whether `home_recipient_id` refers to a group chat (true) or a DM (false).
    /// Drives `conversation_key` construction (`<channel>:group:<id>` vs
    /// `<channel>:dm:<id>`) in the delivery resolver.
    #[serde(default, rename = "homeIsGroup")]
    pub home_is_group: bool,
    /// Cached display name for the bound peer (e.g. DingTalk `senderNick`).
    /// Empty when unknown; used only for UI labels.
    #[serde(default, rename = "homeDisplayName")]
    pub home_display_name: String,
    /// The channel owner's own private-chat sender id (e.g. Feishu open_id).
    /// Only this sender's DM session maps to the Pointer owner account; other
    /// senders keep their own isolated sessions. Empty = no owner mapping.
    #[serde(default, rename = "ownerSenderId")]
    pub owner_sender_id: String,
    /// Opaque per-account webhook route token. New webhook URLs use
    /// `/webhooks/<channel>/<webhookToken>` and never expose owner/account ids.
    #[serde(default, rename = "webhookToken")]
    pub webhook_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionResetConfig {
    /// Auto-reset session after this many minutes without messages. `0` = disabled; omitted = 60.
    #[serde(default, rename = "idleMinutes")]
    pub idle_minutes: Option<u32>,
}

impl SessionResetConfig {
    pub fn effective_idle_minutes(&self) -> u32 {
        match self.idle_minutes {
            Some(0) => 0,
            Some(m) => m,
            None => default_idle_minutes(),
        }
    }
}

fn default_idle_minutes() -> u32 {
    60
}

fn default_true() -> bool {
    true
}
fn default_connection_mode() -> String {
    "websocket".into()
}
fn default_pairing() -> String {
    "pairing".into()
}
fn default_allowlist() -> String {
    "allowlist".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ChannelsConfig {
    #[serde(default)]
    pub meta: ChannelsMeta,
    #[serde(default)]
    pub feishu: HashMap<String, ChannelAccountConfig>,
    #[serde(default)]
    pub dingtalk: HashMap<String, ChannelAccountConfig>,
    #[serde(default)]
    pub wecom: HashMap<String, ChannelAccountConfig>,
    #[serde(default)]
    pub weixin: HashMap<String, ChannelAccountConfig>,
}

impl ChannelsConfig {
    pub fn account<'a>(
        &'a self,
        channel: &str,
        account_id: &str,
    ) -> Option<&'a ChannelAccountConfig> {
        match channel {
            "feishu" => self.feishu.get(account_id),
            "dingtalk" => self.dingtalk.get(account_id),
            "wecom" => self.wecom.get(account_id),
            "weixin" => self.weixin.get(account_id),
            _ => None,
        }
    }

    pub fn account_mut<'a>(
        &'a mut self,
        channel: &str,
        account_id: &str,
    ) -> Option<&'a mut ChannelAccountConfig> {
        match channel {
            "feishu" => self.feishu.get_mut(account_id),
            "dingtalk" => self.dingtalk.get_mut(account_id),
            "wecom" => self.wecom.get_mut(account_id),
            "weixin" => self.weixin.get_mut(account_id),
            _ => None,
        }
    }

    /// Find the account that owns a webhook route token.
    pub fn find_by_webhook_token<'a>(
        &'a self,
        channel: &str,
        token: &str,
    ) -> Option<(&'a String, &'a ChannelAccountConfig)> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        let mut iter: Box<dyn Iterator<Item = (&String, &ChannelAccountConfig)>> = match channel {
            "feishu" => Box::new(self.feishu.iter()),
            "dingtalk" => Box::new(self.dingtalk.iter()),
            "wecom" => Box::new(self.wecom.iter()),
            "weixin" => Box::new(self.weixin.iter()),
            _ => return None,
        };
        iter.find(|(_, a)| !a.webhook_token.is_empty() && a.webhook_token == token)
    }

    /// New webhook URL: `/webhooks/<channel>/<webhookToken>`.
    /// The token is opaque; owner/account ids never appear in the public path.
    pub fn webhook_url(&self, channel: &str, account_id: &str) -> String {
        let token = self
            .account(channel, account_id)
            .map(|a| a.webhook_token.trim())
            .unwrap_or("");
        if token.is_empty() {
            return String::new();
        }
        let base = resolve_im_public_base_url()
            .or_else(|| {
                let meta = self.meta.public_base_url.trim().trim_end_matches('/');
                if meta.is_empty() {
                    None
                } else {
                    Some(meta.to_string())
                }
            })
            .unwrap_or_default();
        if base.is_empty() {
            return format!("/webhooks/{channel}/{token}");
        }
        format!("{base}/webhooks/{channel}/{token}")
    }
}

fn owner_config_dir(owner: &OwnerId) -> Result<PathBuf> {
    let dir = pointer_core::storage::app_data_dir()?
        .join("channels")
        .join(owner.path_segment());
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }
    Ok(dir)
}

fn config_path(owner: &OwnerId) -> Result<PathBuf> {
    Ok(owner_config_dir(owner)?.join("channels_config.json"))
}

/// Legacy pre-isolation global config path. Only read by the explicit
/// migration helper; normal reads/writes always go through an [`OwnerId`].
pub fn legacy_config_path() -> Result<PathBuf> {
    Ok(pointer_core::storage::app_data_dir()?.join("channels_config.json"))
}

fn global_settings_path() -> Result<PathBuf> {
    Ok(pointer_core::storage::app_data_dir()?.join("channel_global.json"))
}

fn load_global_settings_from(path: &Path) -> Result<ChannelGlobalSettings> {
    if !path.exists() {
        return Ok(ChannelGlobalSettings::default());
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

fn save_global_settings_to(path: &Path, settings: &ChannelGlobalSettings) -> Result<()> {
    let mut settings = settings.clone();
    if is_placeholder_url(&settings.public_base_url) {
        settings.public_base_url.clear();
    }
    fs::write(path, serde_json::to_string_pretty(&settings)?)?;
    Ok(())
}

pub fn load_global_settings() -> Result<ChannelGlobalSettings> {
    let path = global_settings_path()?;
    load_global_settings_from(&path)
}

pub fn save_global_settings(settings: &ChannelGlobalSettings) -> Result<()> {
    let path = global_settings_path()?;
    save_global_settings_to(&path, settings)
}

fn prefer_connection_mode(channel: &str, account: &mut ChannelAccountConfig) -> bool {
    if account.connection_mode.is_empty() {
        account.connection_mode = default_connection_mode();
        return false;
    }
    if account.connection_mode != "webhook" {
        return false;
    }
    match channel {
        "feishu" | "dingtalk" => {
            log::info!("channel {channel}: prefer websocket over saved webhook mode");
            account.connection_mode = default_connection_mode();
            true
        }
        "wecom" => {
            let ws_ready = !account.bot_id.trim().is_empty() && !account.secret.trim().is_empty();
            let webhook_only = !account.corp_id.trim().is_empty()
                && !account.agent_id.trim().is_empty()
                && !account.token.trim().is_empty()
                && !account.encoding_aes_key.trim().is_empty()
                && !ws_ready;
            if webhook_only {
                return false;
            }
            log::info!("wecom: prefer websocket (bot credentials or incomplete webhook setup)");
            account.connection_mode = default_connection_mode();
            true
        }
        _ => false,
    }
}

fn is_placeholder_credential(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return true;
    }
    let lower = v.to_lowercase();
    const EXACT: &[&str] = &["xxx", "cli_xxx", "test_encrypt_key", "test", "placeholder"];
    if EXACT.contains(&lower.as_str()) {
        return true;
    }
    lower.ends_with("_xxx")
}

fn is_placeholder_url(value: &str) -> bool {
    let lower = value.trim().to_lowercase();
    lower.contains("your-ngrok")
        || lower.contains("example.com")
        || lower.contains("pointer.example")
}

fn clear_if_placeholder(value: &mut String) -> bool {
    if is_placeholder_credential(value) {
        value.clear();
        true
    } else {
        false
    }
}

fn sanitize_account(account: &mut ChannelAccountConfig) -> bool {
    let mut changed = false;
    changed |= clear_if_placeholder(&mut account.app_id);
    changed |= clear_if_placeholder(&mut account.app_secret);
    changed |= clear_if_placeholder(&mut account.encrypt_key);
    changed |= clear_if_placeholder(&mut account.verification_token);
    changed |= clear_if_placeholder(&mut account.client_id);
    changed |= clear_if_placeholder(&mut account.client_secret);
    changed |= clear_if_placeholder(&mut account.corp_id);
    changed |= clear_if_placeholder(&mut account.agent_id);
    changed |= clear_if_placeholder(&mut account.secret);
    changed |= clear_if_placeholder(&mut account.token);
    changed |= clear_if_placeholder(&mut account.encoding_aes_key);
    changed |= clear_if_placeholder(&mut account.bot_id);
    changed |= clear_if_placeholder(&mut account.websocket_url);
    changed
}

pub(crate) fn generate_webhook_token() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(32)
        .map(char::from)
        .collect()
}

fn ensure_webhook_token(account: &mut ChannelAccountConfig) -> bool {
    if !account.webhook_token.trim().is_empty() {
        return false;
    }
    account.webhook_token = generate_webhook_token();
    true
}

fn sanitize_config(cfg: &mut ChannelsConfig) -> bool {
    let mut changed = false;
    for account in cfg.feishu.values_mut() {
        changed |= sanitize_account(account);
    }
    for account in cfg.dingtalk.values_mut() {
        changed |= sanitize_account(account);
    }
    for account in cfg.wecom.values_mut() {
        changed |= sanitize_account(account);
    }
    for account in cfg.weixin.values_mut() {
        changed |= sanitize_account(account);
    }
    if is_placeholder_url(&cfg.meta.public_base_url) {
        cfg.meta.public_base_url.clear();
        changed = true;
    }
    changed
}

fn migrate_session_reset(cfg: &mut ChannelsConfig) -> bool {
    if cfg.meta.session_reset.idle_minutes.is_some() {
        return false;
    }
    for accounts in [
        &cfg.feishu,
        &cfg.dingtalk,
        &cfg.wecom,
        &cfg.weixin,
    ] {
        for account in accounts.values() {
            if let Some(m) = account.session_reset_legacy.idle_minutes {
                cfg.meta.session_reset.idle_minutes = Some(m);
                return true;
            }
        }
    }
    false
}

fn normalize_config(cfg: &mut ChannelsConfig) -> bool {
    let mut migrated = false;
    for account in cfg.feishu.values_mut() {
        migrated |= prefer_connection_mode("feishu", account);
        migrated |= ensure_webhook_token(account);
    }
    for account in cfg.dingtalk.values_mut() {
        migrated |= prefer_connection_mode("dingtalk", account);
        migrated |= ensure_webhook_token(account);
    }
    for account in cfg.wecom.values_mut() {
        migrated |= prefer_connection_mode("wecom", account);
        migrated |= ensure_webhook_token(account);
    }
    for account in cfg.weixin.values_mut() {
        migrated |= ensure_webhook_token(account);
    }
    migrated |= migrate_session_reset(cfg);
    migrated
}

/// Load every owner-scoped config directory under `app_data_dir/channels`.
/// Used by the gateway at startup and when monitors are restarted.
pub fn load_all_owner_configs() -> Result<Vec<(OwnerId, ChannelsConfig)>> {
    let root = pointer_core::storage::app_data_dir()?.join("channels");
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.path().is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        let Ok(bytes) = URL_SAFE_NO_PAD.decode(name.as_bytes()) else {
            log::warn!("channels config: skip undecodable owner dir={name}");
            continue;
        };
        let Ok(owner_str) = String::from_utf8(bytes) else {
            log::warn!("channels config: skip non-utf8 owner dir={name}");
            continue;
        };
        let owner = OwnerId::new(owner_str);
        let cfg = load_channels_config(&owner)?;
        out.push((owner, cfg));
    }
    Ok(out)
}

pub fn load_channels_config(owner: &OwnerId) -> Result<ChannelsConfig> {
    if owner.is_empty() {
        anyhow::bail!("channels config owner is empty");
    }
    let path = config_path(owner)?;
    if !path.exists() {
        return Ok(ChannelsConfig::default());
    }
    let raw = fs::read_to_string(&path)?;
    let mut cfg: ChannelsConfig = serde_json::from_str(&raw).unwrap_or_default();
    let mut changed = sanitize_config(&mut cfg);
    changed |= normalize_config(&mut cfg);
    if changed {
        if let Err(e) = save_channels_config(owner, &cfg) {
            log::warn!("failed to persist channels config cleanup owner={}: {e:#}", owner.as_str());
        }
    }
    Ok(cfg)
}

/// One-time migration of the pre-isolation global config into an owner.
/// Returns true when a legacy file was moved.
pub fn migrate_legacy_config_to(owner: &OwnerId) -> Result<bool> {
    let root = pointer_core::storage::app_data_dir()?;
    migrate_legacy_config_at(owner, &root)
}

/// Move an owner-scoped config file to another owner when the target does not
/// exist yet. Used on desktop to follow the logged-in user id after the
/// earlier `local-admin` migration.
pub fn migrate_owner_config_to(from: &OwnerId, to: &OwnerId) -> Result<bool> {
    let root = pointer_core::storage::app_data_dir()?;
    migrate_owner_config_at(from, to, &root)
}

fn migrate_owner_config_at(from: &OwnerId, to: &OwnerId, root: &Path) -> Result<bool> {
    if from.is_empty() || to.is_empty() {
        anyhow::bail!("migrate owner channels config owner is empty");
    }
    if from == to {
        return Ok(false);
    }
    let source = root
        .join("channels")
        .join(from.path_segment())
        .join("channels_config.json");
    if !source.exists() {
        return Ok(false);
    }
    let target_dir = root.join("channels").join(to.path_segment());
    let target = target_dir.join("channels_config.json");
    if target.exists() {
        return Ok(false);
    }
    fs::create_dir_all(&target_dir)?;
    move_file(&source, &target)?;
    log::info!(
        "channels config migrated owner={} -> owner={}",
        from.as_str(),
        to.as_str()
    );
    Ok(true)
}

fn move_file(source: &Path, target: &Path) -> Result<()> {
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(source, target)?;
            fs::remove_file(source)?;
            Ok(())
        }
    }
}

fn migrate_legacy_config_at(owner: &OwnerId, root: &Path) -> Result<bool> {
    if owner.is_empty() {
        anyhow::bail!("migrate legacy channels config owner is empty");
    }
    let owner_dir = root.join("channels").join(owner.path_segment());
    let target = owner_dir.join("channels_config.json");
    if target.exists() {
        return Ok(false);
    }
    let legacy = root.join("channels_config.json");
    if !legacy.exists() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&legacy)?;
    let mut cfg: ChannelsConfig = serde_json::from_str(&raw).unwrap_or_default();
    sanitize_config(&mut cfg);
    normalize_config(&mut cfg);
    let legacy_public_base_url = cfg.meta.public_base_url.trim().to_string();
    fs::create_dir_all(&owner_dir)?;
    fs::write(&target, serde_json::to_string_pretty(&cfg)?)?;
    if !legacy_public_base_url.is_empty() && !is_placeholder_url(&legacy_public_base_url) {
        let global_path = root.join("channel_global.json");
        if let Ok(mut global) = load_global_settings_from(&global_path) {
            if global.public_base_url.trim().is_empty() {
                global.public_base_url = legacy_public_base_url;
                if let Err(e) = save_global_settings_to(&global_path, &global) {
                    log::warn!(
                        "failed to migrate legacy publicBaseUrl to global channel settings: {e:#}"
                    );
                }
            }
        }
    }
    let migrated = legacy.with_extension("json.migrated");
    let _ = fs::rename(&legacy, &migrated);
    log::info!(
        "channels config migrated legacy file to owner={} archived={}",
        owner.as_str(),
        migrated.display()
    );
    Ok(true)
}

/// Prefer `POINTER_SERVER_PUBLIC_URL`, then global channel settings, then legacy meta.
pub fn resolve_im_public_base_url() -> Option<String> {
    if let Some(u) = pointer_core::media::public_download_base_url() {
        return Some(u);
    }
    if let Ok(global) = load_global_settings() {
        let base = global.public_base_url.trim().trim_end_matches('/');
        if !base.is_empty() && !is_placeholder_url(base) {
            return Some(base.to_string());
        }
    }
    if let Ok(path) = legacy_config_path() {
        if path.exists() {
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Ok(cfg) = serde_json::from_str::<ChannelsConfig>(&raw) {
                    let base = cfg.meta.public_base_url.trim().trim_end_matches('/');
                    if !base.is_empty() && !is_placeholder_url(base) {
                        return Some(base.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn save_channels_config(owner: &OwnerId, cfg: &ChannelsConfig) -> Result<()> {
    if owner.is_empty() {
        anyhow::bail!("channels config owner is empty");
    }
    let path = config_path(owner)?;
    let mut cfg = cfg.clone();
    sanitize_config(&mut cfg);
    normalize_config(&mut cfg);
    let raw = serde_json::to_string_pretty(&cfg)?;
    fs::write(path, raw)?;
    Ok(())
}

/// Whether the channel monitor is actively connected (runtime state).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn im_outbound_defaults() {
        let cfg: ImOutboundConfig = serde_json::from_str("{}").unwrap();
        assert!(cfg.send_intermediate_text);
        assert!(cfg.send_tool_calls);
    }

    #[test]
    fn session_reset_defaults_to_one_hour() {
        assert_eq!(SessionResetConfig::default().effective_idle_minutes(), 60);
        assert_eq!(
            SessionResetConfig {
                idle_minutes: Some(0)
            }
            .effective_idle_minutes(),
            0
        );
        assert_eq!(
            SessionResetConfig {
                idle_minutes: Some(30)
            }
            .effective_idle_minutes(),
            30
        );
    }

    #[test]
    fn dynamic_agents_config_defaults() {
        let cfg: DynamicAgentsConfig = serde_json::from_str("{}").unwrap();
        assert!(!cfg.enabled);
        assert!(cfg.dm_create_agent);
        assert!(cfg.group_enabled);
        assert!(cfg.admin_users.is_empty());
    }

    #[test]
    fn owner_sender_id_roundtrips_camel_case() {
        let cfg: ChannelAccountConfig =
            serde_json::from_str(r#"{"ownerSenderId":"ou_owner"}"#).unwrap();
        assert_eq!(cfg.owner_sender_id, "ou_owner");
        let value = serde_json::to_value(&cfg).unwrap();
        assert_eq!(value["ownerSenderId"], "ou_owner");
    }

    #[test]
    fn migrate_legacy_config_copies_public_base_url_to_global_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut legacy = ChannelsConfig::default();
        legacy.meta.public_base_url = "https://im.acme.internal".to_string();
        fs::write(
            dir.path().join("channels_config.json"),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let owner = OwnerId::local_admin();
        assert!(migrate_legacy_config_at(&owner, dir.path()).unwrap());
        assert!(!dir.path().join("channels_config.json").exists());
        assert_eq!(
            load_global_settings_from(&dir.path().join("channel_global.json"))
                .unwrap()
                .public_base_url,
            "https://im.acme.internal"
        );
        let target = dir
            .path()
            .join("channels")
            .join(owner.path_segment())
            .join("channels_config.json");
        let migrated: ChannelsConfig =
            serde_json::from_str(&fs::read_to_string(target).unwrap()).unwrap();
        assert_eq!(
            migrated.meta.public_base_url,
            "https://im.acme.internal"
        );
    }

    #[test]
    fn owner_path_segment_roundtrips_and_keeps_lossy_aliases_apart() {
        let a = OwnerId::new("alice@x");
        let b = OwnerId::new("alice_x");
        assert_ne!(a.path_segment(), b.path_segment());
        assert_eq!(
            OwnerId::from_path_segment(&a.path_segment()),
            Some(OwnerId::new("alice@x"))
        );
        assert_eq!(OwnerId::from_path_segment(""), None);
        assert_eq!(OwnerId::from_path_segment("not-base64!!"), None);
    }

    #[test]
    fn scoped_account_key_namespace_is_owner_specific() {
        let a = ScopedAccountKey::new(OwnerId::new("u1"), "feishu", "default");
        let b = ScopedAccountKey::new(OwnerId::new("u2"), "feishu", "default");
        assert_ne!(a.namespace(), b.namespace());
        assert!(a.namespace().contains(&OwnerId::new("u1").path_segment()));
    }

    #[test]
    fn desktop_owner_follows_logged_in_platform_user() {
        let auth = pointer_core::platform_auth::PlatformAuthManager::new();
        let session: pointer_core::platform_auth::PlatformSession = serde_json::from_str(
            r#"{"access_token":"t","refresh_token":"","expires_at":9999999999,"agent_id":"","user":{"id":"0ceff437d7ba6420a5d7a38e24bf92a8"}}"#,
        )
        .unwrap();
        auth.set_partner_session(session);
        assert_eq!(
            OwnerId::desktop(&auth),
            OwnerId::new("0ceff437d7ba6420a5d7a38e24bf92a8")
        );
    }

    #[test]
    fn migrate_owner_config_moves_local_admin_config_to_logged_in_owner() {
        let dir = tempfile::tempdir().unwrap();
        let from = OwnerId::local_admin();
        let to = OwnerId::new("0ceff437d7ba6420a5d7a38e24bf92a8");
        let source_dir = dir.path().join("channels").join(from.path_segment());
        fs::create_dir_all(&source_dir).unwrap();
        let mut cfg = ChannelsConfig::default();
        cfg.meta.public_base_url = "https://im.acme.internal".to_string();
        fs::write(
            source_dir.join("channels_config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        assert!(migrate_owner_config_at(&from, &to, dir.path()).unwrap());
        assert!(!source_dir.join("channels_config.json").exists());
        let target = dir
            .path()
            .join("channels")
            .join(to.path_segment())
            .join("channels_config.json");
        let migrated: ChannelsConfig =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(migrated.meta.public_base_url, "https://im.acme.internal");

        // Idempotent once the source is gone.
        assert!(!migrate_owner_config_at(&from, &to, dir.path()).unwrap());
    }

    #[test]
    fn migrate_owner_config_does_not_overwrite_existing_target() {
        let dir = tempfile::tempdir().unwrap();
        let from = OwnerId::local_admin();
        let to = OwnerId::new("u1");
        let source_dir = dir.path().join("channels").join(from.path_segment());
        let target_dir = dir.path().join("channels").join(to.path_segment());
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let mut source_cfg = ChannelsConfig::default();
        source_cfg.meta.public_base_url = "https://source".to_string();
        let mut target_cfg = ChannelsConfig::default();
        target_cfg.meta.public_base_url = "https://target".to_string();
        fs::write(
            source_dir.join("channels_config.json"),
            serde_json::to_string(&source_cfg).unwrap(),
        )
        .unwrap();
        fs::write(
            target_dir.join("channels_config.json"),
            serde_json::to_string(&target_cfg).unwrap(),
        )
        .unwrap();

        assert!(!migrate_owner_config_at(&from, &to, dir.path()).unwrap());
        let kept: ChannelsConfig =
            serde_json::from_str(&fs::read_to_string(target_dir.join("channels_config.json")).unwrap())
                .unwrap();
        assert_eq!(kept.meta.public_base_url, "https://target");
        assert!(source_dir.join("channels_config.json").exists());
    }
}

pub fn account_runtime_connected(
    owner: &OwnerId,
    channel: &str,
    account_id: &str,
    account: &ChannelAccountConfig,
) -> bool {
    if !account.enabled {
        return false;
    }
    if matches!(channel, "feishu" | "dingtalk" | "wecom")
        && account.connection_mode != "websocket"
    {
        return false;
    }
    crate::connection_state::is_connected(owner, channel, account_id)
}
