//! In-memory platform configuration and defaults.

use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::models::{
    apply_platform_tier_defaults, ensure_agent_model_refs_have_provider,
    ensure_provider_generation_defaults, ensure_provider_model_capability_defaults,
    merge_user_platform, MediaOssConfig, ModelRuntimeOverrides, ModelSettings, PlatformSettings,
    ProviderConfig, UserSettings,
};
use crate::platform_auth::PlatformMediaOssCredentials;
use crate::storage;

pub const DEFAULT_PLATFORM_MEDIA_OSS_BUCKET: &str = "pointer-app-media";
pub const DEFAULT_PLATFORM_MEDIA_OSS_REGION: &str = "cn-hangzhou";

static GLOBAL_PLATFORM_CONFIG: OnceLock<SharedPlatformConfig> = OnceLock::new();

/// Register process-wide platform config for code paths without [`AppState`] (tools, etc.).
pub fn register_global_platform_config(cfg: SharedPlatformConfig) {
    let _ = GLOBAL_PLATFORM_CONFIG.set(cfg);
}

/// Test helper: replace the process-wide platform config (OnceLock may already be set).
#[cfg(test)]
pub fn replace_global_platform_config_for_test(platform: PlatformSettings) {
    if let Some(cfg) = GLOBAL_PLATFORM_CONFIG.get() {
        *cfg.write() = platform;
        return;
    }
    let _ = GLOBAL_PLATFORM_CONFIG.set(Arc::new(RwLock::new(platform)));
}

/// 进程内平台配置里已知的 provider id 集合。
///
/// 只读平台层（登录 / 启动注入），不碰用户层：这是判断「平台副本」的原料之一。
pub fn global_platform_provider_ids() -> std::collections::HashSet<String> {
    GLOBAL_PLATFORM_CONFIG
        .get()
        .map(|cfg| {
            cfg.read()
                .providers
                .iter()
                .map(|p| p.id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Effective settings when only user persistence + optional global platform config exist.
pub fn effective_settings_global() -> ModelSettings {
    effective_settings_global_for(None)
}

/// [`effective_settings_global`] plus an explicit user's runtime overlay
/// (`terminalEnvOverrides` / 并行上限).
///
/// 后台线程上没有会话 thread-local，身份必须由调用方显式传下来；`None` 与
/// [`effective_settings_global`] 完全一致（不额外做身份解析，避免回落到进程级
/// auth 造成跨用户取值）。
pub fn effective_settings_global_for(uid: Option<&str>) -> ModelSettings {
    #[cfg(test)]
    {
        storage::forbid_settings_read("platform_config::effective_settings_global_for");
    }
    let uid = uid.map(str::trim).filter(|uid| !uid.is_empty());
    // 显式传入的 uid 必须参与基座用户设置加载；只叠 runtime overlay 会让后台
    // 线程拿到默认值（历史上 maxToolRounds 变 5000、computerHumanLike 失效都源于此）。
    let mut user = match uid {
        Some(uid) => storage::load_user_settings_for(uid).unwrap_or_else(|err| {
            log::warn!("user-settings: load {uid} failed: {err:#}");
            UserSettings::default()
        }),
        None => test_user_settings_or_default(),
    };
    if let Some(share) = effective_share_settings_for_global() {
        crate::share_settings::apply_share_onto_user(&mut user, &share);
    }
    if let Some(uid) = uid {
        storage::apply_user_runtime_overlay(&mut user, uid);
    }
    let platform = GLOBAL_PLATFORM_CONFIG
        .get()
        .map(|p| p.read().clone())
        .unwrap_or_default();
    finalize_merged_settings(merge_user_platform(&user, &platform))
}

/// 组织共享层（`share_settings.json`）覆盖到全局有效设置。
///
/// 工具调用常跑在没有会话身份的后台线程上，`storage::load_user_settings()`
/// 会退回默认值；共享层是组织策略的唯一事实源，必须在这里叠加，否则界面
/// 管理员改的 `computerHumanLike` 等字段会被默认值悄悄覆盖。
fn effective_share_settings_for_global() -> Option<UserSettings> {
    #[cfg(test)]
    {
        GLOBAL_SHARE_SETTINGS_FOR_TEST
            .get()
            .and_then(|g| g.read().clone())
    }
    #[cfg(not(test))]
    {
        if storage::share_settings_seeded() {
            Some(storage::load_share_settings())
        } else {
            None
        }
    }
}

#[cfg(test)]
static GLOBAL_USER_SETTINGS_FOR_TEST: OnceLock<RwLock<UserSettings>> = OnceLock::new();

#[cfg(test)]
static GLOBAL_SHARE_SETTINGS_FOR_TEST: OnceLock<RwLock<Option<UserSettings>>> = OnceLock::new();

/// Serialize tests that mutate process-global user settings / platform config
/// (terminalEnvOverrides etc.). Tests that write these globals must hold this
/// lock across their whole read+assert window so concurrent tests cannot swap
/// the value in between.
#[cfg(test)]
pub(crate) fn settings_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static SETTINGS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SETTINGS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Test helper: inject user settings for `effective_settings_global()`.
#[cfg(test)]
pub fn replace_global_user_settings_for_test(user: UserSettings) {
    if let Some(g) = GLOBAL_USER_SETTINGS_FOR_TEST.get() {
        *g.write() = user;
        return;
    }
    let _ = GLOBAL_USER_SETTINGS_FOR_TEST.set(RwLock::new(user));
}

#[cfg(test)]
pub fn replace_global_share_settings_for_test(share: Option<UserSettings>) {
    if let Some(g) = GLOBAL_SHARE_SETTINGS_FOR_TEST.get() {
        *g.write() = share;
        return;
    }
    let _ = GLOBAL_SHARE_SETTINGS_FOR_TEST.set(RwLock::new(share));
}

#[cfg(test)]
fn test_user_settings_or_default() -> UserSettings {
    GLOBAL_USER_SETTINGS_FOR_TEST
        .get()
        .map(|g| g.read().clone())
        .unwrap_or_else(|| storage::load_user_settings().unwrap_or_default())
}

#[cfg(not(test))]
fn test_user_settings_or_default() -> UserSettings {
    storage::load_user_settings().unwrap_or_default()
}

pub type SharedPlatformConfig = Arc<RwLock<PlatformSettings>>;

pub struct PlatformConfigManager {
    inner: SharedPlatformConfig,
}

impl PlatformConfigManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(PlatformSettings::default())),
        }
    }

    pub fn shared(&self) -> SharedPlatformConfig {
        self.inner.clone()
    }

    pub fn read(&self) -> parking_lot::RwLockReadGuard<'_, PlatformSettings> {
        self.inner.read()
    }

    pub fn write(&self) -> parking_lot::RwLockWriteGuard<'_, PlatformSettings> {
        self.inner.write()
    }

    pub fn replace(&self, settings: PlatformSettings) {
        *self.inner.write() = settings;
    }

    pub fn effective_model_settings(&self, user: &UserSettings) -> ModelSettings {
        let platform = self.inner.read().clone();
        finalize_merged_settings(merge_user_platform(user, &platform))
    }
}

impl Default for PlatformConfigManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Attach active-provider api key + has_key to merged runtime settings.
/// 按 id 取服务商。
///
/// 身份是 `(source, id)`：同一个 id 可能同时存在「用户自己的」和「平台下发的」
/// 两条记录。这里优先能真正发请求的那条——先看有没有密钥，再优先平台；
/// 两边都有密钥时用户那条（显式选择）优先。
pub fn find_provider_by_id<'a>(
    providers: &'a [ProviderConfig],
    id: &str,
) -> Option<&'a ProviderConfig> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    // 平手时保留**第一条**（用户条目排在平台条目之前，显式选择优先）。
    // `max_by_key` 在相等时返回最后一条，会把用户的选择换成平台的。
    let mut best: Option<&ProviderConfig> = None;
    for provider in providers.iter().filter(|p| p.id == id) {
        match best {
            Some(current) if provider_rank(provider) <= provider_rank(current) => {}
            _ => best = Some(provider),
        }
    }
    best
}

fn provider_rank(provider: &ProviderConfig) -> u8 {
    let has_key = !provider.api_key.trim().is_empty();
    let is_platform = provider.source.as_deref() == Some("platform");
    match (has_key, is_platform) {
        (true, _) => 2,
        (false, true) => 1,
        (false, false) => 0,
    }
}

pub fn finalize_merged_settings(mut settings: ModelSettings) -> ModelSettings {
    if let Some(p) = find_provider_by_id(&settings.providers, &settings.active_provider_id)
        .or_else(|| settings.providers.first())
    {
        settings.api_key = p.api_key.clone();
        settings.has_key = !p.api_key.is_empty();
    } else {
        settings.api_key.clear();
        settings.has_key = false;
    }
    ensure_agent_model_refs_have_provider(&mut settings);
    ensure_provider_generation_defaults(&mut settings);
    ensure_provider_model_capability_defaults(&mut settings);
    settings
}

pub fn apply_login_credentials_to_model_settings(
    settings: &mut ModelSettings,
    creds: &crate::platform_auth::PlatformLoginCredentials,
) {
    apply_login_platform_providers(&mut settings.providers, &creds.platform_providers);
    apply_login_llm_provider_api_keys(&mut settings.providers, &creds.provider_api_keys);
    apply_login_llm_credentials(
        &mut settings.providers,
        creds.api_key.as_deref(),
        creds.llm_provider.as_deref(),
    );
    if !creds.tier_defaults.is_null() {
        let providers = settings.providers.clone();
        apply_platform_tier_defaults(settings, &creds.tier_defaults, &providers);
    }
    if let Some(media) = creds.media_oss.as_ref() {
        apply_login_media_oss(&mut settings.media_oss, Some(media));
    }
    if let Some(p) = settings
        .providers
        .iter()
        .find(|p| p.id == settings.active_provider_id)
    {
        settings.api_key = p.api_key.clone();
        settings.has_key = !p.api_key.trim().is_empty();
    }
}

/// Inject OAuth-issued LLM credentials into provider list.
pub fn apply_login_llm_credentials(
    providers: &mut [ProviderConfig],
    api_key: Option<&str>,
    llm_provider: Option<&str>,
) {
    let key = api_key.map(str::trim).filter(|s| !s.is_empty());
    let Some(key) = key else {
        log::info!("platform_config: login token has no api_key; providers unchanged");
        return;
    };
    let provider_id = resolve_llm_provider_id(llm_provider, providers);
    let Some(pid) = provider_id else {
        log::warn!(
            "platform_config: no provider match for llm_provider={:?}",
            llm_provider
        );
        return;
    };
    for p in providers.iter_mut() {
        if p.id == pid {
            p.api_key = key.to_string();
            log::debug!("platform_config: injected api_key for provider {pid}");
            return;
        }
    }
    log::warn!("platform_config: provider id {pid} not found in platform config");
}

/// 按平台下发的服务商完整模板创建/更新运行时 provider（客户端不再内置任何平台服务商）。
///
/// 非空目录是完整清单：会移除已不在目录中的 `source=platform` 服务商，
/// 以便平台下线服务商后客户端立即同步。空目录不改动现有列表。
pub fn apply_login_platform_providers(
    providers: &mut Vec<ProviderConfig>,
    platform_providers: &[crate::platform_auth::PlatformProviderTemplate],
) {
    if platform_providers.is_empty() {
        return;
    }
    let incoming_ids: HashSet<String> = platform_providers
        .iter()
        .map(|tpl| tpl.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    for tpl in platform_providers {
        let id = tpl.id.trim();
        if id.is_empty() {
            log::warn!("platform_config: skip platform provider without id");
            continue;
        }
        let name = tpl.name.trim().to_string();
        let base_url = tpl.base_url.trim().to_string();
        if name.is_empty() || base_url.is_empty() {
            log::warn!("platform_config: skip platform provider {id}: missing name/baseUrl");
            continue;
        }
        let models: Vec<String> = tpl
            .models
            .iter()
            .map(|m| m.name.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect();
        if models.is_empty() {
            log::warn!("platform_config: skip platform provider {id}: no models");
            continue;
        }
        let model_configs: HashMap<String, ModelRuntimeOverrides> = tpl
            .models
            .iter()
            .map(|m| {
                let model_name = m.name.trim().to_string();
                // 平台下发的 modelId 是模型能力的唯一键；形态不对就退回派生 id，
                // 但不能静默 —— 静默会让「平台配的 id」和「客户端查的 id」对不上。
                let model_id = m.model_id.as_deref().and_then(|raw| {
                    let normalized = crate::models::normalize_model_id(raw);
                    if normalized.is_none() {
                        log::warn!(
                            "platform_config: provider {id} model {model_name} has invalid modelId {raw:?}; falling back to derived id"
                        );
                    }
                    normalized
                });
                (
                    model_name,
                    ModelRuntimeOverrides {
                        reasoning_in_messages: m.reasoning_in_messages,
                        temperature: m.temperature,
                        top_p: m.top_p,
                        max_tokens: m.max_tokens,
                        context_budget_tokens: m.context_budget_tokens,
                        enable_thinking: m.enable_thinking,
                        thinking_budget: m.thinking_budget,
                        reasoning_effort: m.reasoning_effort.clone(),
                        thinking_protocol: None,
                        thinking_intensity: m.thinking_intensity.clone(),
                        supports_vision: m.supports_vision,
                        supports_audio: m.supports_audio,
                        can_generate_image: m.can_generate_image,
                        can_generate_video: m.can_generate_video,
                        model_id,
                        ..Default::default()
                    },
                )
            })
            .filter(|(model_name, _)| !model_name.is_empty())
            .collect();
        if let Some(p) = providers.iter_mut().find(|p| p.id == id) {
            p.name = name;
            p.base_url = base_url;
            p.models = models;
            p.model_configs = model_configs;
            p.reasoning_in_messages = tpl.reasoning_in_messages;
            p.enable_thinking = tpl.enable_thinking;
            p.thinking_budget = tpl.thinking_budget;
            p.reasoning_effort = tpl.reasoning_effort.clone();
            p.thinking_protocol = None;
            p.thinking_intensity = tpl.thinking_intensity.clone();
            if tpl.temperature.is_some() {
                p.temperature = tpl.temperature;
            }
            if tpl.top_p.is_some() {
                p.top_p = tpl.top_p;
            }
            if tpl.max_tokens.is_some() {
                p.max_tokens = tpl.max_tokens;
            }
            if tpl.context_budget_tokens.is_some() {
                p.context_budget_tokens = tpl.context_budget_tokens;
            }
            p.source = Some("platform".into());
        } else {
            providers.push(ProviderConfig {
                id: id.to_string(),
                name,
                base_url,
                api_key: String::new(),
                models,
                reasoning_in_messages: tpl.reasoning_in_messages,
                temperature: tpl.temperature,
                top_p: tpl.top_p,
                max_tokens: tpl.max_tokens,
                context_budget_tokens: tpl.context_budget_tokens,
                model_configs,
                enable_thinking: tpl.enable_thinking,
                thinking_budget: tpl.thinking_budget,
                reasoning_effort: tpl.reasoning_effort.clone(),
                thinking_protocol: None,
                thinking_intensity: tpl.thinking_intensity.clone(),
                extra_body: None,
                source: Some("platform".into()),
            });
        }
    }
    let before = providers.len();
    providers.retain(|p| p.source.as_deref() != Some("platform") || incoming_ids.contains(&p.id));
    if providers.len() != before {
        log::info!(
            "platform_config: dropped {} platform provider(s) no longer in directory",
            before - providers.len()
        );
    }
}

/// Keep non-empty JSON objects only (same shape as runtime `ProviderConfig.extra_body`).
fn normalize_llm_toml_extra_body(value: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    match value {
        Some(serde_json::Value::Object(map)) if !map.is_empty() => {
            Some(serde_json::Value::Object(map.clone()))
        }
        _ => None,
    }
}

/// Apply `extra_body` / `model_extra_body` from `[[llm_providers]]` after the
/// template has been applied, so template model parameters are preserved.
fn apply_configured_llm_provider_extra_body(
    provider: &mut ProviderConfig,
    entry: &crate::server_config::ConfiguredLlmProvider,
) {
    provider.extra_body = normalize_llm_toml_extra_body(entry.extra_body.as_ref());
    for (model, body) in &entry.model_extra_body {
        let model = model.trim();
        if model.is_empty() {
            continue;
        }
        let Some(body) = normalize_llm_toml_extra_body(Some(body)) else {
            continue;
        };
        let model_cfg = provider.model_configs.entry(model.to_string()).or_default();
        model_cfg.extra_body = Some(body);
        log::info!(
            "server_config: applied model_extra_body provider={} model={}",
            provider.id,
            model
        );
    }
    if provider.extra_body.is_some() {
        log::info!(
            "server_config: applied provider extra_body provider={}",
            provider.id
        );
    }
}

/// Apply standalone `[[llm_providers]]` from `pointer-server.toml` to the
/// platform layer. Non-empty config is authoritative: existing platform
/// providers not listed are dropped by `apply_login_platform_providers`.
pub fn apply_configured_llm_providers(
    platform: &mut PlatformSettings,
    configured: &[crate::server_config::ConfiguredLlmProvider],
) {
    if configured.is_empty() {
        return;
    }
    let templates: Vec<_> = configured
        .iter()
        .map(|entry| entry.template.clone())
        .collect();
    apply_login_platform_providers(&mut platform.providers, &templates);
    for entry in configured {
        let id = entry.template.id.trim();
        if id.is_empty() {
            continue;
        }
        if let Some(provider) = platform
            .providers
            .iter_mut()
            .find(|provider| provider.id == id && provider.source.as_deref() == Some("platform"))
        {
            // Config is authoritative: an omitted key must not keep a stale
            // cached/previous key.
            provider.api_key = entry.api_key.trim().to_string();
            apply_configured_llm_provider_extra_body(provider, entry);
        }
    }
    let configured_ids: HashSet<String> = configured
        .iter()
        .map(|entry| entry.template.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    platform.configured_llm_provider_ids = platform
        .providers
        .iter()
        .filter(|provider| {
            provider.source.as_deref() == Some("platform")
                && configured_ids.contains(provider.id.trim())
        })
        .map(|provider| provider.id.clone())
        .collect();
    platform.debug_session_providers = false;
}

/// Inject per-provider OAuth-issued LLM credentials (provider id -> api key).
pub fn apply_login_llm_provider_api_keys(
    providers: &mut [ProviderConfig],
    provider_api_keys: &HashMap<String, String>,
) {
    if provider_api_keys.is_empty() {
        return;
    }
    for (raw_provider, raw_key) in provider_api_keys {
        let key = raw_key.trim();
        if key.is_empty() {
            continue;
        }
        let Some(pid) = resolve_llm_provider_id(Some(raw_provider.as_str()), providers) else {
            log::warn!("platform_config: skip unknown provider {raw_provider}");
            continue;
        };
        if let Some(p) = providers.iter_mut().find(|p| p.id == pid) {
            p.api_key = key.to_string();
            log::debug!("platform_config: injected api_key for provider {pid}");
        } else {
            log::warn!("platform_config: provider id {pid} not found in platform config");
        }
    }
}

fn parse_oss_region_from_endpoint(endpoint: &str) -> Option<String> {
    let lower = endpoint.trim().to_ascii_lowercase();
    let needle = "oss-";
    let start = lower.find(needle)?;
    let rest = &lower[start + needle.len()..];
    let end = rest.find(".aliyuncs.com")?;
    let region = rest[..end].trim();
    if region.is_empty() {
        None
    } else {
        Some(region.to_string())
    }
}

/// `https://my-bucket.oss-cn-hangzhou.aliyuncs.com` → `my-bucket`
fn parse_oss_bucket_from_endpoint(endpoint: &str) -> Option<String> {
    let mut host = endpoint.trim();
    if let Some(rest) = host.strip_prefix("https://") {
        host = rest;
    } else if let Some(rest) = host.strip_prefix("http://") {
        host = rest;
    }
    let host = host.split('/').next().unwrap_or(host);
    let marker = ".oss-";
    let idx = host.find(marker)?;
    let bucket = host[..idx].trim();
    if bucket.is_empty() {
        None
    } else {
        Some(bucket.to_string())
    }
}

/// Inject OAuth-issued media OSS credentials into media_oss config.
pub fn apply_login_media_oss(
    media_oss: &mut MediaOssConfig,
    media: Option<&PlatformMediaOssCredentials>,
) {
    let Some(raw) = media else {
        *media_oss = MediaOssConfig::default();
        return;
    };
    let endpoint = raw.endpoint.trim();
    let access_key_id = raw.access_key_id.trim();
    let access_key_secret = raw.access_key_secret.trim();
    if endpoint.is_empty() || access_key_id.is_empty() || access_key_secret.is_empty() {
        *media_oss = MediaOssConfig::default();
        log::info!("platform_config: login token has no usable media_oss; cleared");
        return;
    }
    let region = parse_oss_region_from_endpoint(endpoint)
        .unwrap_or_else(|| DEFAULT_PLATFORM_MEDIA_OSS_REGION.to_string());
    let bucket = parse_oss_bucket_from_endpoint(endpoint)
        .unwrap_or_else(|| DEFAULT_PLATFORM_MEDIA_OSS_BUCKET.to_string());
    *media_oss = MediaOssConfig {
        enabled: true,
        bucket,
        region,
        endpoint: endpoint.to_string(),
        access_key_id: access_key_id.to_string(),
        access_key_secret: access_key_secret.to_string(),
        ..MediaOssConfig::default()
    };
    log::debug!("platform_config: injected media_oss from platform login");
}

fn provider_id_in_list(providers: &[ProviderConfig], id: &str) -> Option<String> {
    providers
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(id))
        .map(|p| p.id.clone())
}

/// Map login `llm_provider` to a row that **exists** in the current provider list.
/// Historical aliases (`aliyun_qwen` → `qwen`) apply only when that id is present.
fn resolve_llm_provider_id(
    llm_provider: Option<&str>,
    providers: &[ProviderConfig],
) -> Option<String> {
    if let Some(raw) = llm_provider.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        if let Some(id) = provider_id_in_list(providers, &lower) {
            return Some(id);
        }
        if lower == "aliyun_qwen" || lower == "aliyun" {
            if let Some(id) = provider_id_in_list(providers, "qwen") {
                return Some(id);
            }
        }
        if lower.contains("deepseek") {
            if let Some(id) = provider_id_in_list(providers, "deepseek") {
                return Some(id);
            }
        }
        for p in providers {
            if p.name.to_ascii_lowercase().contains(&lower) || lower.contains(&p.id) {
                return Some(p.id.clone());
            }
        }
        if let Some(first) = providers.first() {
            log::warn!(
                "platform_config: llm_provider={raw:?} not in provider list; using {}",
                first.id
            );
            return Some(first.id.clone());
        }
        log::warn!("platform_config: llm_provider={raw:?} but provider list is empty");
        return None;
    }
    providers.first().map(|p| p.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UserSettings;

    /// 界面管理员关闭 `computerHumanLike` 后写到 share 层；工具线程没有会话身份，
    /// 全局有效设置也必须拿到 share 的 false，而不是用户层默认的 true。
    #[test]
    fn effective_settings_global_applies_share_human_like() {
        let _guard = settings_test_lock();
        replace_global_user_settings_for_test(UserSettings::default());
        let share = UserSettings {
            computer_human_like: false,
            ..Default::default()
        };
        replace_global_share_settings_for_test(Some(share));

        let settings = effective_settings_global();

        replace_global_share_settings_for_test(None);
        assert!(!settings.computer_human_like);
    }

    #[test]
    fn effective_settings_global_applies_share_mouse_fluctuation_percent() {
        let _guard = settings_test_lock();
        replace_global_user_settings_for_test(UserSettings::default());
        let share = UserSettings {
            computer_mouse_fluctuation_percent: 7.5,
            ..Default::default()
        };
        replace_global_share_settings_for_test(Some(share));

        let settings = effective_settings_global();

        replace_global_share_settings_for_test(None);
        assert_eq!(settings.computer_mouse_fluctuation_percent, 7.5);
    }

    /// 显式传入 uid 时必须读该用户自己的设置，不能退回到线程身份/默认值。
    #[test]
    fn effective_settings_global_for_uses_explicit_uid() {
        let _guard = settings_test_lock();
        let _data = crate::test_support::isolate_app_data_dir();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        replace_global_user_settings_for_test(UserSettings::default());
        replace_global_share_settings_for_test(None);

        let user = UserSettings {
            debug_menus_enabled: true,
            ..Default::default()
        };
        crate::storage::save_user_settings_for("alice", &user).expect("save user settings");

        let settings = effective_settings_global_for(Some("alice"));
        assert!(settings.debug_menus_enabled);
    }

    fn qwen_template() -> crate::platform_auth::PlatformProviderTemplate {
        crate::platform_auth::PlatformProviderTemplate {
            id: "qwen".into(),
            name: "千问".into(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            models: vec![
                crate::platform_auth::PlatformProviderModel {
                    name: "qwen3.5-plus".into(),
                    ..Default::default()
                },
                crate::platform_auth::PlatformProviderModel {
                    name: "qwen-next".into(),
                    ..Default::default()
                },
            ],
            reasoning_in_messages: Some(false),
            ..Default::default()
        }
    }

    fn deepseek_template() -> crate::platform_auth::PlatformProviderTemplate {
        crate::platform_auth::PlatformProviderTemplate {
            id: "deepseek".into(),
            name: "深度求索".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            models: vec![crate::platform_auth::PlatformProviderModel {
                name: "deepseek-v4-flash".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn apply_login_maps_aliyun_qwen() {
        let mut platform = PlatformSettings::default();
        let templates = vec![qwen_template()];
        apply_login_platform_providers(&mut platform.providers, &templates);
        apply_login_llm_credentials(
            &mut platform.providers,
            Some("sk-test"),
            Some("aliyun_qwen"),
        );
        let qwen = platform.providers.iter().find(|p| p.id == "qwen").unwrap();
        assert_eq!(qwen.api_key, "sk-test");
        assert_eq!(qwen.source.as_deref(), Some("platform"));
    }

    #[test]
    fn resolve_llm_provider_missing_qwen_alias_uses_first() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        let mut tpl = qwen_template();
        tpl.id = "new-platform-llm".into();
        tpl.name = "新平台服务".into();
        apply_login_platform_providers(&mut providers, &[tpl]);
        assert_eq!(
            resolve_llm_provider_id(Some("aliyun_qwen"), &providers).as_deref(),
            Some("new-platform-llm")
        );
    }

    #[test]
    fn apply_login_platform_providers_creates_missing_providers() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        let templates = vec![qwen_template(), deepseek_template()];
        apply_login_platform_providers(&mut providers, &templates);
        assert_eq!(providers.len(), 2);
        let qwen = providers.iter().find(|p| p.id == "qwen").unwrap();
        assert_eq!(qwen.name, "千问");
        assert_eq!(
            qwen.base_url,
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(qwen.models, vec!["qwen3.5-plus", "qwen-next"]);
        assert_eq!(qwen.source.as_deref(), Some("platform"));
    }

    /// 管理端给单个模型配的能力与生成参数，必须落到该模型的 model_configs，
    /// 而不是被服务商级默认覆盖掉。
    #[test]
    fn apply_login_platform_providers_copies_model_level_capabilities() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        let mut tpl = qwen_template();
        tpl.models[0].supports_vision = Some(true);
        tpl.models[0].supports_audio = Some(false);
        tpl.models[0].max_tokens = Some(8192);
        tpl.models[0].thinking_intensity = Some("high".into());
        apply_login_platform_providers(&mut providers, &[tpl]);
        let qwen = providers.iter().find(|p| p.id == "qwen").unwrap();
        let cfg = qwen.model_configs.get("qwen3.5-plus").expect("model config");
        assert_eq!(cfg.supports_vision, Some(true));
        assert_eq!(cfg.supports_audio, Some(false));
        assert_eq!(cfg.max_tokens, Some(8192));
        assert_eq!(cfg.thinking_intensity.as_deref(), Some("high"));
    }

    #[test]
    fn apply_login_platform_providers_copies_context_budget() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        let mut tpl = qwen_template();
        tpl.context_budget_tokens = Some(128_000);
        tpl.models[0].context_budget_tokens = Some(64_000);
        apply_login_platform_providers(&mut providers, &[tpl]);
        let qwen = providers.iter().find(|p| p.id == "qwen").unwrap();
        assert_eq!(qwen.context_budget_tokens, Some(128_000));
        assert_eq!(
            qwen.model_configs
                .get("qwen3.5-plus")
                .and_then(|m| m.context_budget_tokens),
            Some(64_000)
        );
    }

    #[test]
    fn apply_login_provider_api_keys_maps_aliyun_qwen_alias() {
        let mut platform = PlatformSettings::default();
        let templates = vec![qwen_template(), deepseek_template()];
        apply_login_platform_providers(&mut platform.providers, &templates);

        let mut keys = HashMap::new();
        keys.insert("aliyun_qwen".into(), "sk-qwen".into());
        keys.insert("deepseek".into(), "sk-ds".into());
        apply_login_llm_provider_api_keys(&mut platform.providers, &keys);
        assert_eq!(
            platform
                .providers
                .iter()
                .find(|p| p.id == "qwen")
                .unwrap()
                .api_key,
            "sk-qwen"
        );
        assert_eq!(
            platform
                .providers
                .iter()
                .find(|p| p.id == "deepseek")
                .unwrap()
                .api_key,
            "sk-ds"
        );
    }

    #[test]
    fn default_agent_model_is_empty_without_platform_defaults() {
        let user = UserSettings::default();
        assert!(!user.agent_default_models.contains_key("general"));
    }

    #[test]
    fn apply_login_platform_providers_drops_removed_platform_providers() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        apply_login_platform_providers(&mut providers, &[qwen_template(), deepseek_template()]);
        assert_eq!(providers.len(), 2);
        apply_login_platform_providers(&mut providers, &[qwen_template()]);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "qwen");
    }

    #[test]
    fn apply_login_platform_providers_keeps_user_providers() {
        let mut providers = vec![ProviderConfig {
            id: "custom-llm".into(),
            name: "Custom".into(),
            base_url: "https://custom.example/v1".into(),
            api_key: String::new(),
            models: vec!["local".into()],
            reasoning_in_messages: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            context_budget_tokens: None,
            model_configs: HashMap::new(),
            enable_thinking: None,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_protocol: None,
            thinking_intensity: None,
            extra_body: None,
            source: Some("user".into()),
        }];
        apply_login_platform_providers(&mut providers, &[qwen_template()]);
        assert!(providers.iter().any(|p| p.id == "custom-llm"));
        assert!(providers.iter().any(|p| p.id == "qwen"));
    }

    #[test]
    fn login_applies_platform_providers_and_ignores_model_catalog() {
        let mut settings = ModelSettings::default();
        let creds = crate::platform_auth::PlatformLoginCredentials {
            platform_providers: vec![qwen_template()],
            model_catalog: HashMap::from([("qwen".into(), vec!["qwen3.5-plus".into()])]),
            ..Default::default()
        };
        apply_login_credentials_to_model_settings(&mut settings, &creds);
        let qwen = settings.providers.iter().find(|p| p.id == "qwen").unwrap();
        assert_eq!(qwen.models, vec!["qwen3.5-plus", "qwen-next"]);
    }

    #[test]
    fn apply_login_credentials_to_model_settings_creates_providers_from_templates() {
        let mut settings = ModelSettings::default();
        let creds = crate::platform_auth::PlatformLoginCredentials {
            platform_providers: vec![qwen_template()],
            tier_defaults: serde_json::json!({
                "agentModeLlm": {
                    "general": {
                        "fast": { "providerId": "qwen", "model": "qwen-next" }
                    }
                }
            }),
            ..Default::default()
        };
        apply_login_credentials_to_model_settings(&mut settings, &creds);
        assert!(settings.providers.iter().any(|p| p.id == "qwen"));
        let fast = settings
            .agent_mode_llm
            .get("general")
            .and_then(|m| m.get("fast"))
            .expect("platform tier default should be applied");
        assert_eq!(fast.model, "qwen-next");
    }

    /// 平台下发的 `modelId` 必须落到模型配置里：客户端按 id 查表，
    /// 少了它就只能退回派生 id，平台侧配置的 id 等于白配。
    #[test]
    fn apply_login_platform_providers_copies_model_id() {
        let mut providers: Vec<ProviderConfig> = Vec::new();
        let mut tpl = qwen_template();
        tpl.models[0].model_id = Some("0123456789abcdef0123456789abcdef".into());
        // 大写 + 空白：归一化成小写后仍然可用
        tpl.models[1].model_id = Some(" FEDCBA9876543210FEDCBA9876543210 ".into());
        apply_login_platform_providers(&mut providers, &[tpl]);

        let qwen = providers.iter().find(|p| p.id == "qwen").unwrap();
        let first = qwen.model_configs.get("qwen3.5-plus").expect("model config");
        assert_eq!(
            first.model_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        let second = qwen.model_configs.get("qwen-next").expect("model config");
        assert_eq!(
            second.model_id.as_deref(),
            Some("fedcba9876543210fedcba9876543210")
        );

        // 平台没填 / 填坏：不落库，由客户端派生 id 兜底
        let mut tpl = qwen_template();
        tpl.models[0].model_id = None;
        tpl.models[1].model_id = Some("not-a-hex-id".into());
        let mut providers: Vec<ProviderConfig> = Vec::new();
        apply_login_platform_providers(&mut providers, &[tpl]);
        let qwen = providers.iter().find(|p| p.id == "qwen").unwrap();
        assert!(qwen.model_configs["qwen3.5-plus"].model_id.is_none());
        assert!(qwen.model_configs["qwen-next"].model_id.is_none());
    }

    #[test]
    fn apply_configured_llm_providers_injects_keys_and_drops_stale_platform() {
        let mut platform = PlatformSettings::default();
        apply_login_platform_providers(&mut platform.providers, &[deepseek_template()]);
        let configured = vec![crate::server_config::ConfiguredLlmProvider {
            api_key: "sk-config".into(),
            template: qwen_template(),
            ..Default::default()
        }];
        apply_configured_llm_providers(&mut platform, &configured);

        assert_eq!(platform.providers.len(), 1);
        let qwen = &platform.providers[0];
        assert_eq!(qwen.id, "qwen");
        assert_eq!(qwen.source.as_deref(), Some("platform"));
        assert_eq!(qwen.api_key, "sk-config");
        assert_eq!(qwen.models, vec!["qwen3.5-plus", "qwen-next"]);
        assert!(platform.configured_llm_provider_ids.contains("qwen"));

        let without_key = vec![crate::server_config::ConfiguredLlmProvider {
            api_key: String::new(),
            template: qwen_template(),
            ..Default::default()
        }];
        apply_configured_llm_providers(&mut platform, &without_key);
        assert!(platform.providers[0].api_key.is_empty());
    }

    #[test]
    fn apply_configured_llm_providers_applies_extra_body_and_model_overrides() {
        let mut platform = PlatformSettings::default();
        let mut tpl = qwen_template();
        tpl.models[0].max_tokens = Some(8192);
        tpl.models[0].supports_vision = Some(true);
        let configured = vec![crate::server_config::ConfiguredLlmProvider {
            api_key: "sk-local".into(),
            extra_body: Some(serde_json::json!({
                "repetition_penalty": 1.1,
                "top_p": 0.8
            })),
            model_extra_body: HashMap::from([
                (
                    " qwen3.5-plus ".to_string(),
                    serde_json::json!({ "top_p": 0.9 }),
                ),
                ("   ".to_string(), serde_json::json!({ "top_p": 0.7 })),
                (
                    "empty-model".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            template: tpl,
            ..Default::default()
        }];
        apply_configured_llm_providers(&mut platform, &configured);

        let qwen = &platform.providers[0];
        assert_eq!(
            qwen.extra_body,
            Some(serde_json::json!({ "repetition_penalty": 1.1, "top_p": 0.8 }))
        );
        let model = qwen
            .model_configs
            .get("qwen3.5-plus")
            .expect("model config");
        assert_eq!(model.extra_body, Some(serde_json::json!({ "top_p": 0.9 })));
        // Template model parameters coexist with the extra_body overlay.
        assert_eq!(model.max_tokens, Some(8192));
        assert_eq!(model.supports_vision, Some(true));
        assert!(!qwen.model_configs.contains_key("   "));
        assert!(!qwen.model_configs.contains_key("empty-model"));

        // Empty object / omitted extra_body: treated as unset, stale value cleared.
        let without_extra = vec![crate::server_config::ConfiguredLlmProvider {
            api_key: "sk-local".into(),
            extra_body: Some(serde_json::json!({})),
            template: qwen_template(),
            ..Default::default()
        }];
        apply_configured_llm_providers(&mut platform, &without_extra);
        let qwen = &platform.providers[0];
        assert_eq!(qwen.extra_body, None);
        assert_eq!(qwen.model_configs["qwen3.5-plus"].extra_body, None);
    }

    #[test]
    fn finalize_merged_settings_selects_first_keyed_provider_and_model_when_empty() {
        let user = UserSettings::default();
        let mut platform = PlatformSettings::default();
        let configured = vec![
            crate::server_config::ConfiguredLlmProvider {
                api_key: String::new(),
                template: deepseek_template(),
                ..Default::default()
            },
            crate::server_config::ConfiguredLlmProvider {
                api_key: "sk-qwen".into(),
                template: qwen_template(),
                ..Default::default()
            },
        ];
        apply_configured_llm_providers(&mut platform, &configured);

        let merged = finalize_merged_settings(merge_user_platform(&user, &platform));
        assert_eq!(merged.active_provider_id, "qwen");
        assert_eq!(merged.model, "qwen3.5-plus");
        assert_eq!(merged.api_key, "sk-qwen");
        assert!(merged.has_key);
    }

    #[test]
    fn finalize_merged_settings_preserves_explicit_provider_and_model() {
        let user = UserSettings {
            active_provider_id: "deepseek".into(),
            model: "deepseek-v4-flash".into(),
            ..Default::default()
        };
        let mut platform = PlatformSettings::default();
        let configured = vec![
            crate::server_config::ConfiguredLlmProvider {
                api_key: "sk-qwen".into(),
                template: qwen_template(),
                ..Default::default()
            },
            crate::server_config::ConfiguredLlmProvider {
                api_key: "sk-ds".into(),
                template: deepseek_template(),
                ..Default::default()
            },
        ];
        apply_configured_llm_providers(&mut platform, &configured);

        let merged = finalize_merged_settings(merge_user_platform(&user, &platform));
        assert_eq!(merged.active_provider_id, "deepseek");
        assert_eq!(merged.model, "deepseek-v4-flash");
        assert_eq!(merged.api_key, "sk-ds");
    }
}
