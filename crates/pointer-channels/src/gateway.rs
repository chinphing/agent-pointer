use anyhow::Result;
use parking_lot::RwLock;
use pointer_core::chat_service::AppState;
use pointer_core::process_entry::ProcessEntry;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::adapters::weixin::context_token;
use crate::config::{
    load_all_owner_configs, load_channels_config, migrate_legacy_config_to,
    migrate_owner_config_to, save_channels_config, ChannelAccountConfig, ChannelsConfig, OwnerId,
    ScopedAccountKey,
};
use crate::monitor_supervisor::MonitorSupervisor;
use crate::registration::{apply_registration_session_to_config, RegistrationSession};
use crate::dedup::DedupStore;
use crate::dispatch::DispatchService;
use crate::pairing::PairingStore;
use crate::registry::ChannelRegistry;
use crate::session::conversation_id;
use crate::session_abort::{is_abort_command, ABORT_ACK};
use crate::session_about::{is_about_command, about_text};
use crate::traits::{InboundMessage, OutboundContext};

pub struct ChannelGateway {
    registry: ChannelRegistry,
    configs: RwLock<HashMap<String, ChannelsConfig>>,
    dispatch: DispatchService,
    pub pairing: PairingStore,
    pub dedup: DedupStore,
    core: Arc<AppState>,
}

impl ChannelGateway {
    pub fn new(core: Arc<AppState>, registry: ChannelRegistry) -> Result<Self> {
        pointer_core::tls::ensure_rustls_crypto_provider();
        let is_desktop = core.entry == ProcessEntry::Desktop;
        let legacy_owner = if is_desktop {
            OwnerId::desktop(&core.active_platform_auth())
        } else {
            OwnerId::local_admin()
        };
        let pairing = PairingStore::new();
        if is_desktop && legacy_owner != OwnerId::local_admin() {
            let local_admin = OwnerId::local_admin();
            if let Err(e) = migrate_owner_config_to(&local_admin, &legacy_owner) {
                log::warn!("desktop channels config owner migration failed: {e:#}");
            }
            if let Err(e) = pairing.migrate_owner_to(&local_admin, &legacy_owner) {
                log::warn!("desktop pairing owner migration failed: {e:#}");
            }
            if let Err(e) =
                crate::credentials::migrate_owner_credentials_to(&local_admin, &legacy_owner)
            {
                log::warn!("desktop credentials owner migration failed: {e:#}");
            }
        }
        if let Err(e) = migrate_legacy_config_to(&legacy_owner) {
            log::warn!("legacy channels config migration failed: {e:#}");
        }
        if let Err(e) = pairing.migrate_legacy_to(&legacy_owner) {
            log::warn!("legacy pairing migration failed: {e:#}");
        }
        pairing.load_all()?;
        let mut configs = HashMap::new();
        for (owner, cfg) in load_all_owner_configs().unwrap_or_default() {
            configs.insert(owner.as_str().to_string(), cfg);
        }
        configs
            .entry(legacy_owner.as_str().to_string())
            .or_insert_with(ChannelsConfig::default);
        let migrated = apply_owner_sender_migration(&mut configs, &pairing);
        for owner in migrated {
            if let Some(cfg) = configs.get(owner.as_str()) {
                if let Err(e) = save_channels_config(&owner, cfg) {
                    log::warn!(
                        "owner sender migration save failed owner={}: {e:#}",
                        owner.as_str()
                    );
                }
            }
        }
        Ok(Self {
            registry,
            configs: RwLock::new(configs),
            dispatch: DispatchService::new()?,
            pairing,
            dedup: DedupStore::new(),
            core,
        })
    }

    pub fn registry(&self) -> &ChannelRegistry {
        &self.registry
    }

    /// Desktop channel owner: the current logged-in Pointer user id (falling
    /// back to `local-admin` when no identity is available). `None` on server
    /// entries, where channel config stays per platform user.
    pub fn desktop_owner(&self) -> Option<OwnerId> {
        (self.core.entry == ProcessEntry::Desktop)
            .then(|| OwnerId::desktop(&self.core.active_platform_auth()))
    }

    /// Re-resolve the desktop owner after a login/session restore and move the
    /// legacy `local-admin` config/pairing/credentials to it. Returns the new
    /// owner when the in-memory config map changed and monitors should restart.
    pub fn sync_desktop_owner(&self) -> Result<Option<OwnerId>> {
        if self.core.entry != ProcessEntry::Desktop {
            return Ok(None);
        }
        let owner = OwnerId::desktop(&self.core.active_platform_auth());
        let local_admin = OwnerId::local_admin();
        let mut changed = false;
        if owner != local_admin {
            changed |= migrate_owner_config_to(&local_admin, &owner)?;
            self.pairing.migrate_owner_to(&local_admin, &owner)?;
            crate::credentials::migrate_owner_credentials_to(&local_admin, &owner)?;
        }
        changed |= migrate_legacy_config_to(&owner)?;
        self.pairing.migrate_legacy_to(&owner)?;
        self.pairing.load_all()?;
        if changed {
            let cfg = load_channels_config(&owner)?;
            let mut configs = self.configs.write();
            configs.insert(owner.as_str().to_string(), cfg);
            if owner != local_admin {
                configs.remove(local_admin.as_str());
            }
        }
        Ok(changed.then_some(owner))
    }

    /// Test-only gateway with in-memory pairing state (no app-data writes).
    #[cfg(test)]
    pub fn new_for_test(core: Arc<AppState>, registry: ChannelRegistry) -> Result<Self> {
        pointer_core::tls::ensure_rustls_crypto_provider();
        let mut configs = HashMap::new();
        configs.insert(
            OwnerId::local_admin().as_str().to_string(),
            ChannelsConfig::default(),
        );
        Ok(Self {
            registry,
            configs: RwLock::new(configs),
            dispatch: DispatchService::new()?,
            pairing: PairingStore::new_in_memory(),
            dedup: DedupStore::new(),
            core,
        })
    }

    /// Owner-scoped config snapshot. Never returns another owner's accounts.
    pub fn config_for(&self, owner: &OwnerId) -> ChannelsConfig {
        let key = owner.as_str();
        if let Some(cfg) = self.configs.read().get(key) {
            return cfg.clone();
        }
        match load_channels_config(owner) {
            Ok(cfg) => {
                self.configs
                    .write()
                    .insert(key.to_string(), cfg.clone());
                cfg
            }
            Err(e) => {
                log::warn!(
                    "channels config load failed owner={}: {e:#}",
                    owner.as_str()
                );
                ChannelsConfig::default()
            }
        }
    }

    /// Snapshot of every configured owner (used by monitor startup).
    pub fn configs_snapshot(&self) -> Vec<(OwnerId, ChannelsConfig)> {
        self.configs
            .read()
            .iter()
            .map(|(owner, cfg)| (OwnerId::new(owner.clone()), cfg.clone()))
            .collect()
    }

    /// Resolve a public webhook token to its owner + account. Tokens are
    /// unique enough to act as a route key; platform signature checks remain
    /// the actual authentication.
    pub fn resolve_webhook_token(
        &self,
        channel: &str,
        token: &str,
    ) -> Option<(OwnerId, String, ChannelAccountConfig)> {
        for (owner, cfg) in self.configs_snapshot() {
            if let Some((account_id, account)) = cfg.find_by_webhook_token(channel, token) {
                return Some((owner, account_id.clone(), account.clone()));
            }
        }
        None
    }

    /// Webhook tokens are server-owned routing keys, not user data.
    ///
    /// - Existing accounts keep their persisted token even if the client sends
    ///   a different one.
    /// - New accounts always get a fresh token; a client-supplied value is
    ///   ignored.
    /// - Any token that collides with another owner (or another account in the
    ///   same config) is regenerated, so one owner can never route another
    ///   owner's inbound webhook by guessing/reusing a token.
    fn assign_owner_webhook_tokens(&self, owner: &OwnerId, cfg: &mut ChannelsConfig) {
        let existing = self.config_for(owner);
        let mut used: std::collections::HashSet<String> = self
            .configs
            .read()
            .iter()
            .filter(|(key, _)| key.as_str() != owner.as_str())
            .flat_map(|(_, other)| {
                other
                    .feishu
                    .values()
                    .chain(other.dingtalk.values())
                    .chain(other.wecom.values())
                    .chain(other.weixin.values())
                    .map(|account| account.webhook_token.trim().to_string())
                    .filter(|token| !token.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect();
        for (channel, map) in [
            ("feishu", &mut cfg.feishu),
            ("dingtalk", &mut cfg.dingtalk),
            ("wecom", &mut cfg.wecom),
            ("weixin", &mut cfg.weixin),
        ] {
            for (account_id, account) in map.iter_mut() {
                let existing_token = existing
                    .account(channel, account_id)
                    .map(|a| a.webhook_token.trim().to_string())
                    .filter(|token| !token.is_empty());
                let token = match existing_token {
                    Some(token) => token,
                    None => {
                        account.webhook_token.clear();
                        String::new()
                    }
                };
                if token.is_empty() || used.contains(&token) {
                    let mut fresh = crate::config::generate_webhook_token();
                    while used.contains(&fresh) {
                        fresh = crate::config::generate_webhook_token();
                    }
                    account.webhook_token = fresh.clone();
                    used.insert(fresh);
                } else {
                    account.webhook_token = token.clone();
                    used.insert(token);
                }
            }
        }
    }

    pub fn update_config(&self, owner: &OwnerId, mut cfg: ChannelsConfig) -> Result<()> {
        if owner.is_empty() {
            anyhow::bail!("channels config owner is empty");
        }
        self.assign_owner_webhook_tokens(owner, &mut cfg);
        save_channels_config(owner, &cfg)?;
        self.configs
            .write()
            .insert(owner.as_str().to_string(), cfg);
        Ok(())
    }

    /// Persist the channel account's deliver binding from an inbound **DM**.
    /// Last DM wins (overwrites prior binding). Group chats must not call this.
    /// Returns `Ok(true)` when the stored binding changed.
    pub fn set_home_binding_from_dm(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        recipient_id: &str,
        display_name: Option<&str>,
    ) -> Result<bool> {
        let recipient_id = recipient_id.trim();
        if recipient_id.is_empty() || recipient_id.eq_ignore_ascii_case("unknown") {
            return Ok(false);
        }
        let display_name = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");

        let mut cfg = self.config_for(owner);
        let Some(account) = cfg.account_mut(channel, account_id) else {
            log::warn!(
                "im binding: skip unknown owner={} channel={channel} account={account_id}",
                owner.as_str()
            );
            return Ok(false);
        };

        let same_recipient = account.home_recipient_id.trim() == recipient_id
            && !account.home_is_group;
        let same_name = display_name.is_empty()
            || account.home_display_name.trim() == display_name;
        if same_recipient && same_name {
            return Ok(false);
        }

        account.home_recipient_id = recipient_id.to_string();
        account.home_is_group = false;
        if !display_name.is_empty() {
            account.home_display_name = display_name.to_string();
        }
        self.update_config(owner, cfg)?;
        log::info!(
            "im binding: owner={} channel={channel} account={account_id} recipient={recipient_id} display_name={}",
            owner.as_str(),
            if display_name.is_empty() {
                "(unchanged/empty)"
            } else {
                display_name
            }
        );
        Ok(true)
    }

    /// Bind the owner's own private-chat sender for this channel account.
    /// Only that sender's DM session is mapped to the Pointer owner account.
    pub fn set_owner_sender(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        sender_id: &str,
    ) -> Result<bool> {
        let sender = sender_id.trim();
        if sender.is_empty() || sender.eq_ignore_ascii_case("unknown") {
            return Ok(false);
        }
        let mut cfg = self.config_for(owner);
        let Some(account) = cfg.account_mut(channel, account_id) else {
            return Ok(false);
        };
        if account.owner_sender_id.trim() == sender {
            return Ok(false);
        }
        account.owner_sender_id = sender.to_string();
        self.update_config(owner, cfg)?;
        log::info!(
            "im owner binding: owner={} channel={channel} account={account_id} sender={sender}",
            owner.as_str()
        );
        Ok(true)
    }

    /// Approve a pairing code. The first approved pairing sender becomes the
    /// channel owner's private identity automatically; later approvals never
    /// overwrite an existing owner mapping.
    pub fn approve_pairing(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        code: &str,
    ) -> Result<bool> {
        let ok = self
            .pairing
            .approve(owner, channel, account_id, code)?;
        if !ok {
            return Ok(false);
        }
        let existing_owner = self
            .config_for(owner)
            .account(channel, account_id)
            .map(|account| account.owner_sender_id.clone())
            .unwrap_or_default();
        let sender = self
            .pairing
            .activation(owner, channel, account_id)
            .activated_sender_id;
        if let Some(sender) = owner_sender_to_bind(&existing_owner, sender.as_deref()) {
            self.set_owner_sender(owner, channel, account_id, &sender)?;
        }
        Ok(true)
    }

    pub fn update_config_and_restart(
        self: &Arc<Self>,
        owner: &OwnerId,
        mut cfg: ChannelsConfig,
        supervisor: &MonitorSupervisor,
    ) -> Result<()> {
        if owner.is_empty() {
            anyhow::bail!("channels config owner is empty");
        }
        self.assign_owner_webhook_tokens(owner, &mut cfg);
        save_channels_config(owner, &cfg)?;
        self.configs
            .write()
            .insert(owner.as_str().to_string(), cfg);
        supervisor.restart(Arc::clone(self));
        log::info!(
            "channel config updated and monitors restarted owner={}",
            owner.as_str()
        );
        Ok(())
    }

    pub fn reload_config(&self, owner: &OwnerId) -> Result<()> {
        let cfg = load_channels_config(owner)?;
        self.configs
            .write()
            .insert(owner.as_str().to_string(), cfg);
        Ok(())
    }

    /// Persist QR registration credentials, refresh in-memory config, and restart monitors.
    pub fn persist_registration_and_restart(
        self: &Arc<Self>,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        session: &RegistrationSession,
        supervisor: &MonitorSupervisor,
    ) -> Result<()> {
        let mut cfg = load_channels_config(owner)?;
        if !apply_registration_session_to_config(&mut cfg, channel, account_id, session)? {
            log::warn!(
                "channel registration persist skipped owner={} channel={channel} account={account_id}: missing credentials",
                owner.as_str()
            );
            return Ok(());
        }
        save_channels_config(owner, &cfg)?;
        self.configs
            .write()
            .insert(owner.as_str().to_string(), cfg);
        supervisor.restart(Arc::clone(self));
        log::info!(
            "channel registration persisted and monitors restarted owner={} channel={channel} account={account_id}",
            owner.as_str()
        );
        Ok(())
    }

    /// Manual / API outbound (OpenClaw `openclaw message send --media`).
    pub async fn send_outbound_explicit(
        &self,
        ctx: &OutboundContext,
        text: Option<&str>,
        media_paths: &[String],
    ) -> Result<()> {
        crate::outbound_delivery::deliver_outbound_explicit(self, ctx.clone(), text, media_paths)
            .await
    }

    pub async fn process_inbound(&self, owner: &OwnerId, msg: InboundMessage) -> Result<()> {
        let namespace = ScopedAccountKey::new(
            owner.clone(),
            msg.channel.clone(),
            msg.account_id.clone(),
        )
        .namespace();
        // Claim before dispatch so a redelivery that arrives while this message
        // is still running is dropped instead of queued as a second turn.
        if !self.dedup.claim(&namespace, &msg.dedup_key()) {
            log::info!("channel dedup drop id={}", msg.dedup_key());
            return Ok(());
        }

        let cfg = self.config_for(owner);
        let account = cfg
            .account(&msg.channel, &msg.account_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("account not configured"))?;
        if !account.enabled {
            return Ok(());
        }

        match self.pairing.is_allowed(
            owner,
            &msg.channel,
            &msg.account_id,
            &msg.sender_id,
            &account.dm_policy,
            &account.allow_from,
            msg.is_group,
        ) {
            crate::pairing::PairingDecision::Deny => {
                log::info!(
                    "channel denied owner={} channel={} sender={} is_group={}",
                    owner.as_str(),
                    msg.channel,
                    msg.sender_id,
                    msg.is_group
                );
                return Ok(());
            }
            crate::pairing::PairingDecision::NeedPairing => {
                let (code, issued_at) = self.pairing.issue_code(
                    owner,
                    &msg.channel,
                    &msg.account_id,
                    &msg.sender_id,
                );
                pointer_core::stream_broadcast::broadcast_stream(
                    &pointer_core::models::StreamEvent::ChannelPairingPending {
                        owner_id: owner.as_str().to_string(),
                        channel: msg.channel.clone(),
                        account_id: msg.account_id.clone(),
                        code: code.clone(),
                        sender_id: msg.sender_id.clone(),
                        issued_at,
                    },
                );
                let plugin = self
                    .registry
                    .get(&msg.channel)
                    .ok_or_else(|| anyhow::anyhow!("plugin missing"))?;
                let outbound = OutboundContext {
                    owner: owner.clone(),
                    channel: msg.channel.clone(),
                    account_id: msg.account_id.clone(),
                    conversation_key: msg.conversation_key.clone(),
                    recipient_id: msg.sender_id.clone(),
                    reply_context: msg.reply_context.clone(),
                };
                let approve_label = match msg.channel.as_str() {
                    "weixin" => "微信批准",
                    "wecom" => "企微批准",
                    "feishu" => "飞书批准",
                    "dingtalk" => "钉钉批准",
                    _ => "对应通道批准",
                };
                plugin
                    .outbound
                    .send_text(
                        outbound,
                        &format!(
                            "需要配对。请在 Pointer 设置 → IM 通道 → 配对审批 中点击「{approve_label}」批准后重新发送消息。"
                        ),
                    )
                    .await?;
                self.dedup.mark_seen(&namespace, &msg.dedup_key());
                return Ok(());
            }
            crate::pairing::PairingDecision::Allow => {}
        }

        // Auto-bind last DM peer as this account's deliver home (product: one
        // binding per channel). Groups never update the binding.
        if !msg.is_group {
            if let Err(e) = self.set_home_binding_from_dm(
                owner,
                &msg.channel,
                &msg.account_id,
                &msg.sender_id,
                msg.sender_name.as_deref(),
            ) {
                log::warn!(
                    "im binding: failed owner={} channel={} account={} sender={}: {e:#}",
                    owner.as_str(),
                    msg.channel,
                    msg.account_id,
                    msg.sender_id
                );
            }
        }

        let plugin = self
            .registry
            .get(&msg.channel)
            .ok_or_else(|| anyhow::anyhow!("plugin missing"))?;

        let mut msg = msg;
        self.enrich_weixin_reply_context(owner, &mut msg);

        if is_about_command(&msg.text) {
            let outbound = OutboundContext {
                owner: owner.clone(),
                channel: msg.channel.clone(),
                account_id: msg.account_id.clone(),
                conversation_key: msg.conversation_key.clone(),
                recipient_id: msg.sender_id.clone(),
                reply_context: msg.reply_context.clone(),
            };
            plugin
                .outbound
                .send_text(outbound, &about_text())
                .await?;
            self.dedup.mark_seen(&namespace, &msg.dedup_key());
            return Ok(());
        }

        let conv_id = conversation_id(owner, &msg, Some(&account.dynamic_agents));
        if is_abort_command(&msg.text) {
            self.core.cancel(&conv_id);
            let outbound = OutboundContext {
                owner: owner.clone(),
                channel: msg.channel.clone(),
                account_id: msg.account_id.clone(),
                conversation_key: msg.conversation_key.clone(),
                recipient_id: msg.sender_id.clone(),
                reply_context: msg.reply_context.clone(),
            };
            plugin.outbound.send_text(outbound, ABORT_ACK).await?;
            if let Err(e) = self.core.session_index.touch_im_interaction(&conv_id) {
                log::warn!("channel abort touch interaction failed conv={conv_id}: {e:#}");
            }
            self.dedup.mark_seen(&namespace, &msg.dedup_key());
            log::info!("channel fast abort conv={conv_id}");
            return Ok(());
        }

        // Hermes-style clarify: intercept reply while ask_user is blocking the same turn.
        match self.core.try_resolve_im_ask_user(&conv_id, &msg.text) {
            Ok(true) => {
                if let Err(e) = self.core.session_index.touch_im_interaction(&conv_id) {
                    log::warn!("im_ask_user touch interaction failed conv={conv_id}: {e:#}");
                }
                self.dedup.mark_seen(&namespace, &msg.dedup_key());
                log::info!("im_ask_user: intercepted reply conv={conv_id}");
                return Ok(());
            }
            Ok(false) => {}
            Err(hint) => {
                let outbound = OutboundContext {
                    owner: owner.clone(),
                    channel: msg.channel.clone(),
                    account_id: msg.account_id.clone(),
                    conversation_key: msg.conversation_key.clone(),
                    recipient_id: msg.sender_id.clone(),
                    reply_context: msg.reply_context.clone(),
                };
                if let Err(e) = plugin.outbound.send_text(outbound, &hint).await {
                    log::warn!("im_ask_user: failed to send parse hint conv={conv_id}: {e:#}");
                }
                self.dedup.mark_seen(&namespace, &msg.dedup_key());
                return Ok(());
            }
        }

        let dedup_key = msg.dedup_key();
        let idle_minutes = cfg.meta.session_reset.effective_idle_minutes();
        match self
            .dispatch
            .handle_inbound(
                owner,
                self.core.clone(),
                &plugin,
                &account,
                idle_minutes,
                msg,
            )
            .await
        {
            Ok(()) => {
                self.dedup.mark_seen(&namespace, &dedup_key);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn spawn_weixin_monitors(self: &Arc<Self>, cancel: CancellationToken) {
        for (owner, cfg) in self.configs_snapshot() {
            for (account_id, account) in cfg.weixin.iter() {
                if !account.enabled {
                    continue;
                }
                let gw = self.clone();
                let owner = owner.clone();
                let account_id = account_id.clone();
                let cancel_child = cancel.child_token();
                tokio::spawn(async move {
                    if let Err(e) = crate::adapters::weixin::monitor::run_weixin_monitor(
                        gw,
                        owner,
                        account_id,
                        cancel_child,
                    )
                    .await
                    {
                        log::error!("weixin monitor stopped: {e:#}");
                    }
                });
            }
        }
    }

    pub fn spawn_wecom_monitors(self: &Arc<Self>, cancel: CancellationToken) {
        let mut started = 0u32;
        for (owner, cfg) in self.configs_snapshot() {
            for (account_id, account) in cfg.wecom.iter() {
                if !account.enabled || account.connection_mode != "websocket" {
                    log::info!(
                        "wecom ws monitor skipped owner={} account={account_id} enabled={} mode={}",
                        owner.as_str(),
                        account.enabled,
                        account.connection_mode
                    );
                    continue;
                }
                if account.bot_id.trim().is_empty() || account.secret.trim().is_empty() {
                    log::warn!(
                        "wecom ws monitor skipped owner={} account={account_id}: missing botId or secret",
                        owner.as_str()
                    );
                    continue;
                }
                started += 1;
                log::info!(
                    "wecom ws monitor starting owner={} account={account_id}",
                    owner.as_str()
                );
                let gw = self.clone();
                let owner = owner.clone();
                let account_id = account_id.clone();
                let cancel_child = cancel.child_token();
                tokio::spawn(async move {
                    if let Err(e) = crate::adapters::wecom::monitor::run_wecom_monitor(
                        gw,
                        owner,
                        account_id,
                        cancel_child,
                    )
                    .await
                    {
                        log::error!("wecom ws monitor stopped: {e:#}");
                    }
                });
            }
        }
        if started == 0 {
            log::info!("wecom ws monitor: no websocket accounts to start");
        }
    }

    pub fn spawn_feishu_monitors(self: &Arc<Self>, cancel: CancellationToken) {
        let mut started = 0u32;
        for (owner, cfg) in self.configs_snapshot() {
            for (account_id, account) in cfg.feishu.iter() {
                if !account.enabled || account.connection_mode != "websocket" {
                    continue;
                }
                if account.app_id.trim().is_empty() || account.app_secret.trim().is_empty() {
                    log::warn!(
                        "feishu ws monitor skipped owner={} account={account_id}: missing appId or appSecret",
                        owner.as_str()
                    );
                    continue;
                }
                started += 1;
                log::info!(
                    "feishu ws monitor starting owner={} account={account_id}",
                    owner.as_str()
                );
                let gw = self.clone();
                let owner = owner.clone();
                let account_id = account_id.clone();
                let cancel_child = cancel.child_token();
                tokio::spawn(async move {
                    if let Err(e) = crate::adapters::feishu::run_feishu_monitor(
                        gw,
                        owner,
                        account_id,
                        cancel_child,
                    )
                    .await
                    {
                        log::error!("feishu ws monitor stopped: {e:#}");
                    }
                });
            }
        }
        if started == 0 {
            log::info!("feishu ws monitor: no websocket accounts to start");
        }
    }

    pub fn spawn_dingtalk_monitors(self: &Arc<Self>, cancel: CancellationToken) {
        let mut started = 0u32;
        for (owner, cfg) in self.configs_snapshot() {
            for (account_id, account) in cfg.dingtalk.iter() {
                if !account.enabled || account.connection_mode != "websocket" {
                    continue;
                }
                if account.client_id.trim().is_empty() || account.client_secret.trim().is_empty() {
                    log::warn!(
                        "dingtalk stream monitor skipped owner={} account={account_id}: missing clientId or clientSecret",
                        owner.as_str()
                    );
                    continue;
                }
                started += 1;
                log::info!(
                    "dingtalk stream monitor starting owner={} account={account_id}",
                    owner.as_str()
                );
                let gw = self.clone();
                let owner = owner.clone();
                let account_id = account_id.clone();
                let cancel_child = cancel.child_token();
                tokio::spawn(async move {
                    if let Err(e) = crate::adapters::dingtalk::run_dingtalk_monitor(
                        gw,
                        owner,
                        account_id,
                        cancel_child,
                    )
                    .await
                    {
                        log::error!("dingtalk stream monitor stopped: {e:#}");
                    }
                });
            }
        }
        if started == 0 {
            log::info!("dingtalk stream monitor: no websocket accounts to start");
        }
    }

    fn enrich_weixin_reply_context(&self, owner: &OwnerId, msg: &mut InboundMessage) {
        if msg.channel != "weixin" {
            return;
        }
        if let Some(token) = msg
            .reply_context
            .as_ref()
            .and_then(|r| r.context_token.as_deref())
            .filter(|s| !s.trim().is_empty())
        {
            context_token::set(owner, &msg.account_id, &msg.sender_id, token);
            return;
        }
        let stored = context_token::get(owner, &msg.account_id, &msg.sender_id);
        let Some(token) = stored else {
            return;
        };
        match msg.reply_context.as_mut() {
            Some(ctx) => ctx.context_token = Some(token),
            None => {
                msg.reply_context = Some(crate::traits::InboundReplyContext {
                    session_webhook: None,
                    chat_id: None,
                    open_id: Some(msg.sender_id.clone()),
                    context_token: Some(token),
                    wecom_req_id: None,
                });
            }
        }
    }
}

/// The first pairing approval binds its sender as owner, but an existing
/// owner mapping is never overwritten by later approvals.
fn owner_sender_to_bind(
    existing_owner_sender_id: &str,
    activated_sender_id: Option<&str>,
) -> Option<String> {
    if !existing_owner_sender_id.trim().is_empty() {
        return None;
    }
    let sender = activated_sender_id?.trim();
    if sender.is_empty() || sender.eq_ignore_ascii_case("unknown") {
        return None;
    }
    Some(sender.to_string())
}

/// Existing accounts predate `ownerSenderId`. Prefer the first approved pairing
/// sender, then the last recorded private home peer for legacy records that
/// never stored an activation sender.
fn migration_owner_sender(
    account: &ChannelAccountConfig,
    activation: &crate::pairing::ActivationState,
) -> Option<String> {
    let activated = activation
        .activated_sender_id
        .as_deref()
        .unwrap_or("")
        .trim();
    let home = if account.home_is_group {
        ""
    } else {
        account.home_recipient_id.trim()
    };
    let candidate = if !activated.is_empty() {
        activated
    } else {
        home
    };
    if candidate.is_empty() || candidate.eq_ignore_ascii_case("unknown") {
        return None;
    }
    Some(candidate.to_string())
}

fn apply_owner_sender_migration(
    configs: &mut HashMap<String, ChannelsConfig>,
    pairing: &PairingStore,
) -> Vec<OwnerId> {
    let mut changed = Vec::new();
    for (owner_key, cfg) in configs.iter_mut() {
        let owner = OwnerId::new(owner_key.clone());
        let mut owner_changed = false;
        for (channel, accounts) in [
            ("feishu", &mut cfg.feishu),
            ("dingtalk", &mut cfg.dingtalk),
            ("wecom", &mut cfg.wecom),
            ("weixin", &mut cfg.weixin),
        ] {
            for (account_id, account) in accounts.iter_mut() {
                if !account.owner_sender_id.trim().is_empty() {
                    continue;
                }
                let activation = pairing.activation(&owner, channel, account_id);
                if let Some(sender) = migration_owner_sender(account, &activation) {
                    account.owner_sender_id = sender;
                    owner_changed = true;
                }
            }
        }
        if owner_changed {
            changed.push(owner);
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ChannelAccountConfig;
    use crate::registry::ChannelRegistry;
    use crate::traits::{
        ChannelId, ChannelOutboundAdapter, ChannelPlugin, ChannelWebhookAdapter, OutboundContext,
        WebhookContext, WebhookResponse,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DummyWebhook;
    #[async_trait::async_trait]
    impl ChannelWebhookAdapter for DummyWebhook {
        fn channel_id(&self) -> ChannelId {
            "feishu"
        }
        async fn handle_webhook(
            &self,
            _ctx: WebhookContext<'_>,
        ) -> anyhow::Result<WebhookResponse> {
            Ok(WebhookResponse {
                status: 200,
                content_type: "text/plain".to_string(),
                body: b"ok".to_vec(),
            })
        }
        fn parse_inbound(
            &self,
            _owner: &OwnerId,
            _event: &serde_json::Value,
            _account_id: &str,
        ) -> Option<InboundMessage> {
            None
        }
    }

    struct DummyOutbound {
        sent: Arc<AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl ChannelOutboundAdapter for DummyOutbound {
        fn channel_id(&self) -> ChannelId {
            "feishu"
        }
        async fn send_text(&self, _ctx: OutboundContext, _text: &str) -> anyhow::Result<()> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn inbound(id: &str, sender: &str, is_group: bool, text: &str) -> InboundMessage {
        InboundMessage {
            channel: "feishu".to_string(),
            account_id: "default".to_string(),
            message_id: id.to_string(),
            conversation_key: if is_group {
                "feishu:group:oc_team".to_string()
            } else {
                "feishu:dm:alice".to_string()
            },
            sender_id: sender.to_string(),
            sender_name: None,
            text: text.to_string(),
            is_group,
            mentioned_bot: is_group,
            reply_context: None,
            attachments: Vec::new(),
        }
    }

    #[tokio::test]
    async fn channel_activation_gate_blocks_group_and_pairs_first_dm() {
        pointer_core::deployment_mode::init_from_env();
        let sent = Arc::new(AtomicUsize::new(0));
        let mut registry = ChannelRegistry::new();
        registry.register(Arc::new(ChannelPlugin::new(
            Arc::new(DummyWebhook),
            Arc::new(DummyOutbound { sent: sent.clone() }),
        )));
        let gw = ChannelGateway::new_for_test(
            Arc::new(pointer_core::chat_service::AppState::new()),
            registry,
        )
        .expect("gateway");
        let owner = OwnerId::new("gateway-activation-test-owner");
        let mut cfg = ChannelsConfig::default();
        let mut account = ChannelAccountConfig::default();
        account.enabled = true;
        account.dm_policy = "pairing".to_string();
        cfg.feishu.insert("default".to_string(), account);
        gw.configs
            .write()
            .insert(owner.as_str().to_string(), cfg);

        // Group message before activation: dropped without a pairing prompt.
        gw.process_inbound(&owner, inbound("m1", "alice", true, "hello"))
            .await
            .unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        assert!(gw
            .pairing
            .list_pending(&owner, "feishu", "default")
            .is_empty());

        // First DM: pairing prompt + pending code.
        gw.process_inbound(&owner, inbound("m2", "alice", false, "hello"))
            .await
            .unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        let pending = gw.pairing.list_pending(&owner, "feishu", "default");
        assert_eq!(pending.len(), 1);
        let code = pending[0].0.clone();

        // Owner approves; the whole channel is now active.
        assert!(gw
            .pairing
            .approve(&owner, "feishu", "default", &code)
            .unwrap());
        assert!(gw
            .pairing
            .activation(&owner, "feishu", "default")
            .activated);

        // Another colleague's group message is allowed and reaches command handling.
        gw.process_inbound(&owner, inbound("m3", "bob", true, "/about"))
            .await
            .unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn two_owners_with_same_channel_account_are_isolated() {
        pointer_core::deployment_mode::init_from_env();
        let sent = Arc::new(AtomicUsize::new(0));
        let mut registry = ChannelRegistry::new();
        registry.register(Arc::new(ChannelPlugin::new(
            Arc::new(DummyWebhook),
            Arc::new(DummyOutbound { sent: sent.clone() }),
        )));
        let gw = ChannelGateway::new_for_test(
            Arc::new(pointer_core::chat_service::AppState::new()),
            registry,
        )
        .expect("gateway");

        let a = OwnerId::new("owner-a");
        let b = OwnerId::new("owner-b");
        let mut ca = ChannelsConfig::default();
        let mut aa = ChannelAccountConfig::default();
        aa.enabled = true;
        aa.dm_policy = "pairing".to_string();
        aa.webhook_token = "tok-a".to_string();
        ca.feishu.insert("default".to_string(), aa);
        let mut cb = ChannelsConfig::default();
        let mut ab = ChannelAccountConfig::default();
        ab.enabled = true;
        ab.dm_policy = "pairing".to_string();
        ab.webhook_token = "tok-b".to_string();
        cb.feishu.insert("default".to_string(), ab);
        gw.configs.write().insert(a.as_str().to_string(), ca);
        gw.configs.write().insert(b.as_str().to_string(), cb);

        assert_eq!(gw.config_for(&a).feishu["default"].webhook_token, "tok-a");
        assert_eq!(gw.config_for(&b).feishu["default"].webhook_token, "tok-b");
        assert_eq!(
            gw.resolve_webhook_token("feishu", "tok-a").unwrap().0,
            a
        );
        assert_eq!(
            gw.resolve_webhook_token("feishu", "tok-b").unwrap().0,
            b
        );
        assert!(gw.resolve_webhook_token("feishu", "unknown").is_none());

        // Inbound for owner b only creates pairing state for b.
        gw.process_inbound(&b, inbound("m1", "alice", false, "hello"))
            .await
            .unwrap();
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert!(gw
            .pairing
            .list_pending(&a, "feishu", "default")
            .is_empty());
        assert_eq!(gw.pairing.list_pending(&b, "feishu", "default").len(), 1);
    }

    #[test]
    fn update_config_keeps_webhook_tokens_server_owned_and_unique() {
        pointer_core::deployment_mode::init_from_env();
        let gw = ChannelGateway::new_for_test(
            Arc::new(pointer_core::chat_service::AppState::new()),
            ChannelRegistry::new(),
        )
        .expect("gateway");
        let a = OwnerId::new("owner-a");
        let b = OwnerId::new("owner-b");

        let mut ca = ChannelsConfig::default();
        let mut aa = ChannelAccountConfig::default();
        aa.webhook_token = "tok-a".to_string();
        ca.feishu.insert("default".to_string(), aa);
        gw.configs.write().insert(a.as_str().to_string(), ca);

        // A new account cannot claim another owner's token.
        let mut cb = ChannelsConfig::default();
        let mut ab = ChannelAccountConfig::default();
        ab.webhook_token = "tok-a".to_string();
        cb.feishu.insert("default".to_string(), ab);
        gw.assign_owner_webhook_tokens(&b, &mut cb);
        let token_b = cb.feishu["default"].webhook_token.clone();
        assert_ne!(token_b, "tok-a");
        assert_eq!(token_b.len(), 32);

        // An existing account keeps its persisted token, ignoring client input.
        let mut ca2 = ChannelsConfig::default();
        let mut aa2 = ChannelAccountConfig::default();
        aa2.webhook_token = "attacker-chosen".to_string();
        ca2.feishu.insert("default".to_string(), aa2);
        gw.assign_owner_webhook_tokens(&a, &mut ca2);
        assert_eq!(ca2.feishu["default"].webhook_token, "tok-a");

        // Two accounts in one config cannot share a token.
        let mut cc = ChannelsConfig::default();
        for id in ["one", "two"] {
            let mut account = ChannelAccountConfig::default();
            account.webhook_token = "dup".to_string();
            cc.feishu.insert(id.to_string(), account);
        }
        gw.assign_owner_webhook_tokens(&b, &mut cc);
        assert_ne!(
            cc.feishu["one"].webhook_token,
            cc.feishu["two"].webhook_token
        );
    }

    #[test]
    fn first_pairing_binds_activated_sender_only_when_unbound() {
        assert_eq!(
            owner_sender_to_bind("", Some("alice")).as_deref(),
            Some("alice")
        );
        assert_eq!(
            owner_sender_to_bind("  ", Some(" alice ")).as_deref(),
            Some("alice")
        );
        assert_eq!(owner_sender_to_bind("ou_owner", Some("bob")), None);
        assert_eq!(owner_sender_to_bind("", None), None);
        assert_eq!(owner_sender_to_bind("", Some("unknown")), None);
    }

    #[test]
    fn upgrade_migration_prefers_activation_sender_then_home_peer() {
        let owner = OwnerId::new("owner-migrate");
        let pairing = PairingStore::new_in_memory();
        let (code, _) = pairing.issue_code(&owner, "weixin", "default", "wx_owner");
        assert!(pairing.approve(&owner, "weixin", "default", &code).unwrap());

        let mut cfg = ChannelsConfig::default();
        let mut feishu = ChannelAccountConfig::default();
        feishu.home_recipient_id = "ou_home_owner".to_string();
        cfg.feishu.insert("default".to_string(), feishu);
        let mut weixin = ChannelAccountConfig::default();
        weixin.home_recipient_id = "colleague".to_string();
        cfg.weixin.insert("default".to_string(), weixin);
        let mut wecom = ChannelAccountConfig::default();
        wecom.home_is_group = true;
        wecom.home_recipient_id = "group-chat".to_string();
        wecom.owner_sender_id = "existing-owner".to_string();
        cfg.wecom.insert("default".to_string(), wecom);
        let mut dingtalk = ChannelAccountConfig::default();
        dingtalk.home_is_group = true;
        dingtalk.home_recipient_id = "group-chat".to_string();
        cfg.dingtalk.insert("default".to_string(), dingtalk);

        let mut configs = HashMap::new();
        configs.insert(owner.as_str().to_string(), cfg);
        let changed = apply_owner_sender_migration(&mut configs, &pairing);
        assert_eq!(changed, vec![owner.clone()]);
        let cfg = &configs[owner.as_str()];
        assert_eq!(cfg.feishu["default"].owner_sender_id, "ou_home_owner");
        assert_eq!(cfg.weixin["default"].owner_sender_id, "wx_owner");
        assert_eq!(cfg.wecom["default"].owner_sender_id, "existing-owner");
        assert!(cfg.dingtalk["default"].owner_sender_id.is_empty());
    }
}
