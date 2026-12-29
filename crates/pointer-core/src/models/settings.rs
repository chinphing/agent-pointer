use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

/// 单个技能的显式开关。
///
/// 只在用户动过这个技能时才有记录：`On` = 显式加进来，`Off` = 显式关掉
/// （企业 `default_on` 与 agent 自带的 `defaultSkillIds` 都用 `Off` 表达）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillToggle {
    On,
    Off,
}

/// 每个 agent 的技能开关表：`agent_id -> skill_id -> on/off`。
///
/// 没有键 = 没配过，跟随 `defaultSkillIds` + 企业 `default_on`。
pub type AgentSkillState = HashMap<String, BTreeMap<String, SkillToggle>>;

/// Per-model overrides for runtime/API behavior. Unset fields inherit from the parent provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelRuntimeOverrides {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoningInMessages"
    )]
    pub reasoning_in_messages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Nucleus sampling (`top_p` on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "topP")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "maxTokens")]
    pub max_tokens: Option<u32>,
    /// Context budget in tokens; unset inherits the provider default.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "contextBudgetTokens",
        alias = "contextBudgetChars"
    )]
    pub context_budget_tokens: Option<u32>,
    /// Qwen: `enable_thinking` on the chat/completions request.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "enableThinking"
    )]
    pub enable_thinking: Option<bool>,
    /// Qwen: `thinking_budget` when deep thinking is enabled.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingBudget"
    )]
    pub thinking_budget: Option<u32>,
    /// DeepSeek: `reasoning_effort` — `high` or `max`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoningEffort"
    )]
    pub reasoning_effort: Option<String>,
    /// Thinking wire protocol / strategy id (`budget` | `effort` | `openrouter` | …).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingProtocol"
    )]
    pub thinking_protocol: Option<String>,
    /// Unified product thinking intensity: `off` | `low` | `medium` | `high` | `max`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingIntensity"
    )]
    pub thinking_intensity: Option<String>,
    /// Whether the model accepts vision / image understanding input.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "supportsVision"
    )]
    pub supports_vision: Option<bool>,
    /// Whether the model accepts speech-to-text / audio understanding input.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "supportsAudio"
    )]
    pub supports_audio: Option<bool>,
    /// Whether the model can generate images (`image_generate`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "canGenerateImage"
    )]
    pub can_generate_image: Option<bool>,
    /// Whether the model can generate videos (`video_generate`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "canGenerateVideo"
    )]
    pub can_generate_video: Option<bool>,
    /// Hermes-style free-form chat/completions fields (merged into request root on wire).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "extraBody")]
    pub extra_body: Option<Value>,
    /// 平台下发的模型 id（32 位小写 hex，与 `admin` 的 `Resource.id` 同规则）。
    ///
    /// 显式值优先；缺失时客户端按 `sha256(providerId + "\0" + model)` 派生。
    /// 运行时只按 id 查表，不再按「名字 + 服务商猜测」。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "modelId",
        alias = "model_id"
    )]
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(default, rename = "apiKey")]
    pub api_key: String,
    pub models: Vec<String>,
    /// Default for all models under this provider when `model_configs[model]` has no override.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoningInMessages"
    )]
    pub reasoning_in_messages: Option<bool>,
    /// Default creativity when a model has no per-model `temperature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Default nucleus sampling when a model has no per-model `top_p`.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "topP")]
    pub top_p: Option<f32>,
    /// Default max output tokens when a model has no per-model `max_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "maxTokens")]
    pub max_tokens: Option<u32>,
    /// Default context budget (tokens) when a model has no per-model override.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "contextBudgetTokens",
        alias = "contextBudgetChars"
    )]
    pub context_budget_tokens: Option<u32>,
    /// Key = model id string (same as entries in `models`). Values override provider default.
    #[serde(default, rename = "modelConfigs")]
    pub model_configs: HashMap<String, ModelRuntimeOverrides>,
    /// Qwen: default `enable_thinking` for models without a per-model override.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "enableThinking"
    )]
    pub enable_thinking: Option<bool>,
    /// Qwen: default `thinking_budget` when deep thinking is enabled.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingBudget"
    )]
    pub thinking_budget: Option<u32>,
    /// DeepSeek: default `reasoning_effort` — `high` or `max`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoningEffort"
    )]
    pub reasoning_effort: Option<String>,
    /// Thinking wire protocol / strategy id (`budget` | `effort` | `openrouter` | …).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingProtocol"
    )]
    pub thinking_protocol: Option<String>,
    /// Unified product thinking intensity: `off` | `low` | `medium` | `high` | `max`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingIntensity"
    )]
    pub thinking_intensity: Option<String>,
    /// Hermes-style free-form chat/completions fields for all models under this provider
    /// (per-model `extraBody` overlays). Flattened to request root on wire.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "extraBody")]
    pub extra_body: Option<Value>,
    /// Runtime-only provenance: `user` (persisted user layer) or `platform`
    /// (injected by OAuth / login directory). Computed by `merge_user_platform`
    /// on every merge; not a durable attribute — the disk value is re-derived each load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}
/// 一条模型引用（agent 默认 / 媒体生成 / 媒体理解…）。
///
/// **双读单写**：`providerId` + `model` 只用来读老数据；一旦 `modelId` 存在，
/// 序列化只写 id（见 [`Serialize`] 手写实现），不再回写「服务商 + 名字」。
/// 运行时解析统一走 [`resolve_model_ref`] → [`ModelIndex`]，没有第二条分支。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentModelRef {
    #[serde(default, rename = "providerId")]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "modelId",
        alias = "model_id"
    )]
    pub model_id: Option<String>,
}

/// 单写：有 id 就只输出 `modelId`，否则退回老形状。
impl Serialize for AgentModelRef {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        if let Some(id) = self.explicit_model_id() {
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("modelId", &id)?;
            return map.end();
        }
        let mut map = serializer.serialize_map(None)?;
        if !self.provider_id.trim().is_empty() {
            map.serialize_entry("providerId", self.provider_id.trim())?;
        }
        if !self.model.trim().is_empty() {
            map.serialize_entry("model", self.model.trim())?;
        }
        map.end()
    }
}

impl AgentModelRef {
    /// 空引用（未配置）。
    pub fn empty() -> Self {
        Self {
            provider_id: String::new(),
            model: String::new(),
            model_id: None,
        }
    }

    /// 老形状 `(provider, model)`；`modelId` 由 [`ensure_model_ref_ids`] 补齐。
    pub fn legacy(provider_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            model: model.into(),
            model_id: None,
        }
    }

    /// 归一化后的显式模型 id（非 32 位 hex 视为「没下发」）。
    pub fn explicit_model_id(&self) -> Option<String> {
        self.model_id.as_deref().and_then(normalize_model_id)
    }

    /// 是否「选过模型」：有 id 或有老形状的名字都算。
    pub fn is_configured(&self) -> bool {
        self.explicit_model_id().is_some() || !self.model.trim().is_empty()
    }

    pub fn from_json_value_flexible(v: serde_json::Value) -> Option<Self> {
        use serde_json::Value;
        match v {
            Value::String(s) => {
                if s.trim().is_empty() {
                    return None;
                }
                Some(Self::legacy(String::new(), s))
            }
            Value::Object(map) => {
                let pid = map
                    .get("providerId")
                    .or_else(|| map.get("provider_id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                let model = map
                    .get("model")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim();
                let model_id = map
                    .get("modelId")
                    .or_else(|| map.get("model_id"))
                    .and_then(|x| x.as_str())
                    .and_then(normalize_model_id);
                if model.is_empty() && model_id.is_none() {
                    return None;
                }
                Some(Self {
                    provider_id: pid.to_string(),
                    model: model.to_string(),
                    model_id,
                })
            }
            _ => None,
        }
    }

    pub fn ensure_provider_or(&mut self, fallback_active_provider: &str) {
        // 有 id 的引用由 [`resolve_model_ref`] 决定服务商，不在这里猜。
        if self.explicit_model_id().is_some() {
            return;
        }
        if self.provider_id.trim().is_empty() {
            self.provider_id = fallback_active_provider.trim().to_string();
        }
    }
}

fn deserialize_agent_default_models<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, AgentModelRef>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: HashMap<String, serde_json::Value> = HashMap::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| AgentModelRef::from_json_value_flexible(v).map(|r| (k, r)))
        .collect())
}

fn serialize_agent_default_models<S>(
    map: &HashMap<String, AgentModelRef>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeMap;
    let mut m = serializer.serialize_map(Some(map.len()))?;
    for (k, v) in map {
        m.serialize_entry(k, v)?;
    }
    m.end()
}
/// Independent models for media understanding / generation (does not switch the primary chat model).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaModelOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<AgentModelRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AgentModelRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<AgentModelRef>,
    /// Image generation tool (`image_generate`); defaults to Qwen Wan 2.7 or Doubao Seedream.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "imageGeneration"
    )]
    pub image_generation: Option<AgentModelRef>,
    /// Video generation tool (`video_generate`); defaults to Qwen Wan 2.7 or Doubao Seedance 1.5.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "videoGeneration"
    )]
    pub video_generation: Option<AgentModelRef>,
}
/// Whether to persist/stream reasoning and send `reasoning_content` on the next request,
/// for the **active** provider + **current** `settings.model`.
///
/// Default is **off**: reasoning is only carried when a provider (or per-model
/// override) explicitly opts in via `reasoningInMessages: true`. DeepSeek-style
/// thinking models that require `reasoning_content` round-trip must set it explicitly.
pub fn effective_reasoning_in_messages(settings: &ModelSettings) -> bool {
    explain_reasoning_in_messages(settings).value
}

/// 诊断用：解释 `effective_reasoning_in_messages` 的取值、来源与命中方式。
///
/// 只读 `settings`，不改变任何取值逻辑；`effective_reasoning_in_messages` 直接复用
/// 本函数的结果，保证日志与实际取值永不分叉。
#[derive(Debug, Clone)]
pub struct ReasoningInMessagesExplain {
    /// 最终生效值（与 `effective_reasoning_in_messages` 完全一致）。
    pub value: bool,
    /// provider 命中方式：`find`（按 `active_provider_id` 命中）、
    /// `first-fallback`（回落 `providers.first()`）、`none`（无可用 provider）。
    pub provider_match: &'static str,
    /// 实际参与计算的 provider id；`none` 时为 `None`。
    pub provider_id: Option<String>,
    /// 取值来源：`model-override`（模型级显式值）、`provider-default`（provider 级显式值）、
    /// `default-false`（两级都未配置，回落默认关）、`no-provider`（无可用 provider）。
    pub source: &'static str,
    /// provider 级原始值（`reasoningInMessages`）。
    pub provider_level: Option<bool>,
    /// 当前 `settings.model` 的模型级原始值（`modelConfigs[model].reasoningInMessages`）。
    pub model_level: Option<bool>,
}

pub fn explain_reasoning_in_messages(settings: &ModelSettings) -> ReasoningInMessagesExplain {
    let mut explain = ReasoningInMessagesExplain {
        value: false,
        provider_match: "none",
        provider_id: None,
        source: "no-provider",
        provider_level: None,
        model_level: None,
    };
    let provider = match settings
        .providers
        .iter()
        .find(|p| p.id == settings.active_provider_id)
    {
        Some(p) => {
            explain.provider_match = "find";
            p
        }
        None => match settings.providers.first() {
            Some(p) => {
                explain.provider_match = "first-fallback";
                p
            }
            None => return explain,
        },
    };
    explain.provider_id = Some(provider.id.clone());
    explain.provider_level = provider.reasoning_in_messages;
    let model = settings.model.trim();
    explain.model_level = provider
        .model_configs
        .get(model)
        .and_then(|over| over.reasoning_in_messages);
    if let Some(v) = explain.model_level {
        explain.value = v;
        explain.source = "model-override";
        return explain;
    }
    match provider.reasoning_in_messages {
        Some(v) => {
            explain.value = v;
            explain.source = "provider-default";
        }
        None => {
            explain.value = false;
            explain.source = "default-false";
        }
    }
    explain
}

pub const DEFAULT_MODEL_TEMPERATURE: f32 = 0.7;
pub const DEFAULT_MODEL_TOP_P: f32 = 0.95;
pub const DEFAULT_MODEL_MAX_TOKENS: u32 = 16_384;
/// Qwen `thinking_budget` when deep thinking is enabled and no explicit budget is set.
pub const DEFAULT_THINKING_BUDGET: u32 = 2048;

pub(crate) fn active_provider_and_model(
    settings: &ModelSettings,
) -> Option<(&ProviderConfig, &str)> {
    let provider = settings
        .providers
        .iter()
        .find(|p| p.id == settings.active_provider_id)
        .or_else(|| settings.providers.first())?;
    let model = settings.model.trim();
    if model.is_empty() {
        return None;
    }
    Some((provider, model))
}

/// Creativity (`temperature`) for the **active** provider + **current** `settings.model`.
pub fn effective_temperature(settings: &ModelSettings) -> f32 {
    if let Some((p, model)) = active_provider_and_model(settings) {
        if let Some(t) = p.model_configs.get(model).and_then(|o| o.temperature) {
            return t;
        }
        if let Some(t) = p.temperature {
            return t;
        }
    }
    if settings.temperature.is_finite() && settings.temperature >= 0.0 {
        settings.temperature
    } else {
        DEFAULT_MODEL_TEMPERATURE
    }
}

/// Wire JSON number with at most 2 decimal places.
///
/// `0.7f32` is not binary-exact; serde emits `0.699999988079071` and DashScope
/// rejects it (`HTTP 400` code `1210`, 小数点最多 2 位).
pub fn json_number_max_2dp(v: f32) -> serde_json::Value {
    json_number_max_2dp_f64(v as f64)
}

pub fn json_number_max_2dp_f64(v: f64) -> serde_json::Value {
    if !v.is_finite() {
        log::warn!("sampling number is not finite ({v}), sending 0");
        return serde_json::json!(0);
    }
    let cents = (v * 100.0).round() as i64;
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    let s = if frac == 0 {
        format!("{sign}{whole}")
    } else if frac.is_multiple_of(10) {
        format!("{sign}{whole}.{}", frac / 10)
    } else {
        format!("{sign}{whole}.{frac:02}")
    };
    serde_json::from_str(&s).unwrap_or_else(|e| {
        log::warn!("sampling number parse failed for {s}: {e}; sending 0");
        serde_json::json!(0)
    })
}

/// Round root `temperature` / `top_p` after extra_body flatten (chat/completions wire).
pub fn round_chat_sampling_numbers_on_wire(body: &mut serde_json::Value) {
    let Some(obj) = body.as_object_mut() else {
        log::warn!("chat wire body is not a JSON object; skip sampling rounding");
        return;
    };
    for key in ["temperature", "top_p"] {
        match obj.get(key) {
            Some(serde_json::Value::Number(n)) => {
                let Some(f) = n.as_f64() else {
                    log::warn!("chat wire {key} is not a finite JSON number; leaving as-is");
                    continue;
                };
                obj.insert(key.to_string(), json_number_max_2dp_f64(f));
            }
            Some(other) => {
                log::warn!("chat wire {key} is not a number ({other}); leaving as-is");
            }
            None => {}
        }
    }
}

/// Nucleus sampling (`top_p`) for the **active** provider + **current** `settings.model`.
pub fn effective_top_p(settings: &ModelSettings) -> f32 {
    let raw = if let Some((p, model)) = active_provider_and_model(settings) {
        if let Some(t) = p.model_configs.get(model).and_then(|o| o.top_p) {
            t
        } else if let Some(t) = p.top_p {
            t
        } else {
            DEFAULT_MODEL_TOP_P
        }
    } else {
        DEFAULT_MODEL_TOP_P
    };
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        DEFAULT_MODEL_TOP_P
    }
}

/// Max output tokens for the **active** provider + **current** `settings.model`.
pub fn effective_max_tokens(settings: &ModelSettings) -> u32 {
    if let Some((p, model)) = active_provider_and_model(settings) {
        if let Some(n) = p.model_configs.get(model).and_then(|o| o.max_tokens) {
            return n.max(64);
        }
        if let Some(n) = p.max_tokens {
            return n.max(64);
        }
    }
    settings.max_tokens.max(64)
}

/// Max output tokens **declared by the active provider or model itself**.
///
/// `None` when the value would only come from the user's own output setting.
/// Callers that need a real API limit — media understanding reserves room for a
/// visible answer on top of the thinking budget — must not treat that preference
/// as one.
pub(crate) fn declared_max_tokens(settings: &ModelSettings) -> Option<u32> {
    let (p, model) = active_provider_and_model(settings)?;
    if let Some(n) = p.model_configs.get(model).and_then(|o| o.max_tokens) {
        return Some(n.max(64));
    }
    p.max_tokens.map(|n| n.max(64))
}

pub const CONTEXT_BUDGET_TOKENS_FLOOR: u32 = 4096;
pub const CONTEXT_BUDGET_TOKENS_CEILING: u32 = 2_097_152;
/// Previous product defaults: decimal 100k/120k and 100/120 Ki.
const LEGACY_CONTEXT_BUDGET_TOKENS: [u32; 4] = [100_000, 102_400, 120_000, 122_880];

pub fn clamp_context_budget_tokens(n: u32) -> u32 {
    n.clamp(CONTEXT_BUDGET_TOKENS_FLOOR, CONTEXT_BUDGET_TOKENS_CEILING)
}

/// Map old product defaults to the current 256K default; otherwise clamp.
pub fn migrate_legacy_context_budget_tokens(n: u32) -> u32 {
    if LEGACY_CONTEXT_BUDGET_TOKENS.contains(&n) {
        default_context_budget_tokens()
    } else {
        clamp_context_budget_tokens(n)
    }
}

fn migrate_provider_context_budget(provider: &mut ProviderConfig, global_ctx: u32) {
    match provider.context_budget_tokens {
        None => provider.context_budget_tokens = Some(global_ctx),
        Some(n) => {
            let migrated = migrate_legacy_context_budget_tokens(n);
            if migrated != n {
                log::info!(
                    "settings: migrate provider {} context_budget_tokens {} -> {}",
                    provider.id,
                    n,
                    migrated
                );
            }
            provider.context_budget_tokens = Some(migrated);
        }
    }
    for (model_id, over) in provider.model_configs.iter_mut() {
        if let Some(n) = over.context_budget_tokens {
            let migrated = migrate_legacy_context_budget_tokens(n);
            if migrated != n {
                log::info!(
                    "settings: migrate model {}/{} context_budget_tokens {} -> {}",
                    provider.id,
                    model_id,
                    n,
                    migrated
                );
                over.context_budget_tokens = Some(migrated);
            }
        }
    }
}

/// Context budget for the **active** provider + **current** `settings.model`.
pub fn effective_context_budget_tokens(settings: &ModelSettings) -> u32 {
    if let Some((p, model)) = active_provider_and_model(settings) {
        if let Some(n) = p
            .model_configs
            .get(model)
            .and_then(|o| o.context_budget_tokens)
        {
            return migrate_legacy_context_budget_tokens(n);
        }
        if let Some(n) = p.context_budget_tokens {
            return migrate_legacy_context_budget_tokens(n);
        }
    }
    migrate_legacy_context_budget_tokens(settings.context_budget_tokens)
}

/// Migrate legacy global `temperature` / `max_tokens` / `context_budget_tokens`
/// onto each provider default.
///
/// Do **not** auto-fill `model_configs` for every model: an empty entry means「同上」(inherit
/// provider). Filling per-model entries on load made「同上」 impossible to persist.
pub fn ensure_provider_generation_defaults(settings: &mut ModelSettings) {
    let global_temp = if settings.temperature.is_finite() && settings.temperature >= 0.0 {
        settings.temperature
    } else {
        DEFAULT_MODEL_TEMPERATURE
    };
    let global_max = settings.max_tokens.max(64);
    let global_ctx = migrate_legacy_context_budget_tokens(settings.context_budget_tokens);
    if global_ctx != settings.context_budget_tokens {
        log::info!(
            "settings: migrate legacy context_budget_tokens {} -> {}",
            settings.context_budget_tokens,
            global_ctx
        );
        settings.context_budget_tokens = global_ctx;
    }
    for provider in &mut settings.providers {
        if provider.temperature.is_none() {
            provider.temperature = Some(global_temp);
        }
        if provider.top_p.is_none() {
            provider.top_p = Some(DEFAULT_MODEL_TOP_P);
        }
        if provider.max_tokens.is_none() {
            provider.max_tokens = Some(global_max);
        }
        migrate_provider_context_budget(provider, global_ctx);
    }
}

/// Capability flags are catalog / user settings only. Do not infer from URL or model name.
pub fn ensure_provider_model_capability_defaults(_settings: &mut ModelSettings) {}

/// 平台模型 id 的长度：16 字节随机数 → 32 位小写 hex（与 `admin` 的 `random_id()` 同规则）。
pub const MODEL_ID_HEX_LEN: usize = 32;

/// 归一化平台下发的模型 id：只认 32 位 hex，统一转小写。
///
/// 形态不对的 id 一律当作「没下发」——客户端宁可退回派生 id，也不能拿一个
/// 拼错的键去查表（查不到就是能力全丢）。
pub fn normalize_model_id(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.len() == MODEL_ID_HEX_LEN && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(id)
    } else {
        None
    }
}

/// 老数据没有显式 `modelId` 时的派生 id：
/// `sha256(provider_id + "\0" + model_name)` 的前 32 位小写 hex。
///
/// 必须带上 `provider_id`：同名模型挂在不同服务商下要拿到不同 id，
/// 否则一个服务商的能力会遮蔽另一个。
pub fn derived_model_id(provider_id: &str, model_name: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(provider_id.trim().as_bytes());
    hasher.update([0u8]);
    hasher.update(model_name.trim().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(MODEL_ID_HEX_LEN);
    for byte in digest.iter().take(MODEL_ID_HEX_LEN / 2) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 模型能力四项：新建时固化，读取端只查表。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub supports_vision: bool,
    pub supports_audio: bool,
    pub can_generate_image: bool,
    pub can_generate_video: bool,
}

impl ModelCapabilities {
    fn from_overrides(over: &ModelRuntimeOverrides) -> Self {
        Self {
            supports_vision: over.supports_vision.unwrap_or(false),
            supports_audio: over.supports_audio.unwrap_or(false),
            can_generate_image: over.can_generate_image.unwrap_or(false),
            can_generate_video: over.can_generate_video.unwrap_or(false),
        }
    }
}

/// 模型索引里的一条记录：`model_id` 是唯一键。
#[derive(Debug, Clone)]
pub struct ModelRecord {
    pub model_id: String,
    pub name: String,
    pub provider_id: String,
    pub capabilities: ModelCapabilities,
    pub params: ModelRuntimeOverrides,
}

/// `model_id → ModelRecord` 查找表。
///
/// 显式 `modelId` 优先、缺失用派生 id；同名模型挂在不同服务商下是两条独立记录。
#[derive(Debug, Clone, Default)]
pub struct ModelIndex {
    by_id: HashMap<String, ModelRecord>,
}

impl ModelIndex {
    pub fn from_settings(settings: &ModelSettings) -> Self {
        Self::from_providers(&settings.providers)
    }

    /// 索引只依赖服务商目录（`models` ∪ `modelConfigs`），与其余设置无关。
    pub fn from_providers(providers: &[ProviderConfig]) -> Self {
        let mut by_id: HashMap<String, ModelRecord> = HashMap::new();
        for provider in providers {
            let provider_id = provider.id.trim();
            if provider_id.is_empty() {
                continue;
            }
            // 模型清单 ∪ 只出现在 modelConfigs 里的模型：两个来源都算「登记过」。
            let mut names: Vec<&str> = provider.models.iter().map(String::as_str).collect();
            names.extend(provider.model_configs.keys().map(String::as_str));
            names.sort_unstable();
            names.dedup();
            for name in names {
                let name = name.trim();
                if name.is_empty() {
                    continue;
                }
                let params = provider.model_configs.get(name).cloned().unwrap_or_default();
                let model_id =
                    explicit_model_id(&params).unwrap_or_else(|| derived_model_id(provider_id, name));
                let record = ModelRecord {
                    model_id: model_id.clone(),
                    name: name.to_string(),
                    provider_id: provider_id.to_string(),
                    capabilities: ModelCapabilities::from_overrides(&params),
                    params,
                };
                if let Some(prev) = by_id.insert(model_id.clone(), record) {
                    log::warn!(
                        "model index: duplicate model id {model_id}: {provider_id}/{name} shadows {}/{}",
                        prev.provider_id,
                        prev.name
                    );
                }
            }
        }
        Self { by_id }
    }

    pub fn get(&self, model_id: &str) -> Option<&ModelRecord> {
        self.by_id.get(model_id.trim())
    }

    /// 遍历全部记录（顺序不保证）：只在「按名字找」时用。
    pub fn iter(&self) -> impl Iterator<Item = &ModelRecord> {
        self.by_id.values()
    }

    /// 按 `(provider, model name)` 解析：显式 id 优先、派生兜底，再查表。
    pub fn resolve(
        &self,
        settings: &ModelSettings,
        provider_id: &str,
        model_name: &str,
    ) -> Option<&ModelRecord> {
        let model_id = model_id_for(settings, provider_id, model_name)?;
        self.get(&model_id)
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

fn explicit_model_id(params: &ModelRuntimeOverrides) -> Option<String> {
    params.model_id.as_deref().and_then(normalize_model_id)
}

/// `(provider, model name)` → 全局模型 id：显式 `modelId` 优先，缺失用派生 id。
///
/// 只算 id，不判断模型是否登记过——是否已知由 [`ModelIndex`] 回答。
pub fn model_id_for(
    settings: &ModelSettings,
    provider_id: &str,
    model_name: &str,
) -> Option<String> {
    let name = model_name.trim();
    let provider_id = provider_id.trim();
    if name.is_empty() || provider_id.is_empty() {
        return None;
    }
    let explicit = settings
        .providers
        .iter()
        .find(|p| p.id == provider_id)
        .and_then(|p| p.model_configs.get(name))
        .and_then(explicit_model_id);
    Some(explicit.unwrap_or_else(|| derived_model_id(provider_id, name)))
}

/// 当前生效模型的全局 id（`active_provider_id` + `settings.model`）。
pub fn active_model_id(settings: &ModelSettings) -> Option<String> {
    model_id_for(settings, &settings.active_provider_id, &settings.model)
}

/// 解析结果：`model_id` 是权威键，`provider_id` / `model` 是从索引里反查出来的
/// 落地值（下游要拿 base_url / api_key 时用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModelRef {
    pub model_id: String,
    pub provider_id: String,
    pub model: String,
}

impl ResolvedModelRef {
    /// 落成一条引用（写盘用：序列化只输出 `modelId`）。
    pub fn to_ref(&self) -> AgentModelRef {
        AgentModelRef {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            model_id: Some(self.model_id.clone()),
        }
    }
}

/// **唯一**的引用解析入口：`modelId` → `ModelIndex`，老形状 `(provider, model)`
/// → `model_id_for` → `ModelIndex`。
///
/// 顺序固定，不再有第二套分支：
/// 1. 有显式 id 且索引里查得到 → 用索引记录；
/// 2. 老形状 `(provider, model)` 齐全 → `model_id_for` 算 id 再查表；
/// 3. 只有模型名（老字符串形状）→ 按 [`resolve_model_ref_by_name`] 的优先级找；
/// 4. 都没有 → `None`（未配置）。
///
/// 索引里查不到但老形状齐全时，仍返回老形状 + 算出的 id：宁可沿用用户显式写下的
/// 服务商，也不要因为「目录里暂时没有」把正在用的模型判死。
pub fn resolve_model_ref(
    settings: &ModelSettings,
    model_id: Option<&str>,
    provider_id: &str,
    model: &str,
) -> Option<ResolvedModelRef> {
    let index = ModelIndex::from_settings(settings);
    resolve_model_ref_with(&index, &settings.providers, model_id, provider_id, model)
}

/// [`resolve_model_ref`] 的无设置版本：索引 + 服务商目录已经建好时用（迁移里要
/// 一边改设置一边解析，借用不能重叠）。
fn resolve_model_ref_with(
    index: &ModelIndex,
    providers: &[ProviderConfig],
    model_id: Option<&str>,
    provider_id: &str,
    model: &str,
) -> Option<ResolvedModelRef> {
    if let Some(id) = model_id.and_then(normalize_model_id) {
        if let Some(record) = index.get(&id) {
            return Some(ResolvedModelRef {
                model_id: record.model_id.clone(),
                provider_id: record.provider_id.clone(),
                model: record.name.clone(),
            });
        }
        // id 对、目录里没有：用引用自带的 provider/model 兜底，仍以 id 为准。
        let provider_id = provider_id.trim();
        let model = model.trim();
        if !provider_id.is_empty() && !model.is_empty() {
            warn_unknown_model_once(provider_id, model, &id);
            return Some(ResolvedModelRef {
                model_id: id,
                provider_id: provider_id.to_string(),
                model: model.to_string(),
            });
        }
        warn_unknown_model_once("", "", &id);
        return None;
    }
    let provider_id = provider_id.trim();
    let model = model.trim();
    if !provider_id.is_empty() && !model.is_empty() {
        let id = model_id_for_providers(providers, provider_id, model)
            .unwrap_or_else(|| derived_model_id(provider_id, model));
        if let Some(record) = index.get(&id) {
            return Some(ResolvedModelRef {
                model_id: record.model_id.clone(),
                provider_id: record.provider_id.clone(),
                model: record.name.clone(),
            });
        }
        warn_unknown_model_once(provider_id, model, &id);
        return Some(ResolvedModelRef {
            model_id: id,
            provider_id: provider_id.to_string(),
            model: model.to_string(),
        });
    }
    if !model.is_empty() {
        return resolve_model_ref_by_name_with(index, providers, model);
    }
    None
}

/// [`model_id_for`] 的无设置版本（只读服务商目录）。
fn model_id_for_providers(
    providers: &[ProviderConfig],
    provider_id: &str,
    model_name: &str,
) -> Option<String> {
    let name = model_name.trim();
    let provider_id = provider_id.trim();
    if name.is_empty() || provider_id.is_empty() {
        return None;
    }
    let explicit = providers
        .iter()
        .find(|p| p.id == provider_id)
        .and_then(|p| p.model_configs.get(name))
        .and_then(explicit_model_id);
    Some(explicit.unwrap_or_else(|| derived_model_id(provider_id, name)))
}

/// 只有一个模型名时按优先级找服务商：**平台优先 → 有密钥者 → 否则不猜**。
///
/// 「不猜」是硬要求：同名模型挂在两个用户服务商下、又都没配密钥时，猜错一个
/// 会让请求打到没有密钥的服务商上，而且用户看不出来错在哪。这种情况返回
/// `None` 并 WARN，让调用方按「未配置」处理。
pub fn resolve_model_ref_by_name(
    settings: &ModelSettings,
    model_name: &str,
) -> Option<ResolvedModelRef> {
    let index = ModelIndex::from_settings(settings);
    resolve_model_ref_by_name_with(&index, &settings.providers, model_name)
}

fn resolve_model_ref_by_name_with(
    index: &ModelIndex,
    providers: &[ProviderConfig],
    model_name: &str,
) -> Option<ResolvedModelRef> {
    let name = model_name.trim();
    if name.is_empty() {
        return None;
    }
    let candidates: Vec<&ModelRecord> =
        index.iter().filter(|record| record.name == name).collect();
    if candidates.is_empty() {
        warn_unknown_model_once("", name, &derived_model_id("", name));
        return None;
    }
    let platform: Vec<&ModelRecord> = candidates
        .iter()
        .copied()
        .filter(|record| provider_is_platform(providers, &record.provider_id))
        .collect();
    let chosen = pick_candidate(platform, name)
        .or_else(|| {
            let keyed: Vec<&ModelRecord> = candidates
                .iter()
                .copied()
                .filter(|record| provider_has_key(providers, &record.provider_id))
                .collect();
            pick_candidate(keyed, name)
        })
        .or_else(|| {
            // 只有一个候选时不算歧义，直接用它。
            candidates
                .len()
                .eq(&1)
                .then(|| candidates.first().copied())
                .flatten()
        });
    let Some(record) = chosen else {
        log::warn!(
            "model index: unresolved model name {name} ({} candidates, none platform-owned or keyed); leaving unset",
            candidates.len()
        );
        return None;
    };
    Some(ResolvedModelRef {
        model_id: record.model_id.clone(),
        provider_id: record.provider_id.clone(),
        model: record.name.clone(),
    })
}

/// 同优先级里挑一个：多个候选时取第一个并 WARN（可解释，不静默）。
fn pick_candidate<'a>(pool: Vec<&'a ModelRecord>, name: &str) -> Option<&'a ModelRecord> {
    match pool.len() {
        0 => None,
        1 => pool.first().copied(),
        _ => {
            let first = pool.first().copied();
            log::warn!(
                "model index: ambiguous model name {name} under {} providers; picking {}",
                pool.len(),
                first.map(|r| r.provider_id.as_str()).unwrap_or("")
            );
            first
        }
    }
}

fn provider_is_platform(providers: &[ProviderConfig], provider_id: &str) -> bool {
    providers
        .iter()
        .any(|p| p.id == provider_id && p.source.as_deref() == Some("platform"))
}

fn provider_has_key(providers: &[ProviderConfig], provider_id: &str) -> bool {
    providers
        .iter()
        .any(|p| p.id == provider_id && !p.api_key.trim().is_empty())
}

/// 把设置里**所有**模型引用就地迁移成 `modelId`（双读单写里的「写」）。
///
/// 幂等：已经有 id 的引用只做归一（非法 id 当作没下发），不会再变出第二份真相。
/// 迁移只改 `model_id` 与从索引反查出来的 `provider_id`/`model`，不动档位参数。
pub fn ensure_model_ref_ids(settings: &mut ModelSettings) -> ModelRefIdReport {
    ensure_model_ref_ids_in(
        &settings.providers,
        &mut settings.agent_default_models,
        &mut settings.media_model_overrides,
        &mut settings.media_understanding,
        &mut settings.web_search_llm,
        &mut settings.agent_mode_llm,
        &mut settings.computer_pipeline_llm,
    )
}

/// [`ensure_model_ref_ids`] 的用户层版本：`settings.json` 落盘前把引用收敛成 id。
pub fn ensure_user_settings_model_ref_ids(user: &mut UserSettings) -> ModelRefIdReport {
    ensure_model_ref_ids_in(
        &user.providers,
        &mut user.agent_default_models,
        &mut user.media_model_overrides,
        &mut user.media_understanding,
        &mut user.web_search_llm,
        &mut user.agent_mode_llm,
        &mut user.computer_pipeline_llm,
    )
}

#[allow(clippy::too_many_arguments)]
fn ensure_model_ref_ids_in(
    providers_in: &[ProviderConfig],
    agent_default_models: &mut HashMap<String, AgentModelRef>,
    media_model_overrides: &mut MediaModelOverrides,
    media_understanding: &mut HashMap<String, ComputerTierLlmConfig>,
    web_search_llm: &mut ComputerTierLlmConfig,
    agent_mode_llm: &mut HashMap<String, HashMap<String, ComputerTierLlmConfig>>,
    computer_pipeline_llm: &mut ComputerPipelineLlmSettings,
) -> ModelRefIdReport {
    // 解析只依赖服务商目录：先拍一张快照 + 建一次索引，再改设置（借用不重叠）。
    let providers = providers_in.to_vec();
    let index = ModelIndex::from_providers(&providers);
    let mut report = ModelRefIdReport::default();
    for r in agent_default_models.values_mut() {
        normalize_ref_in_place(&index, &providers, r, &mut report);
    }
    let media = media_model_overrides;
    for r in [
        media.image.as_mut(),
        media.audio.as_mut(),
        media.video.as_mut(),
        media.image_generation.as_mut(),
        media.video_generation.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        normalize_ref_in_place(&index, &providers, r, &mut report);
    }

    for cfg in media_understanding.values_mut() {
        normalize_tier_cfg_in_place(&index, &providers, cfg, &mut report);
    }
    normalize_tier_cfg_in_place(&index, &providers, web_search_llm, &mut report);
    for inner in agent_mode_llm.values_mut() {
        for cfg in inner.values_mut() {
            normalize_tier_cfg_in_place(&index, &providers, cfg, &mut report);
        }
    }

    let pipeline = computer_pipeline_llm;
    for (id, provider, model) in [
        (
            &mut pipeline.decision_model_id,
            &mut pipeline.decision_provider_id,
            &mut pipeline.decision,
        ),
        (
            &mut pipeline.position_model_id,
            &mut pipeline.position_provider_id,
            &mut pipeline.position,
        ),
        (
            &mut pipeline.verify_model_id,
            &mut pipeline.verify_provider_id,
            &mut pipeline.verify,
        ),
        (
            &mut pipeline.locate_model_id,
            &mut pipeline.locate_provider_id,
            &mut pipeline.locate,
        ),
        (
            &mut pipeline.locate_verify_model_id,
            &mut pipeline.locate_verify_provider_id,
            &mut pipeline.locate_verify,
        ),
    ] {
        normalize_slot_in_place(&index, &providers, id, provider, model, &mut report);
    }
    for tier in pipeline.by_tier.values_mut() {
        for (id, provider, model) in [
            (
                &mut tier.locate_model_id,
                &mut tier.locate_provider_id,
                &mut tier.locate,
            ),
            (
                &mut tier.locate_verify_model_id,
                &mut tier.locate_verify_provider_id,
                &mut tier.locate_verify,
            ),
            (
                &mut tier.verify_model_id,
                &mut tier.verify_provider_id,
                &mut tier.verify,
            ),
        ] {
            normalize_slot_in_place(&index, &providers, id, provider, model, &mut report);
        }
    }
    report
}

/// [`ensure_model_ref_ids`] 的结果：迁移了几条、有几条解析不出来。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelRefIdReport {
    pub resolved: usize,
    pub unresolved: usize,
}

fn normalize_ref_in_place(
    index: &ModelIndex,
    providers: &[ProviderConfig],
    r: &mut AgentModelRef,
    report: &mut ModelRefIdReport,
) {
    if !r.is_configured() {
        r.model_id = None;
        return;
    }
    match resolve_model_ref_with(
        index,
        providers,
        r.model_id.as_deref(),
        &r.provider_id,
        &r.model,
    ) {
        Some(resolved) => {
            r.provider_id = resolved.provider_id;
            r.model = resolved.model;
            r.model_id = persisted_model_id(providers, &r.provider_id, &r.model);
            report.resolved += 1;
        }
        None => report.unresolved += 1,
    }
}

fn normalize_tier_cfg_in_place(
    index: &ModelIndex,
    providers: &[ProviderConfig],
    cfg: &mut ComputerTierLlmConfig,
    report: &mut ModelRefIdReport,
) {
    if !cfg.is_configured() {
        cfg.model_id = None;
        return;
    }
    match resolve_model_ref_with(
        index,
        providers,
        cfg.model_id.as_deref(),
        &cfg.provider_id,
        &cfg.model,
    ) {
        Some(resolved) => {
            cfg.provider_id = resolved.provider_id;
            cfg.model = resolved.model;
            cfg.model_id = persisted_model_id(providers, &cfg.provider_id, &cfg.model);
            report.resolved += 1;
        }
        None => report.unresolved += 1,
    }
}

/// 只有平台真的下发过 id 才落盘。
///
/// 派生 id（`sha256(provider + model)`）是本地算出来的键：写进设置后前端按 id
/// 查不到表，模型选择器会显示「未设置」；而老形状 `(providerId, model)` 两边都能读。
/// 所以「写只写 id」只对**显式下发**的 id 成立，其余仍写老形状。
fn persisted_model_id(
    providers: &[ProviderConfig],
    provider_id: &str,
    model: &str,
) -> Option<String> {
    let provider_id = provider_id.trim();
    let name = model.trim();
    if provider_id.is_empty() || name.is_empty() {
        return None;
    }
    providers
        .iter()
        .find(|p| p.id == provider_id)
        .and_then(|p| p.model_configs.get(name))
        .and_then(explicit_model_id)
}

fn normalize_slot_in_place(
    index: &ModelIndex,
    providers: &[ProviderConfig],
    model_id: &mut Option<String>,
    provider_id: &mut String,
    model: &mut String,
    report: &mut ModelRefIdReport,
) {
    let configured = model_id.as_deref().and_then(normalize_model_id).is_some()
        || !model.trim().is_empty();
    if !configured {
        *model_id = None;
        return;
    }
    match resolve_model_ref_with(index, providers, model_id.as_deref(), provider_id, model) {
        Some(resolved) => {
            *provider_id = resolved.provider_id;
            *model = resolved.model;
            *model_id = persisted_model_id(providers, provider_id, model);
            report.resolved += 1;
        }
        None => report.unresolved += 1,
    }
}

/// 查不到的模型只告警一次：这是数据错误，不是默认值。
fn warn_unknown_model_once(provider_id: &str, model: &str, model_id: &str) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let key = format!("{}\u{0}{}", provider_id.trim(), model.trim());
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = match seen.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.insert(key) {
        log::warn!(
            "model index: unknown model provider={} model={} model_id={model_id}; capabilities treated as unsupported",
            provider_id.trim(),
            model.trim()
        );
    }
}

/// 能力三项（视觉 / 图像生成 / 视频生成）：**只按 id 查表**。
///
/// 查不到就是不支持：不回落 `providers.first()`，也不按名字启发——回落到第一个
/// 服务商会让「B 服务商下的同名模型」误用 A 服务商的能力。
pub fn model_capability_flags(
    settings: &ModelSettings,
    provider_id: &str,
    model: &str,
) -> (bool, bool, bool) {
    let index = ModelIndex::from_settings(settings);
    match index.resolve(settings, provider_id, model) {
        Some(record) => (
            record.capabilities.supports_vision,
            record.capabilities.can_generate_image,
            record.capabilities.can_generate_video,
        ),
        None => {
            let model_id = model_id_for(settings, provider_id, model)
                .unwrap_or_else(|| derived_model_id(provider_id, model));
            warn_unknown_model_once(provider_id, model, &model_id);
            (false, false, false)
        }
    }
}

pub fn default_media_generation_overrides() -> MediaModelOverrides {
    // 平台模型配置全部由平台下发；本地不再内置图片/视频生成默认模型。
    MediaModelOverrides::default()
}

/// Build `extra_body` object from legacy `thinkingEnabled` / `thinkingBudget` (disk migration).
pub fn legacy_thinking_to_extra_body(enable: Option<bool>, budget: Option<u32>) -> Option<Value> {
    if enable.is_none() && budget.is_none() {
        return None;
    }
    let mut m = Map::new();
    if let Some(b) = enable {
        m.insert("enable_thinking".into(), Value::Bool(b));
    }
    if let Some(n) = budget.filter(|&n| n > 0) {
        m.insert(
            "thinking_budget".into(),
            Value::Number(serde_json::Number::from(n)),
        );
    }
    if m.is_empty() {
        None
    } else {
        Some(Value::Object(m))
    }
}

/// Shallow-merge two JSON objects; `overlay` keys replace `base`. If one side is not an object, returns a clone of the non-base side when possible.
pub fn merge_shallow_json_objects(base: Option<&Value>, overlay: Option<&Value>) -> Option<Value> {
    match (base, overlay) {
        (None, None) => None,
        (Some(b), None) => Some(b.clone()),
        (None, Some(o)) => Some(o.clone()),
        (Some(b), Some(o)) => match (b, o) {
            (Value::Object(a), Value::Object(c)) => {
                let mut out = a.clone();
                for (k, v) in c {
                    out.insert(k.clone(), v.clone());
                }
                Some(Value::Object(out))
            }
            (Value::Object(_), _) => Some(o.clone()),
            (_, Value::Object(_)) => Some(o.clone()),
            _ => Some(o.clone()),
        },
    }
}

fn normalize_reasoning_effort(s: &str) -> Option<String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "high" => Some("high".into()),
        "max" => Some("max".into()),
        _ => None,
    }
}

/// Extension fields for **active** provider + **current** `settings.model` (per-model overrides win).
///
/// Merge order (later wins): provider `extraBody` → model `extraBody` → structured
/// thinking strategy fields. Aligned with Hermes `custom_providers[].extra_body`
/// + OpenAI SDK root-level merge.
pub fn effective_chat_extra_body(settings: &ModelSettings) -> Option<Value> {
    let (provider, model) = active_provider_and_model(settings)?;
    let model_over = provider.model_configs.get(model);

    let mut m = match merge_shallow_json_objects(
        provider.extra_body.as_ref(),
        model_over.and_then(|o| o.extra_body.as_ref()),
    ) {
        Some(Value::Object(map)) => map,
        Some(_) => Map::new(),
        None => Map::new(),
    };
    crate::thinking_strategy::apply_thinking_strategy(
        settings, provider, model, model_over, &mut m,
    );
    if m.is_empty() {
        None
    } else {
        Some(Value::Object(m))
    }
}

/// Force thinking **off** via the active provider thinking strategy.
pub fn apply_thinking_disabled_to_extra_body(settings: &ModelSettings, extra: &mut Option<Value>) {
    crate::thinking_strategy::apply_thinking_disabled_strategy(settings, extra);
}

/// Whether structured wire helpers should treat thinking as currently enabled.
pub fn thinking_enabled_in_extra_body(extra: Option<&Value>) -> bool {
    crate::thinking_strategy::thinking_enabled_in_extra_body(extra)
}

/// Absorb legacy `extraBody` JSON and `thinkingEnabled` / `thinkingBudget` into structured fields.
pub fn absorb_legacy_extension_config(
    enable_thinking: &mut Option<bool>,
    thinking_budget: &mut Option<u32>,
    reasoning_effort: &mut Option<String>,
    legacy_enable: Option<bool>,
    legacy_budget: Option<u32>,
    extra_body: Option<Value>,
) {
    if enable_thinking.is_none() {
        if let Some(b) = legacy_enable {
            *enable_thinking = Some(b);
        }
    }
    if thinking_budget.is_none() {
        if let Some(n) = legacy_budget.filter(|&n| n > 0) {
            *thinking_budget = Some(n);
        }
    }
    let Some(Value::Object(o)) = extra_body else {
        return;
    };
    if enable_thinking.is_none() {
        if let Some(b) = o.get("enable_thinking").and_then(|v| v.as_bool()) {
            *enable_thinking = Some(b);
        }
    }
    if thinking_budget.is_none() {
        if let Some(n) = o.get("thinking_budget").and_then(|v| v.as_u64()) {
            *thinking_budget = Some(n as u32);
        }
    }
    if reasoning_effort.is_none() {
        if let Some(s) = o
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
            .and_then(normalize_reasoning_effort)
        {
            *reasoning_effort = Some(s);
        }
    }
}

/// DashScope / 百炼 OpenAI 兼容接口：千问显式 Context Cache（`cache_control.type = ephemeral`）。
/// 见 https://help.aliyun.com/zh/model-studio/context-cache
pub fn qwen_explicit_system_cache_enabled(settings: &ModelSettings) -> bool {
    let Some((provider, model)) = active_provider_and_model(settings) else {
        return false;
    };
    if !provider_uses_dashscope_compatible_api(provider) {
        return false;
    }
    qwen_model_supports_explicit_cache(model)
}

pub fn provider_uses_dashscope_compatible_api(provider: &ProviderConfig) -> bool {
    let url = provider.base_url.to_ascii_lowercase();
    url.contains("dashscope.aliyuncs.com") || url.contains("dashscope-intl.aliyuncs.com")
}

fn qwen_model_supports_explicit_cache(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.starts_with("qwen")
}

/// Always flatten `extra_body` to the chat/completions request root (Hermes / OpenAI SDK).
pub fn chat_request_flattens_extra_body(_settings: &ModelSettings) -> bool {
    true
}

pub fn provider_uses_deepseek_api(provider: &ProviderConfig) -> bool {
    provider
        .base_url
        .to_ascii_lowercase()
        .contains("api.deepseek.com")
}

/// When [`chat_request_flattens_extra_body`], lift `extra_body` object keys to the request root.
pub fn flatten_chat_extra_body_on_wire(mut body: Value, settings: &ModelSettings) -> Value {
    if !chat_request_flattens_extra_body(settings) {
        return body;
    }
    let Value::Object(ref mut map) = body else {
        return body;
    };
    let Some(extra) = map.remove("extra_body") else {
        return body;
    };
    let Value::Object(extra_map) = extra else {
        return body;
    };
    for (k, v) in extra_map {
        map.entry(k).or_insert(v);
    }
    body
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSettings {
    pub providers: Vec<ProviderConfig>,
    #[serde(rename = "activeProviderId")]
    pub active_provider_id: String,
    pub model: String,
    #[serde(default, rename = "apiKey")]
    pub api_key: String,
    pub temperature: f32,
    #[serde(rename = "maxTokens")]
    pub max_tokens: u32,
    #[serde(rename = "hasKey")]
    pub has_key: bool,
    #[serde(default = "default_tool_approval_mode", rename = "toolApprovalMode")]
    pub tool_approval_mode: String,
    /// Absolute path to workspace root for file tools & terminal default cwd (optional).
    #[serde(default, rename = "workspaceRoot")]
    pub workspace_root: String,
    /// Which worker id leads (kebab-case). Empty = computer agent.
    #[serde(default, rename = "leadAgentId")]
    pub lead_agent_id: String,
    /// Always on. Kept in JSON for older clients; load/save force true.
    #[serde(
        default = "default_context_compression_enabled",
        rename = "contextCompressionEnabled"
    )]
    pub context_compression_enabled: bool,
    /// Fallback context budget when the active provider/model has no override.
    /// Prefer provider / model `contextBudgetTokens`. Hard trigger; soft
    /// precompress at 80%. Verbatim tail is ~20% of this (tighter on overflow).
    #[serde(
        default = "default_context_budget_tokens",
        rename = "contextBudgetTokens",
        alias = "contextBudgetChars"
    )]
    pub context_budget_tokens: u32,
    /// Legacy: no longer a keep-N floor. Split is count-based tail + latest real user.
    /// Still persisted and echoed on compression events for older clients.
    #[serde(
        default = "default_context_keep_recent_user_turns",
        rename = "contextKeepRecentUserTurns"
    )]
    pub context_keep_recent_user_turns: u32,
    /// Not used by chat compression (summary `max_tokens` is computed from prefix).
    /// Still used by background review.
    #[serde(
        default = "default_context_summary_max_tokens",
        rename = "contextSummaryMaxTokens"
    )]
    pub context_summary_max_tokens: u32,
    /// Max tool-call rounds per assistant turn. Default 100.
    #[serde(default = "default_max_tool_rounds", rename = "maxToolRounds")]
    pub max_tool_rounds: u32,
    /// Max UTF-8 bytes returned by one `file_read` (tool `maxBytes` can only lower this).
    #[serde(default = "default_file_read_max_bytes", rename = "fileReadMaxBytes")]
    pub file_read_max_bytes: u32,
    /// Max UTF-8 bytes kept from one physical line in `file_read` / `file_grep`.
    #[serde(default = "default_file_line_max_bytes", rename = "fileLineMaxBytes")]
    pub file_line_max_bytes: u32,
    /// Max `file_grep` hit rows (tool `limit` can only lower this).
    #[serde(
        default = "default_file_grep_max_results",
        rename = "fileGrepMaxResults"
    )]
    pub file_grep_max_results: u32,
    /// Max UTF-8 bytes kept from each `terminal` stdout/stderr stream
    /// (tool `maxOutputBytes` can only lower this).
    #[serde(
        default = "default_terminal_output_max_bytes",
        rename = "terminalOutputMaxBytes"
    )]
    pub terminal_output_max_bytes: u32,
    /// Idle timeout seconds for one `terminal` process when the tool omits `timeoutMs`.
    #[serde(
        default = "default_terminal_timeout_seconds",
        rename = "terminalTimeoutSeconds"
    )]
    pub terminal_timeout_seconds: u32,
    /// Max wall-clock hours for one `terminal` process (tool `maxWallMs` can only lower this).
    #[serde(
        default = "default_terminal_max_wall_hours",
        rename = "terminalMaxWallHours"
    )]
    pub terminal_max_wall_hours: u32,
    /// Max bytes for a non-video composer / chat attachment upload.
    #[serde(
        default = "default_attachment_upload_max_bytes",
        rename = "attachmentUploadMaxBytes"
    )]
    pub attachment_upload_max_bytes: u32,
    /// Max tool-call rounds **inside** each `run_sub_agent` run (separate from the lead conversation pool).
    #[serde(
        default = "default_max_sub_agent_tool_rounds",
        rename = "maxSubAgentToolRounds"
    )]
    pub max_sub_agent_tool_rounds: u32,
    /// Max nesting depth for `run_subagent` (1 = lead only; 2 = one nested level).
    #[serde(
        default = "default_max_sub_agent_spawn_depth",
        rename = "maxSubAgentSpawnDepth"
    )]
    pub max_sub_agent_spawn_depth: u32,
    /// Max **live** sub-agent children one agent instance may have at once
    /// (its own non-terminal jobs + in-flight foreground joins). Spawning past
    /// this returns a deterministic `ERROR` instead of queueing.
    #[serde(
        default = "default_max_children_per_agent",
        rename = "maxChildrenPerAgent"
    )]
    pub max_children_per_agent: u32,
    /// When true, chat UI shows the assistant “原始输出” inspector (code icon); includes wire text and API reasoning for debug, not inline in the bubble.
    #[serde(
        default = "default_raw_content_view_enabled",
        rename = "rawContentViewEnabled"
    )]
    pub raw_content_view_enabled: bool,
    /// When true, each LLM round writes request `messages` + params under
    /// app data `logs/llm_prompts/{conversationId}/`.
    #[serde(
        default = "default_debug_dump_llm_prompts",
        rename = "debugDumpLlmPrompts"
    )]
    pub debug_dump_llm_prompts: bool,
    /// Session KEY→VALUE overlays for `terminal` child env (override process / `.env`).
    /// Applied regardless of `debug_menus_enabled`; edit UI lives under debug「界面配置」.
    #[serde(default, rename = "terminalEnvOverrides")]
    pub terminal_env_overrides: HashMap<String, String>,
    /// When true, settings UI exposes debug sections (independent of raw wire / prompt dump toggles).
    #[serde(default = "default_debug_menus_enabled", rename = "debugMenusEnabled")]
    pub debug_menus_enabled: bool,
    /// Write every desktop screenshot bundle under `<app data>/computer-captures/`.
    ///
    /// Independent of `debug_menus_enabled`: the debug menu gate hides UI sections,
    /// while this one decides whether pixels hit disk. Kept separate because
    /// captures are large (hundreds of KB each, once per round) and are only
    /// wanted while diagnosing a specific run.
    #[serde(default, rename = "debugSaveComputerCaptures")]
    pub debug_save_computer_captures: bool,
    /// Debug UI switch: show child task boards under parent board panel.
    #[serde(
        default = "default_task_board_show_child_boards",
        rename = "taskBoardShowChildBoards"
    )]
    pub task_board_show_child_boards: bool,
    /// Migration flag: append task board runtime markdown as the last user message each round.
    #[serde(
        default = "default_user_dynamic_inject_enabled",
        rename = "userDynamicInjectEnabled"
    )]
    pub user_dynamic_inject_enabled: bool,
    /// Per-agent default LLM: worker id → explicit provider + model.
    #[serde(
        default,
        rename = "agentDefaultModels",
        deserialize_with = "deserialize_agent_default_models",
        serialize_with = "serialize_agent_default_models"
    )]
    pub agent_default_models: HashMap<String, AgentModelRef>,
    /// When true for a worker id, successful `task_board` updates hard-trim older history (no LLM).
    #[serde(default, rename = "agentTaskBoardHistoryTrim")]
    pub agent_task_board_history_trim: HashMap<String, bool>,
    /// When true, computer agent uses Bézier / jitter mouse paths by default (`human_like` preset).
    #[serde(default = "default_computer_human_like", rename = "computerHumanLike")]
    pub computer_human_like: bool,
    /// Mouse path fluctuation percent for `human_like` (0–20, default 2).
    #[serde(
        default = "default_computer_mouse_fluctuation_percent",
        rename = "computerMouseFluctuationPercent"
    )]
    pub computer_mouse_fluctuation_percent: f64,
    /// When true, Composer shows the monitor picker for the computer agent.
    #[serde(
        default = "default_computer_show_monitor_picker",
        rename = "computerShowMonitorPicker"
    )]
    pub computer_show_monitor_picker: bool,
    /// When true, skip manual monitor picker (default primary) and follow app window monitor after launch_app.
    #[serde(
        default = "default_computer_auto_switch_monitor",
        rename = "computerAutoSwitchMonitor"
    )]
    pub computer_auto_switch_monitor: bool,
    /// How eagerly leads may delegate to the `computer` (desktop) agent.
    /// `off` removes it from `allowAgents` and injects no prompt at all;
    /// `confirm` (default) requires `ask_user` before every delegation;
    /// `auto` delegates without asking.
    #[serde(default = "default_computer_delegation", rename = "computerDelegation")]
    pub computer_delegation: String,
    /// Delay before `type_text_via_clipboard` restores the previous clipboard
    /// content after Cmd+V. Measured on TextEdit: 30 ms lost 10/30 pastes
    /// (5 of them pasted the *old* clipboard), 50 ms was 30/30. Raise it for
    /// slow targets such as Electron editors or remote desktops.
    #[serde(
        default = "default_computer_paste_restore_delay_ms",
        rename = "computerPasteRestoreDelayMs"
    )]
    pub computer_paste_restore_delay_ms: u32,
    #[serde(default = "default_memory_enabled", rename = "memoryEnabled")]
    pub memory_enabled: bool,
    #[serde(
        default = "default_user_profile_enabled",
        rename = "userProfileEnabled"
    )]
    pub user_profile_enabled: bool,
    /// Global coding preferences injected as `[USER RULES]` (see `user_rules` module).
    #[serde(default, rename = "userCodingRules")]
    pub user_coding_rules: String,
    #[serde(default = "default_memory_char_limit", rename = "memoryCharLimit")]
    pub memory_char_limit: u32,
    #[serde(default = "default_user_char_limit", rename = "userCharLimit")]
    pub user_char_limit: u32,
    #[serde(
        default = "default_memory_nudge_interval",
        rename = "memoryNudgeInterval"
    )]
    pub memory_nudge_interval: u32,
    #[serde(
        default = "default_background_review_enabled",
        rename = "backgroundReviewEnabled"
    )]
    pub background_review_enabled: bool,
    #[serde(
        default = "default_skill_creation_nudge_interval",
        rename = "skillCreationNudgeInterval"
    )]
    pub skill_creation_nudge_interval: u32,
    #[serde(default = "default_curator_enabled", rename = "curatorEnabled")]
    pub curator_enabled: bool,
    #[serde(default = "default_curator_idle_hours", rename = "curatorIdleHours")]
    pub curator_idle_hours: u32,
    #[serde(
        default = "default_curator_interval_days",
        rename = "curatorIntervalDays"
    )]
    pub curator_interval_days: u32,
    /// UI theme: `light`, `dark`, or `system`.
    #[serde(default = "default_theme", rename = "theme")]
    pub theme: String,
    /// UI language preference: `system`, `zh-CN`, or `en` (merged from user settings).
    #[serde(default = "default_ui_locale", rename = "uiLocale")]
    pub ui_locale: String,
    /// Per-agent UI overrides keyed by agent id.
    #[serde(default, rename = "agentUiOverrides")]
    pub agent_ui_overrides: HashMap<String, crate::agents::AgentUiConfig>,
    /// Model id for DashScope web search. Empty uses the first DashScope catalog model.
    #[serde(
        default = "default_web_search_model_setting",
        rename = "webSearchModel"
    )]
    pub web_search_model: String,
    /// Independent models for attachment understanding (image/audio/video).
    #[serde(default, rename = "mediaModelOverrides")]
    pub media_model_overrides: MediaModelOverrides,
    /// User-selected performance mode per agent (`general`, `coder`, …).
    #[serde(default, rename = "agentPerformanceModes")]
    pub agent_performance_modes: HashMap<String, String>,
    /// 媒体理解：类型（image / audio / video）→ 单模型，无档位。
    #[serde(default, rename = "mediaUnderstanding")]
    pub media_understanding: HashMap<String, ComputerTierLlmConfig>,
    /// 联网搜索：单模型，无档位（和媒体理解同一口径）。
    #[serde(default = "default_web_search_llm", rename = "webSearchLlm")]
    pub web_search_llm: ComputerTierLlmConfig,
    /// Debug: agent id → performance mode → LLM profile.
    #[serde(default, rename = "agentModeLlm")]
    pub agent_mode_llm: HashMap<String, HashMap<String, ComputerTierLlmConfig>>,
    /// Debug: computer tier → LLM profile.
    /// Debug: per-phase LLM for computer host verify pipeline.
    #[serde(default, rename = "computerPipelineLlm")]
    pub computer_pipeline_llm: ComputerPipelineLlmSettings,
    #[serde(default, rename = "mediaOss")]
    pub media_oss: MediaOssConfig,
    /// Max concurrent tool invocations per batch (`None` → min(CPU cores, 8)).
    #[serde(
        default,
        rename = "maxParallelToolCalls",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_tool_calls: Option<u32>,
    /// Max concurrent `run_subagent` invocations (`None` → min(CPU cores, 8)).
    #[serde(
        default,
        rename = "maxParallelSubAgents",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_sub_agents: Option<u32>,
    /// Max concurrent media tool jobs (`None` → min(CPU cores, 8)).
    #[serde(
        default,
        rename = "maxParallelMediaJobs",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_media_jobs: Option<u32>,
    /// Max concurrent dispatcher runs (chat, webhook, cron, …).
    #[serde(default = "default_max_concurrent_runs", rename = "maxConcurrentRuns")]
    pub max_concurrent_runs: u32,
    /// When false, all tool calls in one assistant turn run serially.
    #[serde(
        default = "default_parallel_tool_execution_enabled",
        rename = "parallelToolExecutionEnabled"
    )]
    pub parallel_tool_execution_enabled: bool,
    /// Per-request override (e.g. computer tier); not persisted.
    #[serde(skip)]
    pub round_enable_thinking: Option<bool>,
    #[serde(skip)]
    pub round_thinking_budget: Option<u32>,
    #[serde(skip)]
    pub round_reasoning_effort: Option<String>,
    #[serde(skip)]
    pub round_thinking_intensity: Option<String>,
    /// Scene-tier / computer mapping applied this round: ignore provider modelDefaults.
    #[serde(skip)]
    pub round_thinking_locked: bool,
}

fn default_theme() -> String {
    "system".to_string()
}

fn default_ui_locale() -> String {
    "system".to_string()
}

fn default_active_provider_id() -> String {
    // 平台模型配置全部由平台下发；本地默认无激活服务商。
    String::new()
}

fn default_model_name() -> String {
    String::new()
}

fn default_model_temperature() -> f32 {
    0.7
}

fn default_model_max_tokens() -> u32 {
    DEFAULT_MODEL_MAX_TOKENS
}

fn default_workspace_root() -> String {
    String::new()
}

pub(crate) fn default_lead_agent_id() -> String {
    "general".to_string()
}

fn default_computer_human_like() -> bool {
    true
}

pub const DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT: f64 = 2.0;
pub const MIN_COMPUTER_MOUSE_FLUCTUATION_PERCENT: f64 = 0.0;
pub const MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT: f64 = 20.0;

fn default_computer_mouse_fluctuation_percent() -> f64 {
    DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT
}

pub fn clamp_computer_mouse_fluctuation_percent(n: f64) -> f64 {
    if !n.is_finite() {
        return DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT;
    }
    n.clamp(
        MIN_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
        MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
    )
}

/// `computer` delegation strength. Global, not per-agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerDelegation {
    /// Not delegatable: dropped from `allowAgents`, no prompt injected at all.
    Off,
    /// Delegatable, but `ask_user` must approve each delegation (default).
    Confirm,
    /// Delegatable without asking.
    Auto,
}

pub const COMPUTER_DELEGATION_OFF: &str = "off";
pub const COMPUTER_DELEGATION_CONFIRM: &str = "confirm";
pub const COMPUTER_DELEGATION_AUTO: &str = "auto";

impl ComputerDelegation {
    /// Unknown values fall back to the default tier — a corrupted setting must
    /// never silently unlock desktop control.
    pub fn from_settings(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            COMPUTER_DELEGATION_OFF => Self::Off,
            COMPUTER_DELEGATION_AUTO => Self::Auto,
            _ => Self::Confirm,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => COMPUTER_DELEGATION_OFF,
            Self::Confirm => COMPUTER_DELEGATION_CONFIRM,
            Self::Auto => COMPUTER_DELEGATION_AUTO,
        }
    }
}

pub fn default_computer_delegation() -> String {
    COMPUTER_DELEGATION_CONFIRM.to_string()
}

/// Clean up legacy settings loaded from disk:
/// 1. `session-provider`/`session-worker` placeholder entries left by the legacy
///    debug-session write path are removed so the UI falls back to real defaults;
/// 2. user-layer **provider records** with `source=platform` are removed (those
///    belong on the platform layer). Distinction is the `source` field, not
///    provider id — a user fork may keep id `qwen` with `source=user`.
///    Tier maps that **reference** a platform provider id are user overrides
///    and are kept.
pub fn ensure_user_settings_defaults(user: &mut UserSettings) {
    // Computer tiers follow the same rule as every other agent: empty until the
    // user sets them, or platform `tierDefaults` fills a missing mode. Drop the
    // old local seed so it neither shows up with no key nor blocks that fill.
    strip_legacy_builtin_computer_tiers(user);
    strip_session_placeholder_model_configs(user);
    strip_platform_source_providers(user);
    user.file_read_max_bytes = clamp_file_read_max_bytes(user.file_read_max_bytes);
    user.file_line_max_bytes = clamp_file_line_max_bytes(user.file_line_max_bytes);
    user.file_grep_max_results = clamp_file_grep_max_results(user.file_grep_max_results);
    user.terminal_output_max_bytes =
        clamp_terminal_output_max_bytes(user.terminal_output_max_bytes);
    user.terminal_timeout_seconds = clamp_terminal_timeout_seconds(user.terminal_timeout_seconds);
    user.terminal_max_wall_hours = clamp_terminal_max_wall_hours(user.terminal_max_wall_hours);
    user.attachment_upload_max_bytes =
        clamp_attachment_upload_max_bytes(user.attachment_upload_max_bytes);
    user.max_sub_agent_tool_rounds =
        normalize_max_sub_agent_tool_rounds(user.max_sub_agent_tool_rounds);
    user.computer_mouse_fluctuation_percent =
        clamp_computer_mouse_fluctuation_percent(user.computer_mouse_fluctuation_percent);
}

/// Older clients wrote a fixed qwen/deepseek triple into `agentModeLlm.computer`.
/// A mode is removed only when it still equals that row, so a user edit stays
/// and an untouched seed no longer blocks platform `tierDefaults`.
fn strip_legacy_builtin_computer_tiers(user: &mut UserSettings) {
    let Some(modes) = user.agent_mode_llm.get_mut("computer") else {
        return;
    };
    let legacy = legacy_builtin_computer_mode_llm();
    modes.retain(|mode, cfg| match legacy.get(mode) {
        Some(builtin) => cfg != builtin,
        None => true,
    });
    let empty = modes.is_empty();
    if empty {
        user.agent_mode_llm.remove("computer");
    }
}

/// User-layer provider rows are tagged `source=user` or omitted; `source=platform`
/// is directory-owned and must not sit in `user_settings.json`. Do not key this
/// off provider id: the platform catalog can add/rename/replace vendors.
fn strip_platform_source_providers(user: &mut UserSettings) {
    user.providers
        .retain(|p| p.source.as_deref() != Some("platform"));
}

/// Remove `session-provider` / `session-worker` entries from per-mode LLM maps.
/// These were written into user_settings.json by the legacy debug-session save
/// path; deleting them makes the UI fall back to the platform defaults.
fn strip_session_placeholder_model_configs(user: &mut UserSettings) {
    fn is_session_placeholder(cfg: &ComputerTierLlmConfig) -> bool {
        cfg.provider_id
            .trim()
            .eq_ignore_ascii_case("session-provider")
            || cfg.model.trim().eq_ignore_ascii_case("session-worker")
    }
    for modes in user.agent_mode_llm.values_mut() {
        modes.retain(|_, cfg| !is_session_placeholder(cfg));
    }
    user.media_understanding
        .retain(|_, cfg| !is_session_placeholder(cfg));

    let pipeline = &mut user.computer_pipeline_llm;
    if pipeline
        .decision
        .trim()
        .eq_ignore_ascii_case("session-worker")
        || pipeline
            .decision_provider_id
            .trim()
            .eq_ignore_ascii_case("session-provider")
    {
        pipeline.decision = default_pipeline_model_decision();
        pipeline.decision_provider_id = default_computer_llm_provider();
    }
    if pipeline
        .position
        .trim()
        .eq_ignore_ascii_case("session-worker")
        || pipeline
            .position_provider_id
            .trim()
            .eq_ignore_ascii_case("session-provider")
    {
        pipeline.position = default_pipeline_model_position();
        pipeline.position_provider_id = default_computer_llm_provider();
    }
    if pipeline
        .verify
        .trim()
        .eq_ignore_ascii_case("session-worker")
        || pipeline
            .verify_provider_id
            .trim()
            .eq_ignore_ascii_case("session-provider")
    {
        pipeline.verify = default_pipeline_model_verify();
        pipeline.verify_provider_id = default_computer_llm_provider();
    }
}

pub fn ensure_agent_model_refs_have_provider(settings: &mut ModelSettings) {
    let ap = settings.active_provider_id.clone();
    for v in settings.agent_default_models.values_mut() {
        v.ensure_provider_or(&ap);
    }
}

fn default_tool_approval_mode() -> String {
    "auto".to_string()
}

fn default_context_compression_enabled() -> bool {
    true
}

fn default_context_budget_tokens() -> u32 {
    256 * 1024
}

fn default_context_keep_recent_user_turns() -> u32 {
    6
}

fn default_context_summary_max_tokens() -> u32 {
    2048
}

fn default_max_tool_rounds() -> u32 {
    5000
}

/// Sub-agents are small-scope; keep this far below the lead `maxToolRounds`.
pub const CEILING_MAX_SUB_AGENT_TOOL_ROUNDS: u32 = 500;
/// Previous product default (was also the ceiling). Load bumps this to 500.
const LEGACY_MAX_SUB_AGENT_TOOL_ROUNDS: u32 = 200;

fn default_max_sub_agent_tool_rounds() -> u32 {
    500
}

pub fn clamp_max_sub_agent_tool_rounds(n: u32) -> u32 {
    n.clamp(1, CEILING_MAX_SUB_AGENT_TOOL_ROUNDS)
}

pub fn normalize_max_sub_agent_tool_rounds(n: u32) -> u32 {
    let n = if n == LEGACY_MAX_SUB_AGENT_TOOL_ROUNDS {
        default_max_sub_agent_tool_rounds()
    } else {
        n
    };
    clamp_max_sub_agent_tool_rounds(n)
}

pub const DEFAULT_FILE_READ_MAX_BYTES: u32 = 64 * 1024;
/// How long `type_text_via_clipboard` waits after Cmd+V before restoring the
/// previous clipboard content.
///
/// Measured against TextEdit: at 30 ms only 20/30 pastes landed and 5 restored
/// the *previous* clipboard text into the document; from 50 ms up every run was
/// 30/30.
///
/// **50 ms is TextEdit's floor, not every target's.** A real session on
/// 2026-11-02 pasted the *previous* clipboard into a Chrome-rendered search box
/// and into an iPhone Mirroring field at 50 ms — the two slow targets this
/// constant's own doc comment warns about. TextEdit is the fastest reader we
/// have; anything that renders through a webview or ships pixels over a remote
/// link needs more. 100 ms covers both observed cases while staying under the
/// point where typing feels laggy.
///
/// `FLOOR` stays at 50 so a user can still opt back into the measured TextEdit
/// minimum; the ceiling exists for remote desktops that need far more.
pub const DEFAULT_COMPUTER_PASTE_RESTORE_DELAY_MS: u32 = 100;
pub const FLOOR_COMPUTER_PASTE_RESTORE_DELAY_MS: u32 = 50;
pub const CEILING_COMPUTER_PASTE_RESTORE_DELAY_MS: u32 = 2000;
pub const DEFAULT_FILE_LINE_MAX_BYTES: u32 = 1024;
pub const DEFAULT_FILE_GREP_MAX_RESULTS: u32 = 50;
/// Default `file_read` line window when `limit` is omitted.
pub const DEFAULT_FILE_READ_LIMIT: u32 = 500;
/// Max `file_read` `limit` (tool args cannot raise above this).
pub const CEILING_FILE_READ_LIMIT: u32 = 2000;
pub const FLOOR_FILE_READ_MAX_BYTES: u32 = 4 * 1024;
pub const CEILING_FILE_READ_MAX_BYTES: u32 = 1024 * 1024;
pub const FLOOR_FILE_LINE_MAX_BYTES: u32 = 256;
pub const CEILING_FILE_LINE_MAX_BYTES: u32 = 16 * 1024;
pub const FLOOR_FILE_GREP_MAX_RESULTS: u32 = 1;
pub const CEILING_FILE_GREP_MAX_RESULTS: u32 = 200;
pub const DEFAULT_TERMINAL_OUTPUT_MAX_BYTES: u32 = 16 * 1024;
pub const FLOOR_TERMINAL_OUTPUT_MAX_BYTES: u32 = 4 * 1024;
pub const CEILING_TERMINAL_OUTPUT_MAX_BYTES: u32 = 256 * 1024;
pub const DEFAULT_TERMINAL_TIMEOUT_SECONDS: u32 = 30;
pub const FLOOR_TERMINAL_TIMEOUT_SECONDS: u32 = 1;
pub const CEILING_TERMINAL_TIMEOUT_SECONDS: u32 = 86_400;
pub const DEFAULT_TERMINAL_MAX_WALL_HOURS: u32 = 24;
pub const FLOOR_TERMINAL_MAX_WALL_HOURS: u32 = 1;
pub const CEILING_TERMINAL_MAX_WALL_HOURS: u32 = 10_000;
pub const TERMINAL_MS_PER_HOUR: u64 = 3_600_000;

fn default_file_read_max_bytes() -> u32 {
    DEFAULT_FILE_READ_MAX_BYTES
}

fn default_computer_paste_restore_delay_ms() -> u32 {
    DEFAULT_COMPUTER_PASTE_RESTORE_DELAY_MS
}

pub fn clamp_computer_paste_restore_delay_ms(n: u32) -> u32 {
    n.clamp(
        FLOOR_COMPUTER_PASTE_RESTORE_DELAY_MS,
        CEILING_COMPUTER_PASTE_RESTORE_DELAY_MS,
    )
}

#[cfg(test)]
mod computer_delegation_tests {
    use super::*;

    #[test]
    fn defaults_to_confirm_and_honors_the_wire_name() {
        let empty: UserSettings = serde_json::from_str("{}").expect("defaults");
        assert_eq!(empty.computer_delegation, "confirm");

        let off: UserSettings =
            serde_json::from_str(r#"{"computerDelegation":"off"}"#).expect("parse");
        assert_eq!(off.computer_delegation, "off");

        let auto: UserSettings =
            serde_json::from_str(r#"{"computerDelegation":"auto"}"#).expect("parse");
        assert_eq!(auto.computer_delegation, "auto");
    }

    /// 配置写坏了不能把桌面控制放开：未知值一律回落到 confirm。
    #[test]
    fn unknown_value_falls_back_to_confirm() {
        assert_eq!(
            ComputerDelegation::from_settings("bogus"),
            ComputerDelegation::Confirm
        );
        assert_eq!(ComputerDelegation::from_settings(""), ComputerDelegation::Confirm);
        assert_eq!(
            ComputerDelegation::from_settings("  AUTO "),
            ComputerDelegation::Auto
        );
        assert_eq!(
            ComputerDelegation::from_settings("OFF"),
            ComputerDelegation::Off
        );
        assert_eq!(ComputerDelegation::Auto.as_str(), "auto");
        assert_eq!(default_computer_delegation(), "confirm");
    }
}

#[cfg(test)]
mod paste_restore_delay_tests {
    use super::*;

    #[test]
    fn default_clears_the_measured_floor() {
        // 50 ms is TextEdit's floor. The default sits above it because Chrome
        // webviews and iPhone Mirroring both pasted the previous clipboard at
        // 50 ms in a real session.
        assert_eq!(default_computer_paste_restore_delay_ms(), 100);
        const _: () = assert!(
            DEFAULT_COMPUTER_PASTE_RESTORE_DELAY_MS > FLOOR_COMPUTER_PASTE_RESTORE_DELAY_MS,
            "默认值必须高于 TextEdit 实测下限"
        );
    }

    #[test]
    fn clamps_below_measured_floor() {
        // 30 ms lost 10/30 pastes, so a configured value under 50 must not
        // survive: clamp up, never down.
        assert_eq!(clamp_computer_paste_restore_delay_ms(0), 50);
        assert_eq!(clamp_computer_paste_restore_delay_ms(30), 50);
        assert_eq!(clamp_computer_paste_restore_delay_ms(49), 50);
    }

    #[test]
    fn keeps_values_inside_range() {
        assert_eq!(clamp_computer_paste_restore_delay_ms(50), 50);
        assert_eq!(clamp_computer_paste_restore_delay_ms(200), 200);
        assert_eq!(clamp_computer_paste_restore_delay_ms(2000), 2000);
    }

    #[test]
    fn clamps_above_ceiling() {
        assert_eq!(clamp_computer_paste_restore_delay_ms(2001), 2000);
        assert_eq!(clamp_computer_paste_restore_delay_ms(u32::MAX), 2000);
    }
}

fn default_file_line_max_bytes() -> u32 {
    DEFAULT_FILE_LINE_MAX_BYTES
}

fn default_file_grep_max_results() -> u32 {
    DEFAULT_FILE_GREP_MAX_RESULTS
}

fn default_terminal_output_max_bytes() -> u32 {
    DEFAULT_TERMINAL_OUTPUT_MAX_BYTES
}

fn default_terminal_timeout_seconds() -> u32 {
    DEFAULT_TERMINAL_TIMEOUT_SECONDS
}

fn default_terminal_max_wall_hours() -> u32 {
    DEFAULT_TERMINAL_MAX_WALL_HOURS
}

pub fn clamp_file_read_max_bytes(n: u32) -> u32 {
    n.clamp(FLOOR_FILE_READ_MAX_BYTES, CEILING_FILE_READ_MAX_BYTES)
}

pub fn clamp_file_line_max_bytes(n: u32) -> u32 {
    n.clamp(FLOOR_FILE_LINE_MAX_BYTES, CEILING_FILE_LINE_MAX_BYTES)
}

pub fn clamp_file_grep_max_results(n: u32) -> u32 {
    n.clamp(FLOOR_FILE_GREP_MAX_RESULTS, CEILING_FILE_GREP_MAX_RESULTS)
}

pub fn clamp_terminal_output_max_bytes(n: u32) -> u32 {
    n.clamp(
        FLOOR_TERMINAL_OUTPUT_MAX_BYTES,
        CEILING_TERMINAL_OUTPUT_MAX_BYTES,
    )
}

pub fn clamp_terminal_timeout_seconds(n: u32) -> u32 {
    n.clamp(
        FLOOR_TERMINAL_TIMEOUT_SECONDS,
        CEILING_TERMINAL_TIMEOUT_SECONDS,
    )
}

pub fn terminal_timeout_ms(seconds: u32) -> u64 {
    u64::from(clamp_terminal_timeout_seconds(seconds)).saturating_mul(1000)
}

pub fn clamp_terminal_max_wall_hours(n: u32) -> u32 {
    n.clamp(
        FLOOR_TERMINAL_MAX_WALL_HOURS,
        CEILING_TERMINAL_MAX_WALL_HOURS,
    )
}

pub fn terminal_max_wall_ms(hours: u32) -> u64 {
    u64::from(clamp_terminal_max_wall_hours(hours)).saturating_mul(TERMINAL_MS_PER_HOUR)
}

pub const DEFAULT_ATTACHMENT_UPLOAD_MAX_BYTES: u32 = 100 * 1024 * 1024;
pub const FLOOR_ATTACHMENT_UPLOAD_MAX_BYTES: u32 = 1024 * 1024;
pub const CEILING_ATTACHMENT_UPLOAD_MAX_BYTES: u32 = 512 * 1024 * 1024;

fn default_attachment_upload_max_bytes() -> u32 {
    DEFAULT_ATTACHMENT_UPLOAD_MAX_BYTES
}

pub fn clamp_attachment_upload_max_bytes(n: u32) -> u32 {
    n.clamp(
        FLOOR_ATTACHMENT_UPLOAD_MAX_BYTES,
        CEILING_ATTACHMENT_UPLOAD_MAX_BYTES,
    )
}

/// Axum body cap for `POST /api/chat/save-attachment` (setting ceiling + multipart overhead).
pub fn attachment_upload_http_body_limit() -> usize {
    CEILING_ATTACHMENT_UPLOAD_MAX_BYTES as usize + 1024 * 1024
}

#[cfg(test)]
mod terminal_output_limit_tests {
    use super::*;

    #[test]
    fn clamps_terminal_output_max_bytes() {
        assert_eq!(
            clamp_terminal_output_max_bytes(0),
            FLOOR_TERMINAL_OUTPUT_MAX_BYTES
        );
        assert_eq!(
            clamp_terminal_output_max_bytes(DEFAULT_TERMINAL_OUTPUT_MAX_BYTES),
            DEFAULT_TERMINAL_OUTPUT_MAX_BYTES
        );
        assert_eq!(
            clamp_terminal_output_max_bytes(u32::MAX),
            CEILING_TERMINAL_OUTPUT_MAX_BYTES
        );
    }

    #[test]
    fn clamps_terminal_timeout_seconds() {
        assert_eq!(
            clamp_terminal_timeout_seconds(0),
            FLOOR_TERMINAL_TIMEOUT_SECONDS
        );
        assert_eq!(
            clamp_terminal_timeout_seconds(DEFAULT_TERMINAL_TIMEOUT_SECONDS),
            DEFAULT_TERMINAL_TIMEOUT_SECONDS
        );
        assert_eq!(
            clamp_terminal_timeout_seconds(u32::MAX),
            CEILING_TERMINAL_TIMEOUT_SECONDS
        );
        assert_eq!(terminal_timeout_ms(30), 30_000);
    }

    #[test]
    fn clamps_terminal_max_wall_hours() {
        assert_eq!(
            clamp_terminal_max_wall_hours(0),
            FLOOR_TERMINAL_MAX_WALL_HOURS
        );
        assert_eq!(
            clamp_terminal_max_wall_hours(DEFAULT_TERMINAL_MAX_WALL_HOURS),
            DEFAULT_TERMINAL_MAX_WALL_HOURS
        );
        assert_eq!(
            clamp_terminal_max_wall_hours(u32::MAX),
            CEILING_TERMINAL_MAX_WALL_HOURS
        );
        assert_eq!(terminal_max_wall_ms(24), 24 * TERMINAL_MS_PER_HOUR);
        assert_eq!(terminal_max_wall_ms(10_000), 10_000 * TERMINAL_MS_PER_HOUR);
    }
}

#[cfg(test)]
mod attachment_upload_limit_tests {
    use super::*;

    #[test]
    fn clamps_attachment_upload_max_bytes() {
        assert_eq!(
            clamp_attachment_upload_max_bytes(0),
            FLOOR_ATTACHMENT_UPLOAD_MAX_BYTES
        );
        assert_eq!(
            clamp_attachment_upload_max_bytes(DEFAULT_ATTACHMENT_UPLOAD_MAX_BYTES),
            DEFAULT_ATTACHMENT_UPLOAD_MAX_BYTES
        );
        assert_eq!(
            clamp_attachment_upload_max_bytes(u32::MAX),
            CEILING_ATTACHMENT_UPLOAD_MAX_BYTES
        );
        assert_eq!(
            attachment_upload_http_body_limit(),
            CEILING_ATTACHMENT_UPLOAD_MAX_BYTES as usize + 1024 * 1024
        );
    }
}

#[cfg(test)]
mod sub_agent_tool_round_limit_tests {
    use super::*;

    #[test]
    fn clamps_sub_agent_tool_rounds_to_small_scope_ceiling() {
        assert_eq!(clamp_max_sub_agent_tool_rounds(0), 1);
        assert_eq!(clamp_max_sub_agent_tool_rounds(200), 200);
        assert_eq!(clamp_max_sub_agent_tool_rounds(500), 500);
        assert_eq!(clamp_max_sub_agent_tool_rounds(5000), 500);
    }

    #[test]
    fn bumps_legacy_sub_agent_default_two_hundred_to_five_hundred() {
        assert_eq!(normalize_max_sub_agent_tool_rounds(200), 500);
        assert_eq!(normalize_max_sub_agent_tool_rounds(50), 50);
        assert_eq!(normalize_max_sub_agent_tool_rounds(5000), 500);
    }
}

fn default_max_sub_agent_spawn_depth() -> u32 {
    2
}

pub const FLOOR_MAX_CHILDREN_PER_AGENT: u32 = 1;
/// Floor for the dynamic ceiling: the ceiling must never drop below the value it
/// was hard-coded to before it became CPU-derived (32). A low-core or
/// cgroup-limited host would otherwise *silently downgrade* configs that were
/// valid before this change.
pub const MIN_CEILING_MAX_CHILDREN_PER_AGENT: u32 = 32;
/// Multiplier applied to the reported logical CPU count.
pub const MAX_CHILDREN_PER_AGENT_CORE_MULTIPLIER: u32 = 10;
/// Hard cap for the dynamic ceiling: no host may exceed it, whatever core count
/// it reports. Keeps the fan-out bounded so a large machine cannot open hundreds
/// of concurrent workers.
pub const MAX_CEILING_MAX_CHILDREN_PER_AGENT: u32 = 100;

/// Pure ceiling formula — `clamp(cores × 10, 32, 100)` — split out so the
/// derivation is testable without mocking the host's core count.
fn ceiling_for_cores(cores: u32) -> u32 {
    cores
        .saturating_mul(MAX_CHILDREN_PER_AGENT_CORE_MULTIPLIER)
        .clamp(
            MIN_CEILING_MAX_CHILDREN_PER_AGENT,
            MAX_CEILING_MAX_CHILDREN_PER_AGENT,
        )
}

/// Logical cores the process may actually use. `available_parallelism()` reports
/// the cgroup-limited count inside a container, and `1` is the deterministic
/// fallback when the platform cannot tell us.
fn reported_logical_cores() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as u32
}

/// Dynamic per-agent fan-out ceiling: **logical CPU cores × 10**, floored at
/// [`MIN_CEILING_MAX_CHILDREN_PER_AGENT`] (32) and capped at
/// [`MAX_CEILING_MAX_CHILDREN_PER_AGENT`] (100).
pub fn max_children_per_agent_ceiling() -> u32 {
    ceiling_for_cores(reported_logical_cores())
}

/// Default fan-out cap == the ceiling: a fresh install starts at the same value
/// the settings UI allows as a maximum.
fn default_max_children_per_agent() -> u32 {
    max_children_per_agent_ceiling()
}

/// Clamp the per-agent live-children fan-out cap to
/// `1..=max_children_per_agent_ceiling()`.
pub fn clamp_max_children_per_agent(n: u32) -> u32 {
    n.clamp(
        FLOOR_MAX_CHILDREN_PER_AGENT,
        max_children_per_agent_ceiling(),
    )
}

/// **Unified** sub-agent concurrency cap — the single user-visible knob.
///
/// `maxChildrenPerAgent` is deprecated and **no longer read for enforcement**:
/// the per-agent fan-out follows `maxParallelSubAgents` (`None` → min(logical
/// cores, 8), the same fallback the worker pool uses). A legacy stored value
/// (the old forced `8`) therefore cannot pin the fan-out below the concurrency
/// the user actually picked. Clamped to `1..=max_children_per_agent_ceiling()`
/// so the machine stays protected.
pub fn effective_sub_agent_concurrency(max_parallel_sub_agents: Option<u32>) -> u32 {
    let resolved = max_parallel_sub_agents
        .map(|n| n.max(1))
        .unwrap_or_else(|| reported_logical_cores().clamp(1, AUTO_PARALLEL_CORES_CAP));
    resolved.clamp(1, max_children_per_agent_ceiling())
}

/// Auto concurrency when `maxParallelSubAgents` is unset: `min(logical cores, N)`
/// — must stay equal to `tools::parallel::default_parallel_limit()`.
const AUTO_PARALLEL_CORES_CAP: u32 = 8;

#[cfg(test)]
mod unified_sub_agent_concurrency_tests {
    use super::*;

    #[test]
    fn follows_the_single_visible_knob() {
        // 上限随机器核数变化（核数×10，夹在 32..=100），所以按 ceiling 断言，不写死 50。
        let ceiling = max_children_per_agent_ceiling();
        assert_eq!(effective_sub_agent_concurrency(Some(50)), 50.min(ceiling));
        assert_eq!(effective_sub_agent_concurrency(Some(0)), 1);
        assert_eq!(
            effective_sub_agent_concurrency(Some(u32::MAX)),
            max_children_per_agent_ceiling()
        );
    }

    #[test]
    fn unset_falls_back_to_the_pool_default() {
        assert_eq!(
            effective_sub_agent_concurrency(None),
            crate::tools::parallel::default_parallel_limit() as u32
        );
    }

    #[test]
    fn legacy_max_children_per_agent_is_ignored() {
        // 旧文件：maxChildrenPerAgent=8（修复前强改的遗留值）+ maxParallelSubAgents=50
        let mut legacy = ModelSettings {
            max_children_per_agent: 8,
            ..Default::default()
        };
        legacy.max_parallel_sub_agents = Some(50);
        assert_eq!(
            legacy.max_children_per_agent, 8,
            "legacy value still readable"
        );
        assert_eq!(
            effective_sub_agent_concurrency(legacy.max_parallel_sub_agents),
            50.min(max_children_per_agent_ceiling()),
            "a legacy maxChildrenPerAgent=8 must not pin the fan-out"
        );
    }
}

#[cfg(test)]
mod max_children_per_agent_limit_tests {
    use super::*;

    #[test]
    fn ceiling_formula_is_cores_times_ten_clamped_to_thirty_two_and_one_hundred() {
        assert_eq!(ceiling_for_cores(1), MIN_CEILING_MAX_CHILDREN_PER_AGENT);
        assert_eq!(ceiling_for_cores(2), MIN_CEILING_MAX_CHILDREN_PER_AGENT);
        assert_eq!(ceiling_for_cores(3), MIN_CEILING_MAX_CHILDREN_PER_AGENT);
        assert_eq!(ceiling_for_cores(4), 40);
        assert_eq!(ceiling_for_cores(8), 80);
        assert_eq!(ceiling_for_cores(10), MAX_CEILING_MAX_CHILDREN_PER_AGENT);
        // Hard cap: more cores can never raise the ceiling above 100.
        assert_eq!(ceiling_for_cores(16), MAX_CEILING_MAX_CHILDREN_PER_AGENT);
        assert_eq!(ceiling_for_cores(64), MAX_CEILING_MAX_CHILDREN_PER_AGENT);
        assert_eq!(ceiling_for_cores(1024), MAX_CEILING_MAX_CHILDREN_PER_AGENT);
        // Saturating, never wraps.
        assert_eq!(
            ceiling_for_cores(u32::MAX),
            MAX_CEILING_MAX_CHILDREN_PER_AGENT
        );
    }

    #[test]
    fn detected_ceiling_uses_the_reported_core_count() {
        let cores = reported_logical_cores();
        assert!(cores >= 1);
        assert_eq!(max_children_per_agent_ceiling(), ceiling_for_cores(cores));
        assert!(max_children_per_agent_ceiling() >= MIN_CEILING_MAX_CHILDREN_PER_AGENT);
        assert!(max_children_per_agent_ceiling() <= MAX_CEILING_MAX_CHILDREN_PER_AGENT);
    }

    #[test]
    fn clamps_max_children_per_agent_to_the_dynamic_ceiling() {
        let ceiling = max_children_per_agent_ceiling();
        assert_eq!(
            clamp_max_children_per_agent(0),
            FLOOR_MAX_CHILDREN_PER_AGENT
        );
        assert_eq!(clamp_max_children_per_agent(1), 1);
        assert_eq!(clamp_max_children_per_agent(8), 8);
        assert_eq!(clamp_max_children_per_agent(u32::MAX), ceiling);
        assert_eq!(clamp_max_children_per_agent(ceiling), ceiling);
        // Regression for the reported bug: the old hard cap (32) is no longer the
        // limit once the host reports enough cores — 50 must survive.
        assert_eq!(clamp_max_children_per_agent(50), 50.min(ceiling));
        if ceiling > MIN_CEILING_MAX_CHILDREN_PER_AGENT {
            assert!(
                clamp_max_children_per_agent(MIN_CEILING_MAX_CHILDREN_PER_AGENT + 1)
                    > MIN_CEILING_MAX_CHILDREN_PER_AGENT
            );
        }
        // A stored value above the hard cap is pulled down to the ceiling on the
        // read path (e.g. 160 saved on a 16-core host before this cap existed).
        assert_eq!(clamp_max_children_per_agent(160), ceiling);
        assert!(clamp_max_children_per_agent(160) <= MAX_CEILING_MAX_CHILDREN_PER_AGENT);
    }

    #[test]
    fn default_max_children_per_agent_equals_the_ceiling() {
        assert_eq!(
            default_max_children_per_agent(),
            max_children_per_agent_ceiling()
        );
        assert_eq!(
            platform_default_max_children_per_agent(),
            max_children_per_agent_ceiling()
        );
        assert!(default_max_children_per_agent() >= MIN_CEILING_MAX_CHILDREN_PER_AGENT);
        assert!(default_max_children_per_agent() <= MAX_CEILING_MAX_CHILDREN_PER_AGENT);
    }
}

fn default_raw_content_view_enabled() -> bool {
    false
}

fn default_debug_dump_llm_prompts() -> bool {
    false
}

fn default_debug_menus_enabled() -> bool {
    false
}

fn default_task_board_show_child_boards() -> bool {
    false
}

fn default_user_dynamic_inject_enabled() -> bool {
    true
}

fn default_computer_show_monitor_picker() -> bool {
    true
}

fn default_computer_auto_switch_monitor() -> bool {
    true
}

fn default_web_search_model_setting() -> String {
    String::new()
}

fn default_parallel_tool_execution_enabled() -> bool {
    true
}

fn default_max_concurrent_runs() -> u32 {
    4
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self {
            providers: Vec::new(),
            active_provider_id: default_active_provider_id(),
            model: default_model_name(),
            api_key: String::new(),
            temperature: default_model_temperature(),
            max_tokens: default_model_max_tokens(),
            has_key: false,
            tool_approval_mode: default_tool_approval_mode(),
            workspace_root: default_workspace_root(),
            lead_agent_id: default_lead_agent_id(),
            context_compression_enabled: default_context_compression_enabled(),
            context_budget_tokens: default_context_budget_tokens(),
            context_keep_recent_user_turns: default_context_keep_recent_user_turns(),
            context_summary_max_tokens: default_context_summary_max_tokens(),
            max_tool_rounds: default_max_tool_rounds(),
            file_read_max_bytes: default_file_read_max_bytes(),
            file_line_max_bytes: default_file_line_max_bytes(),
            file_grep_max_results: default_file_grep_max_results(),
            terminal_output_max_bytes: default_terminal_output_max_bytes(),
            terminal_timeout_seconds: default_terminal_timeout_seconds(),
            terminal_max_wall_hours: default_terminal_max_wall_hours(),
            attachment_upload_max_bytes: default_attachment_upload_max_bytes(),
            max_sub_agent_tool_rounds: default_max_sub_agent_tool_rounds(),
            max_sub_agent_spawn_depth: default_max_sub_agent_spawn_depth(),
            max_children_per_agent: default_max_children_per_agent(),
            raw_content_view_enabled: default_raw_content_view_enabled(),
            debug_dump_llm_prompts: default_debug_dump_llm_prompts(),
            terminal_env_overrides: HashMap::new(),
            debug_menus_enabled: default_debug_menus_enabled(),
            debug_save_computer_captures: false,
            task_board_show_child_boards: default_task_board_show_child_boards(),
            user_dynamic_inject_enabled: default_user_dynamic_inject_enabled(),
            agent_default_models: HashMap::new(),
            agent_task_board_history_trim: HashMap::new(),
            computer_human_like: true,
            computer_mouse_fluctuation_percent: default_computer_mouse_fluctuation_percent(),
            computer_show_monitor_picker: default_computer_show_monitor_picker(),
            computer_auto_switch_monitor: default_computer_auto_switch_monitor(),
            computer_paste_restore_delay_ms: default_computer_paste_restore_delay_ms(),
            computer_delegation: default_computer_delegation(),
            memory_enabled: default_memory_enabled(),
            user_profile_enabled: default_user_profile_enabled(),
            user_coding_rules: String::new(),
            memory_char_limit: default_memory_char_limit(),
            user_char_limit: default_user_char_limit(),
            memory_nudge_interval: default_memory_nudge_interval(),
            background_review_enabled: default_background_review_enabled(),
            skill_creation_nudge_interval: default_skill_creation_nudge_interval(),
            curator_enabled: default_curator_enabled(),
            curator_idle_hours: default_curator_idle_hours(),
            curator_interval_days: default_curator_interval_days(),
            theme: default_theme(),
            ui_locale: default_ui_locale(),
            agent_ui_overrides: HashMap::new(),
            web_search_model: default_web_search_model_setting(),
            media_model_overrides: default_media_generation_overrides(),
            agent_performance_modes: HashMap::new(),
            media_understanding: HashMap::new(),
            web_search_llm: default_web_search_llm(),
            computer_pipeline_llm: ComputerPipelineLlmSettings::default(),
            agent_mode_llm: default_agent_mode_llm(),
            media_oss: MediaOssConfig::default(),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
            max_parallel_media_jobs: None,
            max_concurrent_runs: default_max_concurrent_runs(),
            parallel_tool_execution_enabled: true,
            round_enable_thinking: None,
            round_thinking_budget: None,
            round_reasoning_effort: None,
            round_thinking_intensity: None,
            round_thinking_locked: false,
        }
    }
}

pub const DEFAULT_WEB_SEARCH_MODEL: &str = "qwen3.7-plus";

/// Scene id for DashScope `web_search` tool tiers (settings UI + agentModeLlm map).
pub const WEB_SEARCH_SCENE_ID: &str = "web_search";

/// Effective model id for DashScope `web_search`.
///
/// Resolution order:
/// 1. `POINTER_WEB_SEARCH_MODEL` env
/// 2. `webSearchLlm` —— 联网搜索只有一个模型，没有档位
/// 3. legacy `webSearchModel` string
/// 4. first model on a DashScope-compatible provider
/// 5. compile-time / `DEFAULT_WEB_SEARCH_MODEL`
pub fn effective_web_search_model(settings: &ModelSettings, _agent_id: Option<&str>) -> String {
    if let Ok(m) = std::env::var("POINTER_WEB_SEARCH_MODEL") {
        let m = m.trim();
        if !m.is_empty() {
            return m.to_string();
        }
    }
    let single = settings.web_search_llm.model.trim();
    if !single.is_empty() {
        return single.to_string();
    }
    let configured = settings.web_search_model.trim();
    if !configured.is_empty() {
        return configured.to_string();
    }
    if let Some(model) = find_dashscope_provider(settings)
        .and_then(|p| p.models.iter().find(|m| !m.trim().is_empty()))
    {
        return model.clone();
    }
    DEFAULT_WEB_SEARCH_MODEL.to_string()
}


/// First provider whose base URL is DashScope compatible.
pub fn find_dashscope_provider(settings: &ModelSettings) -> Option<&ProviderConfig> {
    settings
        .providers
        .iter()
        .find(|p| provider_uses_dashscope_compatible_api(p))
}

// ── User / platform config split ─────────────────────────────────────────────

fn default_memory_enabled() -> bool {
    true
}

fn default_user_profile_enabled() -> bool {
    true
}

fn default_memory_char_limit() -> u32 {
    crate::memory::DEFAULT_MEMORY_CHAR_LIMIT as u32
}

fn default_user_char_limit() -> u32 {
    crate::memory::DEFAULT_USER_CHAR_LIMIT as u32
}

fn default_memory_nudge_interval() -> u32 {
    10
}

fn default_background_review_enabled() -> bool {
    true
}

fn default_skill_creation_nudge_interval() -> u32 {
    10
}

fn default_curator_enabled() -> bool {
    true
}

fn default_curator_idle_hours() -> u32 {
    2
}

fn default_curator_interval_days() -> u32 {
    7
}

fn default_computer_auto_compact() -> bool {
    false
}

fn default_play_sound_on_finish() -> bool {
    true
}

/// Default: collapse only the last completed turn; intermediate process stays visible.
fn default_collapse_process_by_default() -> bool {
    false
}

/// Default: show the per-turn file-change summary under chat turns.
fn default_show_turn_file_changes() -> bool {
    true
}

fn default_media_oss_key_prefix() -> String {
    "pointer-media-attachments/".to_string()
}

fn default_media_oss_presign_expires_sec() -> u32 {
    604_800 // 7 days (Aliyun OSS V4 presigned URL max)
}

fn default_media_oss_delete_after_use() -> bool {
    true
}

/// Aliyun OSS settings for large `media_understand` video uploads (HTTP `video_url` to DashScope).
/// API: PutObject + V4 presigned GET — see Aliyun OSS developer reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaOssConfig {
    #[serde(default, rename = "enabled")]
    pub enabled: bool,
    #[serde(default, rename = "bucket")]
    pub bucket: String,
    /// Region id, e.g. `cn-hangzhou` (not `oss-cn-hangzhou`).
    #[serde(default, rename = "region")]
    pub region: String,
    /// Optional custom endpoint, e.g. `https://oss-cn-hangzhou.aliyuncs.com`.
    #[serde(default, rename = "endpoint")]
    pub endpoint: String,
    #[serde(default, rename = "accessKeyId")]
    pub access_key_id: String,
    #[serde(default, rename = "accessKeySecret")]
    pub access_key_secret: String,
    #[serde(default = "default_media_oss_key_prefix", rename = "keyPrefix")]
    pub key_prefix: String,
    #[serde(
        default = "default_media_oss_presign_expires_sec",
        rename = "presignExpiresSec"
    )]
    pub presign_expires_sec: u32,
    #[serde(
        default = "default_media_oss_delete_after_use",
        rename = "deleteAfterUse"
    )]
    pub delete_after_use: bool,
}

impl Default for MediaOssConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bucket: String::new(),
            region: String::new(),
            endpoint: String::new(),
            access_key_id: String::new(),
            access_key_secret: String::new(),
            key_prefix: default_media_oss_key_prefix(),
            presign_expires_sec: default_media_oss_presign_expires_sec(),
            delete_after_use: default_media_oss_delete_after_use(),
        }
    }
}

impl MediaOssConfig {
    /// Whether OSS upload is enabled and minimally configured (credentials may come from env).
    pub fn wants_upload(&self) -> bool {
        self.enabled && !self.bucket.trim().is_empty() && !self.region.trim().is_empty()
    }
}

/// 按用户隔离的运行时设置。
///
/// 这几项决定「我这一次运行/我的终端」长什么样，多用户共用一个
/// `user_settings.json` 时一个用户改了会影响所有人。因此单独存到
/// `user-settings/<uid>.json`，读取时覆盖全局值。
///
/// 全局文件里的同名项仍然有效，作为「没设置过的用户的默认值」。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserRuntimeOverlay {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "terminalEnvOverrides"
    )]
    pub terminal_env_overrides: Option<std::collections::HashMap<String, String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "maxParallelToolCalls"
    )]
    pub max_parallel_tool_calls: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "maxParallelSubAgents"
    )]
    pub max_parallel_sub_agents: Option<u32>,
}

/// Persisted user preferences (theme, optional UI cache).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSettings {
    #[serde(default = "default_theme", rename = "theme")]
    pub theme: String,
    /// UI language: `system`, `zh-CN`, or `en`.
    #[serde(default = "default_ui_locale", rename = "uiLocale")]
    pub ui_locale: String,
    /// P2b：全局（非插件）MCP server 列表（界面直接配置，优先于 pointer-server.toml）。
    #[serde(default, rename = "globalMcpServers")]
    pub global_mcp_servers: Vec<crate::plugins::manifest::McpServerDecl>,
    #[serde(default, rename = "userNickname")]
    pub user_nickname: Option<String>,
    /// 每个 agent 的技能开关表。运行时解析：base（`defaultSkillIds` + 企业
    /// `default_on`）先减 `off` 再加 `on`；没有记录的技能跟随默认值。
    #[serde(default, rename = "agentSkillState")]
    pub agent_skill_state: AgentSkillState,
    #[serde(default = "default_memory_enabled", rename = "memoryEnabled")]
    pub memory_enabled: bool,
    #[serde(
        default = "default_user_profile_enabled",
        rename = "userProfileEnabled"
    )]
    pub user_profile_enabled: bool,
    /// Global coding preferences injected as `[USER RULES]` (see `user_rules` module).
    #[serde(default, rename = "userCodingRules")]
    pub user_coding_rules: String,
    #[serde(default = "default_memory_char_limit", rename = "memoryCharLimit")]
    pub memory_char_limit: u32,
    #[serde(default = "default_user_char_limit", rename = "userCharLimit")]
    pub user_char_limit: u32,
    #[serde(
        default = "default_memory_nudge_interval",
        rename = "memoryNudgeInterval"
    )]
    pub memory_nudge_interval: u32,
    #[serde(
        default = "default_background_review_enabled",
        rename = "backgroundReviewEnabled"
    )]
    pub background_review_enabled: bool,
    #[serde(
        default = "default_skill_creation_nudge_interval",
        rename = "skillCreationNudgeInterval"
    )]
    pub skill_creation_nudge_interval: u32,
    #[serde(default = "default_curator_enabled", rename = "curatorEnabled")]
    pub curator_enabled: bool,
    #[serde(default = "default_curator_idle_hours", rename = "curatorIdleHours")]
    pub curator_idle_hours: u32,
    #[serde(
        default = "default_curator_interval_days",
        rename = "curatorIntervalDays"
    )]
    pub curator_interval_days: u32,
    #[serde(
        default = "default_computer_auto_compact",
        rename = "computerAutoCompact"
    )]
    pub computer_auto_compact: bool,
    /// Play a short chime when a chat turn finishes (UI preference).
    #[serde(default = "default_play_sound_on_finish", rename = "playSoundOnFinish")]
    pub play_sound_on_finish: bool,
    /// Collapse intermediate process entries by default; only show final output
    /// for completed turns (UI preference).
    #[serde(
        default = "default_collapse_process_by_default",
        rename = "collapseProcessByDefault"
    )]
    pub collapse_process_by_default: bool,
    /// Show the per-turn file-change summary under chat turns (UI preference).
    #[serde(
        default = "default_show_turn_file_changes",
        rename = "showTurnFileChanges"
    )]
    pub show_turn_file_changes: bool,
    #[serde(default, rename = "mediaOss")]
    pub media_oss: MediaOssConfig,
    // --- Model-service config (user-configurable; persisted in user_settings.json) ---
    #[serde(default = "default_providers_empty", rename = "providers")]
    pub providers: Vec<ProviderConfig>,
    #[serde(default = "default_active_provider_id", rename = "activeProviderId")]
    pub active_provider_id: String,
    #[serde(default = "default_model_name", rename = "model")]
    pub model: String,
    #[serde(default = "default_model_temperature", rename = "temperature")]
    pub temperature: f32,
    #[serde(default = "default_model_max_tokens", rename = "maxTokens")]
    pub max_tokens: u32,
    #[serde(default = "default_tool_approval_mode", rename = "toolApprovalMode")]
    pub tool_approval_mode: String,
    // `workspaceRoot` 已移除：工作区是会话级概念，持久化在 `conversations` 表。
    // 老 `user_settings.json` 里若还留着这个键，serde 会忽略（无 deny_unknown_fields）。
    #[serde(default = "default_lead_agent_id", rename = "leadAgentId")]
    pub lead_agent_id: String,
    #[serde(
        default = "platform_default_context_compression_enabled",
        rename = "contextCompressionEnabled"
    )]
    pub context_compression_enabled: bool,
    #[serde(
        default = "platform_default_context_budget_tokens",
        rename = "contextBudgetTokens",
        alias = "contextBudgetChars"
    )]
    pub context_budget_tokens: u32,
    #[serde(
        default = "platform_default_context_keep_recent_user_turns",
        rename = "contextKeepRecentUserTurns"
    )]
    pub context_keep_recent_user_turns: u32,
    #[serde(
        default = "platform_default_context_summary_max_tokens",
        rename = "contextSummaryMaxTokens"
    )]
    pub context_summary_max_tokens: u32,
    #[serde(default = "platform_default_max_tool_rounds", rename = "maxToolRounds")]
    pub max_tool_rounds: u32,
    #[serde(default = "default_file_read_max_bytes", rename = "fileReadMaxBytes")]
    pub file_read_max_bytes: u32,
    #[serde(default = "default_file_line_max_bytes", rename = "fileLineMaxBytes")]
    pub file_line_max_bytes: u32,
    #[serde(
        default = "default_file_grep_max_results",
        rename = "fileGrepMaxResults"
    )]
    pub file_grep_max_results: u32,
    #[serde(
        default = "default_terminal_output_max_bytes",
        rename = "terminalOutputMaxBytes"
    )]
    pub terminal_output_max_bytes: u32,
    #[serde(
        default = "default_terminal_timeout_seconds",
        rename = "terminalTimeoutSeconds"
    )]
    pub terminal_timeout_seconds: u32,
    #[serde(
        default = "default_terminal_max_wall_hours",
        rename = "terminalMaxWallHours"
    )]
    pub terminal_max_wall_hours: u32,
    #[serde(
        default = "default_attachment_upload_max_bytes",
        rename = "attachmentUploadMaxBytes"
    )]
    pub attachment_upload_max_bytes: u32,
    #[serde(
        default = "platform_default_max_sub_agent_tool_rounds",
        rename = "maxSubAgentToolRounds"
    )]
    pub max_sub_agent_tool_rounds: u32,
    #[serde(
        default = "platform_default_max_sub_agent_spawn_depth",
        rename = "maxSubAgentSpawnDepth"
    )]
    pub max_sub_agent_spawn_depth: u32,
    #[serde(
        default = "platform_default_max_children_per_agent",
        rename = "maxChildrenPerAgent"
    )]
    pub max_children_per_agent: u32,
    #[serde(
        default = "platform_default_raw_content_view_enabled",
        rename = "rawContentViewEnabled"
    )]
    pub raw_content_view_enabled: bool,
    #[serde(
        default = "default_debug_dump_llm_prompts",
        rename = "debugDumpLlmPrompts"
    )]
    pub debug_dump_llm_prompts: bool,
    #[serde(default, rename = "terminalEnvOverrides")]
    pub terminal_env_overrides: HashMap<String, String>,
    #[serde(default = "default_debug_menus_enabled", rename = "debugMenusEnabled")]
    pub debug_menus_enabled: bool,
    /// Write every desktop screenshot bundle under `<app data>/computer-captures/`.
    ///
    /// Independent of `debug_menus_enabled`: that one gates UI sections, this one
    /// decides whether pixels hit disk. Separate because captures are large
    /// (hundreds of KB per round) and only wanted while diagnosing one run.
    #[serde(default, rename = "debugSaveComputerCaptures")]
    pub debug_save_computer_captures: bool,
    #[serde(
        default = "default_task_board_show_child_boards",
        rename = "taskBoardShowChildBoards"
    )]
    pub task_board_show_child_boards: bool,
    #[serde(
        default = "default_user_dynamic_inject_enabled",
        rename = "userDynamicInjectEnabled"
    )]
    pub user_dynamic_inject_enabled: bool,
    #[serde(
        default,
        rename = "agentDefaultModels",
        deserialize_with = "deserialize_agent_default_models",
        serialize_with = "serialize_agent_default_models"
    )]
    pub agent_default_models: HashMap<String, AgentModelRef>,
    #[serde(default, rename = "agentTaskBoardHistoryTrim")]
    pub agent_task_board_history_trim: HashMap<String, bool>,
    #[serde(default = "default_computer_human_like", rename = "computerHumanLike")]
    pub computer_human_like: bool,
    #[serde(
        default = "default_computer_mouse_fluctuation_percent",
        rename = "computerMouseFluctuationPercent"
    )]
    pub computer_mouse_fluctuation_percent: f64,
    #[serde(default = "default_computer_delegation", rename = "computerDelegation")]
    pub computer_delegation: String,
    #[serde(
        default = "default_computer_show_monitor_picker",
        rename = "computerShowMonitorPicker"
    )]
    pub computer_show_monitor_picker: bool,
    #[serde(
        default = "default_computer_auto_switch_monitor",
        rename = "computerAutoSwitchMonitor"
    )]
    pub computer_auto_switch_monitor: bool,
    /// Delay before `type_text_via_clipboard` restores the previous clipboard
    /// content after Cmd+V. Measured on TextEdit: 30 ms lost 10/30 pastes,
    /// 50 ms was 30/30 — but Chrome webviews and iPhone Mirroring still pasted
    /// the previous content at 50 ms. See `DEFAULT_COMPUTER_PASTE_RESTORE_DELAY_MS`.
    #[serde(
        default = "default_computer_paste_restore_delay_ms",
        rename = "computerPasteRestoreDelayMs"
    )]
    pub computer_paste_restore_delay_ms: u32,
    #[serde(default, rename = "agentUiOverrides")]
    pub agent_ui_overrides: HashMap<String, crate::agents::AgentUiConfig>,
    #[serde(
        default = "default_web_search_model_setting",
        rename = "webSearchModel"
    )]
    pub web_search_model: String,
    #[serde(default, rename = "mediaModelOverrides")]
    pub media_model_overrides: MediaModelOverrides,
    #[serde(default, rename = "agentPerformanceModes")]
    pub agent_performance_modes: HashMap<String, String>,
    #[serde(default, rename = "mediaUnderstanding")]
    pub media_understanding: HashMap<String, ComputerTierLlmConfig>,
    #[serde(default = "default_web_search_llm", rename = "webSearchLlm")]
    pub web_search_llm: ComputerTierLlmConfig,
    #[serde(default, rename = "computerPipelineLlm")]
    pub computer_pipeline_llm: ComputerPipelineLlmSettings,
    #[serde(default = "default_agent_mode_llm", rename = "agentModeLlm")]
    pub agent_mode_llm: HashMap<String, HashMap<String, ComputerTierLlmConfig>>,
    #[serde(
        default,
        rename = "maxParallelToolCalls",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_tool_calls: Option<u32>,
    #[serde(
        default,
        rename = "maxParallelSubAgents",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_sub_agents: Option<u32>,
    #[serde(
        default,
        rename = "maxParallelMediaJobs",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel_media_jobs: Option<u32>,
    #[serde(default = "default_max_concurrent_runs", rename = "maxConcurrentRuns")]
    pub max_concurrent_runs: u32,
    #[serde(
        default = "default_parallel_tool_execution_enabled",
        rename = "parallelToolExecutionEnabled"
    )]
    pub parallel_tool_execution_enabled: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            ui_locale: default_ui_locale(),
            user_nickname: None,
            global_mcp_servers: Vec::new(),
            agent_skill_state: HashMap::new(),
            memory_enabled: default_memory_enabled(),
            computer_paste_restore_delay_ms: default_computer_paste_restore_delay_ms(),
            computer_delegation: default_computer_delegation(),
            user_profile_enabled: default_user_profile_enabled(),
            user_coding_rules: String::new(),
            memory_char_limit: default_memory_char_limit(),
            user_char_limit: default_user_char_limit(),
            memory_nudge_interval: default_memory_nudge_interval(),
            background_review_enabled: default_background_review_enabled(),
            skill_creation_nudge_interval: default_skill_creation_nudge_interval(),
            curator_enabled: default_curator_enabled(),
            curator_idle_hours: default_curator_idle_hours(),
            curator_interval_days: default_curator_interval_days(),
            computer_auto_compact: default_computer_auto_compact(),
            play_sound_on_finish: default_play_sound_on_finish(),
            collapse_process_by_default: default_collapse_process_by_default(),
            show_turn_file_changes: default_show_turn_file_changes(),
            media_oss: MediaOssConfig::default(),
            providers: default_providers_empty(),
            active_provider_id: default_active_provider_id(),
            model: default_model_name(),
            temperature: platform_default_temperature(),
            max_tokens: platform_default_max_tokens(),
            tool_approval_mode: default_tool_approval_mode(),
            lead_agent_id: default_lead_agent_id(),
            context_compression_enabled: platform_default_context_compression_enabled(),
            context_budget_tokens: platform_default_context_budget_tokens(),
            context_keep_recent_user_turns: platform_default_context_keep_recent_user_turns(),
            context_summary_max_tokens: platform_default_context_summary_max_tokens(),
            max_tool_rounds: platform_default_max_tool_rounds(),
            file_read_max_bytes: default_file_read_max_bytes(),
            file_line_max_bytes: default_file_line_max_bytes(),
            file_grep_max_results: default_file_grep_max_results(),
            terminal_output_max_bytes: default_terminal_output_max_bytes(),
            terminal_timeout_seconds: default_terminal_timeout_seconds(),
            terminal_max_wall_hours: default_terminal_max_wall_hours(),
            attachment_upload_max_bytes: default_attachment_upload_max_bytes(),
            max_sub_agent_tool_rounds: platform_default_max_sub_agent_tool_rounds(),
            max_sub_agent_spawn_depth: platform_default_max_sub_agent_spawn_depth(),
            max_children_per_agent: platform_default_max_children_per_agent(),
            raw_content_view_enabled: platform_default_raw_content_view_enabled(),
            debug_dump_llm_prompts: default_debug_dump_llm_prompts(),
            terminal_env_overrides: HashMap::new(),
            debug_menus_enabled: default_debug_menus_enabled(),
            debug_save_computer_captures: false,
            task_board_show_child_boards: default_task_board_show_child_boards(),
            user_dynamic_inject_enabled: default_user_dynamic_inject_enabled(),
            agent_default_models: default_platform_agent_models(),
            agent_task_board_history_trim: HashMap::new(),
            computer_human_like: true,
            computer_mouse_fluctuation_percent: default_computer_mouse_fluctuation_percent(),
            computer_show_monitor_picker: default_computer_show_monitor_picker(),
            computer_auto_switch_monitor: default_computer_auto_switch_monitor(),
            agent_ui_overrides: HashMap::new(),
            web_search_model: default_web_search_model_setting(),
            media_model_overrides: default_media_generation_overrides(),
            agent_performance_modes: HashMap::new(),
            media_understanding: HashMap::new(),
            web_search_llm: default_web_search_llm(),
            computer_pipeline_llm: ComputerPipelineLlmSettings::default(),
            agent_mode_llm: default_agent_mode_llm(),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
            max_parallel_media_jobs: None,
            max_concurrent_runs: default_max_concurrent_runs(),
            parallel_tool_execution_enabled: true,
        }
    }
}

/// Per-tier LLM overrides for Computer Use Agent.
///
/// 引用本身与 [`AgentModelRef`] 同口径：`modelId` 是权威键，`providerId`/`model`
/// 只用于读老数据；档位参数（思考开关 / 强度）仍随这一条一起写。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerTierLlmConfig {
    #[serde(default, rename = "providerId")]
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "modelId",
        alias = "model_id"
    )]
    pub model_id: Option<String>,
    #[serde(default = "default_tier_enable_thinking", rename = "enableThinking")]
    pub enable_thinking: bool,
    #[serde(default, rename = "thinkingBudget")]
    pub thinking_budget: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reasoningEffort"
    )]
    pub reasoning_effort: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "thinkingIntensity"
    )]
    pub thinking_intensity: Option<String>,
}

impl ComputerTierLlmConfig {
    /// 未配置：既没有 id，也没有老形状的模型名。
    pub fn is_configured(&self) -> bool {
        self.explicit_model_id().is_some() || !self.model.trim().is_empty()
    }

    pub fn explicit_model_id(&self) -> Option<String> {
        self.model_id.as_deref().and_then(normalize_model_id)
    }

    /// 作为引用看待（交给 [`resolve_model_ref`]）。
    pub fn as_ref(&self) -> AgentModelRef {
        AgentModelRef {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            model_id: self.model_id.clone(),
        }
    }
}

/// 单写：有 id 只输出 `modelId` + 档位参数；否则退回老形状。
impl Serialize for ComputerTierLlmConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        match self.explicit_model_id() {
            Some(id) => map.serialize_entry("modelId", &id)?,
            None => {
                if !self.provider_id.trim().is_empty() {
                    map.serialize_entry("providerId", self.provider_id.trim())?;
                }
                if !self.model.trim().is_empty() {
                    map.serialize_entry("model", self.model.trim())?;
                }
            }
        }
        map.serialize_entry("enableThinking", &self.enable_thinking)?;
        if self.thinking_budget.is_some() {
            map.serialize_entry("thinkingBudget", &self.thinking_budget)?;
        }
        if let Some(v) = &self.reasoning_effort {
            map.serialize_entry("reasoningEffort", v)?;
        }
        if let Some(v) = &self.thinking_intensity {
            map.serialize_entry("thinkingIntensity", v)?;
        }
        map.end()
    }
}

fn default_tier_enable_thinking() -> bool {
    true
}

/// Per-phase model ids and thinking budgets for host verify pipeline.
///
/// 引用口径与 [`AgentModelRef`] 一致：`*ModelId` 是权威键，`decision` /
/// `decisionProviderId` 这类老字段只为读老数据保留，序列化时有 id 就不再输出。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerPipelineLlmSettings {
    #[serde(default = "default_pipeline_model_decision")]
    pub decision: String,
    #[serde(default = "default_pipeline_model_position")]
    pub position: String,
    #[serde(default = "default_pipeline_model_verify")]
    pub verify: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "decisionModelId",
        alias = "decision_model_id"
    )]
    pub decision_model_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "positionModelId",
        alias = "position_model_id"
    )]
    pub position_model_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "verifyModelId",
        alias = "verify_model_id"
    )]
    pub verify_model_id: Option<String>,
    #[serde(
        default = "default_computer_llm_provider",
        rename = "decisionProviderId"
    )]
    pub decision_provider_id: String,
    #[serde(
        default = "default_computer_llm_provider",
        rename = "positionProviderId"
    )]
    pub position_provider_id: String,
    #[serde(default = "default_computer_llm_provider", rename = "verifyProviderId")]
    pub verify_provider_id: String,
    #[serde(
        default = "default_pipeline_thinking_intensity_position",
        rename = "positionThinkingIntensity",
        alias = "positionThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub position_thinking_intensity: Option<String>,
    #[serde(
        default = "default_pipeline_thinking_intensity_verify",
        rename = "verifyThinkingIntensity",
        alias = "verifyThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub verify_thinking_intensity: Option<String>,
    /// Model for the `locate_element` grounding tool. Empty = inherit the agent model.
    #[serde(default, rename = "locate")]
    pub locate: String,
    #[serde(default, rename = "locateProviderId")]
    pub locate_provider_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateModelId",
        alias = "locate_model_id"
    )]
    pub locate_model_id: Option<String>,
    /// `off` = thinking off (the P0 default for grounding).
    #[serde(
        default = "default_pipeline_thinking_intensity_locate",
        rename = "locateThinkingIntensity",
        alias = "locateThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub locate_thinking_intensity: Option<String>,
    /// Model for the locate verifier. Empty = follow `locate`.
    #[serde(default, rename = "locateVerify")]
    pub locate_verify: String,
    #[serde(default, rename = "locateVerifyProviderId")]
    pub locate_verify_provider_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateVerifyModelId",
        alias = "locate_verify_model_id"
    )]
    pub locate_verify_model_id: Option<String>,
    /// `None` = follow the locate phase's intensity.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateVerifyThinkingIntensity",
        alias = "locateVerifyThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub locate_verify_thinking_intensity: Option<String>,
    /// 按档位覆盖上面三个槽位（fast / standard / expert）。
    ///
    /// 空字段 = 落回同名字段的全局值 —— 用户只改「定位模型」时，另外两个槽位
    /// 仍走全局。缺整个 mode = 三槽全继承。老配置没有这个键，行为不变。
    #[serde(default, rename = "byTier", skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub by_tier: std::collections::BTreeMap<String, TierPipelineLlm>,
}

/// 写一个「双读单写」的引用槽：有 id 只写 `id_key`，否则写老形状两键。
fn serialize_model_ref_slot<M: serde::ser::SerializeMap>(
    map: &mut M,
    id_key: &'static str,
    model_id: &Option<String>,
    provider_key: &'static str,
    provider_id: &str,
    model_key: &'static str,
    model: &str,
) -> Result<(), M::Error> {
    if let Some(id) = model_id.as_deref().and_then(normalize_model_id) {
        return map.serialize_entry(id_key, &id);
    }
    if !provider_id.trim().is_empty() {
        map.serialize_entry(provider_key, provider_id.trim())?;
    }
    if !model.trim().is_empty() {
        map.serialize_entry(model_key, model.trim())?;
    }
    Ok(())
}

impl Serialize for ComputerPipelineLlmSettings {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        serialize_model_ref_slot(
            &mut map,
            "decisionModelId",
            &self.decision_model_id,
            "decisionProviderId",
            &self.decision_provider_id,
            "decision",
            &self.decision,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "positionModelId",
            &self.position_model_id,
            "positionProviderId",
            &self.position_provider_id,
            "position",
            &self.position,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "verifyModelId",
            &self.verify_model_id,
            "verifyProviderId",
            &self.verify_provider_id,
            "verify",
            &self.verify,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "locateModelId",
            &self.locate_model_id,
            "locateProviderId",
            &self.locate_provider_id,
            "locate",
            &self.locate,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "locateVerifyModelId",
            &self.locate_verify_model_id,
            "locateVerifyProviderId",
            &self.locate_verify_provider_id,
            "locateVerify",
            &self.locate_verify,
        )?;
        map.serialize_entry(
            "positionThinkingIntensity",
            &self.position_thinking_intensity,
        )?;
        map.serialize_entry("verifyThinkingIntensity", &self.verify_thinking_intensity)?;
        map.serialize_entry("locateThinkingIntensity", &self.locate_thinking_intensity)?;
        map.serialize_entry(
            "locateVerifyThinkingIntensity",
            &self.locate_verify_thinking_intensity,
        )?;
        if !self.by_tier.is_empty() {
            map.serialize_entry("byTier", &self.by_tier)?;
        }
        map.end()
    }
}

/// 单个档位对「定位 / 定位验证 / 动作验证」三个槽位的覆盖。
///
/// 每个字段都可留空 —— 空即继承 `ComputerPipelineLlmSettings` 的同名字段。
/// 之所以带上 provider 和 thinking：换模型常常同时换 provider，
/// 而「快速档 thinking off、专家档 on」也只能在这里表达。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct TierPipelineLlm {
    #[serde(default)]
    pub locate: String,
    #[serde(default, rename = "locateProviderId")]
    pub locate_provider_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateModelId",
        alias = "locate_model_id"
    )]
    pub locate_model_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateThinkingIntensity",
        alias = "locateThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub locate_thinking_intensity: Option<String>,
    #[serde(default, rename = "locateVerify")]
    pub locate_verify: String,
    #[serde(default, rename = "locateVerifyProviderId")]
    pub locate_verify_provider_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateVerifyModelId",
        alias = "locate_verify_model_id"
    )]
    pub locate_verify_model_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "locateVerifyThinkingIntensity",
        alias = "locateVerifyThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub locate_verify_thinking_intensity: Option<String>,
    #[serde(default)]
    pub verify: String,
    #[serde(default, rename = "verifyProviderId")]
    pub verify_provider_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "verifyModelId",
        alias = "verify_model_id"
    )]
    pub verify_model_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "verifyThinkingIntensity",
        alias = "verifyThinkingBudget",
        deserialize_with = "deserialize_thinking_intensity"
    )]
    pub verify_thinking_intensity: Option<String>,
}

impl Serialize for TierPipelineLlm {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        serialize_model_ref_slot(
            &mut map,
            "locateModelId",
            &self.locate_model_id,
            "locateProviderId",
            &self.locate_provider_id,
            "locate",
            &self.locate,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "locateVerifyModelId",
            &self.locate_verify_model_id,
            "locateVerifyProviderId",
            &self.locate_verify_provider_id,
            "locateVerify",
            &self.locate_verify,
        )?;
        serialize_model_ref_slot(
            &mut map,
            "verifyModelId",
            &self.verify_model_id,
            "verifyProviderId",
            &self.verify_provider_id,
            "verify",
            &self.verify,
        )?;
        if let Some(v) = &self.locate_thinking_intensity {
            map.serialize_entry("locateThinkingIntensity", v)?;
        }
        if let Some(v) = &self.locate_verify_thinking_intensity {
            map.serialize_entry("locateVerifyThinkingIntensity", v)?;
        }
        if let Some(v) = &self.verify_thinking_intensity {
            map.serialize_entry("verifyThinkingIntensity", v)?;
        }
        map.end()
    }
}

impl Default for ComputerPipelineLlmSettings {
    fn default() -> Self {
        Self {
            decision: default_pipeline_model_decision(),
            position: default_pipeline_model_position(),
            verify: default_pipeline_model_verify(),
            decision_model_id: None,
            position_model_id: None,
            verify_model_id: None,
            decision_provider_id: default_computer_llm_provider(),
            position_provider_id: default_computer_llm_provider(),
            verify_provider_id: default_computer_llm_provider(),
            position_thinking_intensity: default_pipeline_thinking_intensity_position(),
            verify_thinking_intensity: default_pipeline_thinking_intensity_verify(),
            locate: String::new(),
            locate_provider_id: String::new(),
            locate_model_id: None,
            locate_thinking_intensity: default_pipeline_thinking_intensity_locate(),
            locate_verify: String::new(),
            locate_verify_provider_id: String::new(),
            locate_verify_model_id: None,
            locate_verify_thinking_intensity: None,
            by_tier: std::collections::BTreeMap::new(),
        }
    }
}

fn default_pipeline_model_decision() -> String {
    String::new()
}

fn default_pipeline_model_position() -> String {
    String::new()
}

fn default_pipeline_model_verify() -> String {
    String::new()
}

fn default_computer_llm_provider() -> String {
    String::new()
}

fn default_pipeline_thinking_intensity_position() -> Option<String> {
    Some(PIPELINE_THINKING_INTENSITY_POSITION.into())
}

fn default_pipeline_thinking_intensity_verify() -> Option<String> {
    Some(PIPELINE_THINKING_INTENSITY_VERIFY.into())
}

fn default_pipeline_thinking_intensity_locate() -> Option<String> {
    Some(PIPELINE_THINKING_INTENSITY_LOCATE.into())
}

/// Position tweaks the coordinate after a locate, so it keeps some reasoning.
pub const PIPELINE_THINKING_INTENSITY_POSITION: &str = "medium";

/// Verify only answers yes/no on an image it is already looking at. Thinking
/// here costs a reasoning pass on every action and changes nothing — the old
/// budget default of 256 was 「low」, which is why a user who picked 「off」 and
/// stored `0` silently kept thinking on: `0` meant 「unset」 in this field.
pub const PIPELINE_THINKING_INTENSITY_VERIFY: &str = "off";

/// Grounding is a pure coordinate task; the P0 default has always been off.
pub const PIPELINE_THINKING_INTENSITY_LOCATE: &str = "off";

/// Read a phase's thinking intensity, accepting the legacy budget number.
///
/// `0` becomes `"off"`, not `None`: picking zero was the user asking for no
/// thinking, and the old code dropped that request for every phase except
/// locate. Unknown strings become `None` so a typo falls back to 「inherit」
/// rather than silently disabling a phase.
fn deserialize_thinking_intensity<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|v| normalize_thinking_intensity(&v)))
}

/// 归一思考强度：合法字符串按枚举规范化，数字按预算折算；非法值 → `None`
/// （= 跟随），而不是静默关掉某个阶段。
///
/// 反序列化路径和官网下发路径共用这一份，避免两处判断漂移。
fn normalize_thinking_intensity(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => {
            crate::thinking_strategy::ThinkingIntensity::parse(s).map(|i| i.as_str().to_string())
        }
        serde_json::Value::Number(n) => n.as_u64().map(|b| {
            crate::thinking_strategy::intensity_from_budget(b.min(u32::MAX as u64) as u32)
                .as_str()
                .to_string()
        }),
        _ => None,
    }
}

/// In-memory platform configuration. Only session-scoped / sensitive fields
/// live here (never persisted): runtime provider list (with injected keys),
/// OAuth media OSS credentials. All user-editable preferences (incl. debug)
/// live in [`UserSettings`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformSettings {
    pub providers: Vec<ProviderConfig>,
    /// Wire-compat name list from official APIs (`modelCatalog`). This client
    /// does not use it to build providers; `platformProviders` is the directory.
    #[serde(
        default,
        rename = "modelCatalog",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub model_catalog: HashMap<String, Vec<String>>,
    /// 平台下发的场景档位默认（agent/media/computer 快速/标准/高级默认模型映射）；
    /// merge 时补齐用户缺失档位，不持久化到用户设置。
    #[serde(default, rename = "tierDefaults", alias = "tier_defaults")]
    pub tier_defaults: serde_json::Value,
    #[serde(default, rename = "mediaOss")]
    pub media_oss: MediaOssConfig,
    /// Platform provider IDs loaded from standalone `[[llm_providers]]`.
    /// In-memory only; never serialized or persisted.
    #[serde(skip)]
    pub configured_llm_provider_ids: std::collections::HashSet<String>,
    /// Set when `update_debug_session_settings` replaces platform providers;
    /// debug providers must not become automatic defaults.
    #[serde(skip)]
    pub debug_session_providers: bool,
}

/// Process-local debug model configuration. This DTO must never be persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugSessionSettings {
    pub providers: Vec<ProviderConfig>,
    #[serde(rename = "activeProviderId")]
    pub active_provider_id: String,
    pub model: String,
    pub temperature: f32,
    #[serde(rename = "maxTokens")]
    pub max_tokens: u32,
    #[serde(rename = "computerPipelineLlm")]
    pub computer_pipeline_llm: ComputerPipelineLlmSettings,
    #[serde(rename = "agentModeLlm")]
    pub agent_mode_llm: HashMap<String, HashMap<String, ComputerTierLlmConfig>>,
    #[serde(rename = "mediaUnderstanding")]
    pub media_understanding: HashMap<String, ComputerTierLlmConfig>,
}

impl From<&ModelSettings> for DebugSessionSettings {
    fn from(merged: &ModelSettings) -> Self {
        Self {
            providers: merged.providers.clone(),
            active_provider_id: merged.active_provider_id.clone(),
            model: merged.model.clone(),
            temperature: merged.temperature,
            max_tokens: merged.max_tokens,
            computer_pipeline_llm: merged.computer_pipeline_llm.clone(),
            agent_mode_llm: merged.agent_mode_llm.clone(),
            media_understanding: merged.media_understanding.clone(),
        }
    }
}

/// Redact provider credentials while retaining all process-local debug fields.
///
/// The dedicated WEB endpoint returns this DTO instead of
/// [`WebEffectiveSettingsView`], whose serializer intentionally strips debug
/// fields. A masked key is accepted by the update boundary and resolved back
/// to the current in-memory credential.
pub fn redact_debug_session_settings_for_web(settings: &mut DebugSessionSettings) {
    for provider in &mut settings.providers {
        provider.api_key = if provider.api_key.trim().is_empty() {
            String::new()
        } else {
            "****".into()
        };
    }
}

/// Provider entries we do not ship or persist (legacy / third-party).
pub fn is_openrouter_provider(p: &ProviderConfig) -> bool {
    if p.id.eq_ignore_ascii_case("openrouter") {
        return true;
    }
    let name = p.name.to_ascii_lowercase();
    if name.contains("openrouter") || name.contains("open router") {
        return true;
    }
    let url = p.base_url.to_ascii_lowercase();
    url.contains("openrouter.ai")
}

pub fn filter_openrouter_providers(providers: Vec<ProviderConfig>) -> Vec<ProviderConfig> {
    providers
        .into_iter()
        .filter(|p| !is_openrouter_provider(p))
        .collect()
}

/// 测试用：带 qwen + deepseek 服务商的运行时设置（本地默认不再内置平台服务商）。
#[cfg(test)]
pub(crate) fn sample_settings() -> ModelSettings {
    let mut s = ModelSettings {
        active_provider_id: "qwen".into(),
        ..Default::default()
    };
    s.model = "qwen3.5-plus".into();
    s.providers.push(ProviderConfig {
        id: "qwen".into(),
        name: "千问".into(),
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
        api_key: String::new(),
        models: vec!["qwen3.5-plus".into(), "qwen3.7-flash".into()],
        reasoning_in_messages: Some(false),
        temperature: None,
        top_p: None,
        max_tokens: None,
        context_budget_tokens: None,
        model_configs: HashMap::new(),
        enable_thinking: Some(true),
        thinking_budget: Some(2048),
        reasoning_effort: None,
        thinking_protocol: None,
        thinking_intensity: None,
        extra_body: None,
        source: Some("platform".into()),
    });
    s.providers.push(ProviderConfig {
        id: "deepseek".into(),
        name: "深度求索".into(),
        base_url: "https://api.deepseek.com/v1".into(),
        api_key: String::new(),
        models: vec!["deepseek-v4-flash".into(), "deepseek-v4-pro".into()],
        reasoning_in_messages: Some(true),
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
        source: Some("platform".into()),
    });
    s
}

/// The computer triple written by older clients. Used only to recognize that
/// seed on load; new settings start empty, same as general / coder.
fn legacy_builtin_computer_mode_llm() -> HashMap<String, ComputerTierLlmConfig> {
    [
        ("fast", "qwen", "qwen3.7-flash"),
        ("standard", "qwen", "qwen3.8-flash"),
        ("expert", "deepseek", "deepseek-flash"),
    ]
    .into_iter()
    .map(|(mode, provider, model)| {
        (
            mode.to_string(),
            ComputerTierLlmConfig {
                provider_id: provider.to_string(),
                model: model.to_string(),
            model_id: None,
                enable_thinking: true,
                thinking_budget: None,
                reasoning_effort: None,
                thinking_intensity: None,
            },
        )
    })
    .collect()
}

fn default_agent_mode_llm() -> HashMap<String, HashMap<String, ComputerTierLlmConfig>> {
    HashMap::new()
}

/// 联网搜索没有配置时的空值：`model` 为空表示「还没选」，由解析链继续往下找。
fn default_web_search_llm() -> ComputerTierLlmConfig {
    ComputerTierLlmConfig {
        provider_id: String::new(),
        model: String::new(),
            model_id: None,
        enable_thinking: default_tier_enable_thinking(),
        thinking_budget: None,
        reasoning_effort: None,
        thinking_intensity: None,
    }
}

fn default_platform_agent_models() -> HashMap<String, AgentModelRef> {
    HashMap::new()
}

fn platform_default_context_compression_enabled() -> bool {
    true
}

fn platform_default_context_budget_tokens() -> u32 {
    256 * 1024
}

fn platform_default_context_keep_recent_user_turns() -> u32 {
    3
}

fn platform_default_context_summary_max_tokens() -> u32 {
    2048
}

fn platform_default_max_tool_rounds() -> u32 {
    5000
}

fn platform_default_max_sub_agent_tool_rounds() -> u32 {
    500
}

fn platform_default_max_sub_agent_spawn_depth() -> u32 {
    2
}

fn platform_default_max_children_per_agent() -> u32 {
    max_children_per_agent_ceiling()
}

fn platform_default_raw_content_view_enabled() -> bool {
    false
}

fn platform_default_temperature() -> f32 {
    0.7
}

fn platform_default_max_tokens() -> u32 {
    64_000
}

fn default_providers_empty() -> Vec<ProviderConfig> {
    // 平台模型配置全部由平台下发；本地默认无任何平台服务商。
    Vec::new()
}

impl Default for PlatformSettings {
    fn default() -> Self {
        Self {
            providers: default_providers_empty(),
            model_catalog: HashMap::new(),
            tier_defaults: serde_json::Value::Null,
            media_oss: MediaOssConfig::default(),
            configured_llm_provider_ids: std::collections::HashSet::new(),
            debug_session_providers: false,
        }
    }
}

/// API response: user + platform slices and merged runtime view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveSettingsView {
    pub user: UserSettings,
    pub platform: PlatformSettings,
    pub merged: ModelSettings,
    #[serde(rename = "canEditPlatform")]
    pub can_edit_platform: bool,
    /// 平台管理员：只认控制面签发的会话票，平台面（连接 / 分享）用它。
    #[serde(rename = "isPlatformAdmin")]
    pub is_platform_admin: bool,
    /// 本地管理员：桌面壳恒真，或 `[auth] admins` 名单命中，或 standalone 运维会话。
    /// 本机特权面（特权设置分区、调试面板、会话可见范围）用它。
    #[serde(default, rename = "isLocalAdmin")]
    pub is_local_admin: bool,
}

/// Debug-only settings (visible when debug menus are enabled).
/// Omitted from pointer-server Web API responses for **non-admin** users so
/// casual clients do not round-trip session-only debug state.
///
/// **The debug switches below are admin-only and server-retained.** They are
/// listed on purpose: a non-admin GET omits them (so the Web client never sees
/// or edits debug state), and a non-admin PUT runs
/// [`preserve_platform_debug_settings_in_user`] /
/// [`preserve_platform_debug_settings_in_model`], which copies the stored value
/// over the incoming one. Clients that render the settings page must therefore
/// treat these keys as read-only for non-admins: absent on read, unchanged on
/// write. Admins round-trip them normally.
///
/// Scene tier maps (`agentModeLlm` / `mediaUnderstanding` / `computerTierLlm`),
/// tool-round caps (`maxToolRounds` / `maxSubAgentToolRounds`) and the
/// sub-agent delegation caps (`maxSubAgentSpawnDepth` /
/// `maxChildrenPerAgent`) are **user preferences**, not debug state: every user
/// can edit them in Settings and they must round-trip on GET/PUT. Do not list
/// them here or non-admin saves will drop the user's value.
const DEBUG_WEB_SETTINGS_JSON_KEYS: &[&str] = &[
    // Privileged user-level (admin-only UI/write of own file)
    "terminalEnvOverrides",
    "debugDumpLlmPrompts",
    "rawContentViewEnabled",
    "debugMenusEnabled",
    "debugSaveComputerCaptures",
    // Share-owned fields still stripped on non-admin GET so round-trip cannot
    // clobber share via serde defaults (admin sections are hidden in UI).
    "taskBoardShowChildBoards",
    "agentUiOverrides",
    "computerPipelineLlm",
    "agentTaskBoardHistoryTrim",
];

fn strip_debug_keys_from_settings_object(value: &mut serde_json::Value) {
    let serde_json::Value::Object(obj) = value else {
        return;
    };
    for key in DEBUG_WEB_SETTINGS_JSON_KEYS {
        obj.remove(*key);
    }
}

fn redact_provider_api_keys_in_array(providers: &mut serde_json::Value) {
    let serde_json::Value::Array(items) = providers else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let masked = obj
            .get("apiKey")
            .and_then(|v| v.as_str())
            .is_some_and(|k| !k.is_empty());
        obj.insert(
            "apiKey".into(),
            serde_json::Value::String(if masked { "****".into() } else { String::new() }),
        );
    }
}

fn redact_media_oss_secrets(oss: &mut serde_json::Value) {
    let Some(obj) = oss.as_object_mut() else {
        return;
    };
    obj.remove("accessKeySecret");
}

fn redact_settings_object_secrets(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    strip_debug: bool,
) {
    // Debug / mode-LLM fields now live in the user slice; non-admins must not
    // see them there either (admins keep them for save→reopen round-trips).
    if let Some(user) = obj.get_mut("user") {
        if strip_debug {
            strip_debug_keys_from_settings_object(user);
        }
        if let Some(user_obj) = user.as_object_mut() {
            if let Some(providers) = user_obj.get_mut("providers") {
                redact_provider_api_keys_in_array(providers);
            }
            if let Some(oss) = user_obj.get_mut("mediaOss") {
                redact_media_oss_secrets(oss);
            }
        }
    }
    if let Some(platform) = obj.get_mut("platform") {
        if strip_debug {
            strip_debug_keys_from_settings_object(platform);
        }
        if let Some(platform_obj) = platform.as_object_mut() {
            if let Some(providers) = platform_obj.get_mut("providers") {
                redact_provider_api_keys_in_array(providers);
            }
            if let Some(oss) = platform_obj.get_mut("mediaOss") {
                redact_media_oss_secrets(oss);
            }
        }
    }
    if let Some(merged) = obj.get_mut("merged") {
        if strip_debug {
            strip_debug_keys_from_settings_object(merged);
        }
        if let Some(merged_obj) = merged.as_object_mut() {
            merged_obj.insert("apiKey".into(), serde_json::Value::String(String::new()));
            if let Some(providers) = merged_obj.get_mut("providers") {
                redact_provider_api_keys_in_array(providers);
            }
            if let Some(oss) = merged_obj.get_mut("mediaOss") {
                redact_media_oss_secrets(oss);
            }
        }
    }
}

/// Web PUT from non-admin clients must not overwrite server debug toggles with
/// Web PUT from non-admin clients must not overwrite server debug toggles with
/// serde defaults (those fields are omitted on non-admin GET). Admins receive
/// and may update the fields; callers should skip this preserve for admins.
/// Debug fields now live in user settings, so the server values come from `user`.
pub fn preserve_platform_debug_settings_in_model(
    incoming: &mut ModelSettings,
    user: &UserSettings,
) {
    incoming.raw_content_view_enabled = user.raw_content_view_enabled;
    incoming.debug_dump_llm_prompts = user.debug_dump_llm_prompts;
    incoming.terminal_env_overrides = user.terminal_env_overrides.clone();
    incoming.debug_menus_enabled = user.debug_menus_enabled;
    incoming.task_board_show_child_boards = user.task_board_show_child_boards;
    incoming.agent_ui_overrides = user.agent_ui_overrides.clone();
    incoming.agent_task_board_history_trim = user.agent_task_board_history_trim.clone();
    // `maxSubAgentSpawnDepth` / `maxChildrenPerAgent` are user preferences and are
    // **not** stripped from non-admin GET (see DEBUG_WEB_SETTINGS_JSON_KEYS), so the
    // incoming value is authoritative — do not force it back to the server value.
    incoming.computer_pipeline_llm = user.computer_pipeline_llm.clone();
}

/// UserSettings 版脱敏保护：WEB 非 admin GET 时 user 切片的调试字段被剥掉
/// （DEBUG_WEB_SETTINGS_JSON_KEYS），PUT 回来 serde 默认值会清掉服务端调试配置；
/// 保存前用现有 user 值强改回。admin 走 round-trip 可正常更新，调用方应跳过。
/// Re-apply the values that belong to the platform layer, so a non-admin PUT
/// cannot overwrite them.
///
/// **The debug switches are admin-only, so they are kept.** `debug_dump_llm_prompts`,
/// `raw_content_view_enabled`, `debug_menus_enabled`, `debug_save_computer_captures`
/// and `terminal_env_overrides` are stripped from a non-admin GET, which means the
/// incoming PUT carries serde defaults for them, not user intent — restoring the
/// stored value is the whole point. Admins round-trip these fields and callers
/// skip this helper for them.
pub fn preserve_platform_debug_settings_in_user(
    incoming: &mut UserSettings,
    existing: &UserSettings,
) {
    // Privileged user-level fields — non-admin GET omits them.
    incoming.terminal_env_overrides = existing.terminal_env_overrides.clone();
    incoming.debug_dump_llm_prompts = existing.debug_dump_llm_prompts;
    incoming.raw_content_view_enabled = existing.raw_content_view_enabled;
    incoming.debug_menus_enabled = existing.debug_menus_enabled;
    incoming.debug_save_computer_captures = existing.debug_save_computer_captures;
    // Share-owned fields stripped on non-admin GET.
    incoming.task_board_show_child_boards = existing.task_board_show_child_boards;
    incoming.agent_ui_overrides = existing.agent_ui_overrides.clone();
    incoming.agent_task_board_history_trim = existing.agent_task_board_history_trim.clone();
    incoming.computer_pipeline_llm = existing.computer_pipeline_llm.clone();
}

/// Redact secrets for pointer-server Web API responses.
/// When `strip_debug` is true (non-admin), also omit session-only debug fields.
pub fn redact_settings_json_for_web_api(value: &mut serde_json::Value, strip_debug: bool) {
    let serde_json::Value::Object(obj) = value else {
        return;
    };
    redact_settings_object_secrets(obj, strip_debug);
}

/// Web API response wrapper: redacts secrets for non-admin viewers (desktop Tauri unchanged).
/// Platform admins keep debug / mode-LLM fields so settings save → reopen round-trips.
pub struct WebEffectiveSettingsView(pub EffectiveSettingsView);

impl serde::Serialize for WebEffectiveSettingsView {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut value = serde_json::to_value(&self.0).map_err(serde::ser::Error::custom)?;
        // 脱敏口径是「是不是这台机器上的管理员」：平台管理员与本地管理员都算，
        // 与拆分前的 `is_platform_admin` 取值一致，Web 响应不变。
        let strip_debug = !(self.0.is_platform_admin || self.0.is_local_admin);
        redact_settings_json_for_web_api(&mut value, strip_debug);
        value.serialize(serializer)
    }
}

/// Merge persisted user settings with in-memory platform config.
/// 用户条目是不是「平台服务商的落盘副本」。
///
/// 判据全部来自可观测事实，不做意图猜测：id 相同、地址相同、模型名单相同，
/// 且密钥就是平台那把——那它不携带任何用户自有信息，展示出来只会和平台条目
/// 撞名。用户改过其中任一项（换 key、换地址、加减模型）就不再算副本。
fn is_stale_platform_copy(user: &ProviderConfig, platform: &[ProviderConfig]) -> bool {
    let key = user.api_key.trim();
    if key.is_empty() {
        return false;
    }
    platform.iter().any(|p| {
        let platform_key = p.api_key.trim();
        !platform_key.is_empty()
            && p.id == user.id
            && p.base_url.trim() == user.base_url.trim()
            && p.models == user.models
            && platform_key == key
    })
}

pub fn merge_user_platform(user: &UserSettings, platform: &PlatformSettings) -> ModelSettings {
    // Providers are user-owned (persisted in user_settings.json). Runtime keys
    // (OAuth / login injection) live in platform.providers and are overlaid
    // by provider id so user edits never wipe injected credentials.
    let mut providers = user.providers.clone();
    for provider in &mut providers {
        provider.source = Some("user".into());
    }
    // 平台密钥被注入后落盘的副本不是「用户自己的服务商」：id / 地址 / 模型名单
    // 都和平台那条一致、密钥也是平台那把，说明它只是历史残留。留着会让界面同时
    // 出现两条同名服务商，其中一条顶着平台密钥却显示成「自定义服务」。
    providers.retain(|p| !is_stale_platform_copy(p, &platform.providers));
    // 身份是 (source, id)：用户自己的 `deepseek` 和平台下发的 `deepseek` 是两条
    // 独立记录，可以同名并存。只按 id 去重会把其中一条吞掉——那正是「平台服务商
    // 被显示成自定义服务」的成因。平台密钥只属于平台那条，不注入用户条目。
    let known: std::collections::HashSet<(String, String)> = providers
        .iter()
        .map(|p| {
            (
                p.source.clone().unwrap_or_default(),
                p.id.clone(),
            )
        })
        .collect();
    for platform_provider in &platform.providers {
        let identity = ("platform".to_string(), platform_provider.id.clone());
        if known.contains(&identity) {
            continue;
        }
        let mut p = platform_provider.clone();
        p.source = Some("platform".into());
        providers.push(p);
    }
    let mut active_provider_id = user.active_provider_id.clone();
    let mut model = user.model.clone();
    if crate::deployment_mode::is_standalone() && !platform.debug_session_providers {
        let active_missing = active_provider_id.trim().is_empty()
            || !providers.iter().any(|provider| provider.id == active_provider_id);
        if active_missing {
            if let Some(provider) = providers.iter().find(|provider| {
                provider.source.as_deref() == Some("platform")
                    && platform
                        .configured_llm_provider_ids
                        .contains(provider.id.trim())
                    && !provider.api_key.trim().is_empty()
            }) {
                active_provider_id = provider.id.clone();
                if let Some(first_model) = provider
                    .models
                    .iter()
                    .map(|model| model.trim())
                    .find(|model| !model.is_empty())
                {
                    model = first_model.to_string();
                }
            }
        }
    }
    let mut settings = ModelSettings {
        providers,
        active_provider_id,
        model,
        api_key: String::new(),
        temperature: user.temperature,
        max_tokens: user.max_tokens,
        has_key: platform.providers.iter().any(|p| !p.api_key.is_empty()),
        debug_save_computer_captures: user.debug_save_computer_captures,
        tool_approval_mode: user.tool_approval_mode.clone(),
        // 工作区不再从用户设置继承：每回合由 `run_chat_inner` 注入会话工作区。
        workspace_root: String::new(),
        lead_agent_id: user.lead_agent_id.clone(),
        context_compression_enabled: true,
        context_budget_tokens: user.context_budget_tokens,
        context_keep_recent_user_turns: user.context_keep_recent_user_turns,
        context_summary_max_tokens: user.context_summary_max_tokens,
        max_tool_rounds: user.max_tool_rounds,
        file_read_max_bytes: clamp_file_read_max_bytes(user.file_read_max_bytes),
        computer_paste_restore_delay_ms: clamp_computer_paste_restore_delay_ms(
            user.computer_paste_restore_delay_ms,
        ),
        file_line_max_bytes: clamp_file_line_max_bytes(user.file_line_max_bytes),
        file_grep_max_results: clamp_file_grep_max_results(user.file_grep_max_results),
        terminal_output_max_bytes: clamp_terminal_output_max_bytes(user.terminal_output_max_bytes),
        terminal_timeout_seconds: clamp_terminal_timeout_seconds(user.terminal_timeout_seconds),
        terminal_max_wall_hours: clamp_terminal_max_wall_hours(user.terminal_max_wall_hours),
        attachment_upload_max_bytes: clamp_attachment_upload_max_bytes(
            user.attachment_upload_max_bytes,
        ),
        max_sub_agent_tool_rounds: normalize_max_sub_agent_tool_rounds(
            user.max_sub_agent_tool_rounds,
        ),
        max_sub_agent_spawn_depth: user.max_sub_agent_spawn_depth,
        max_children_per_agent: clamp_max_children_per_agent(user.max_children_per_agent),
        raw_content_view_enabled: user.raw_content_view_enabled,
        debug_dump_llm_prompts: user.debug_dump_llm_prompts,
        terminal_env_overrides: user.terminal_env_overrides.clone(),
        debug_menus_enabled: user.debug_menus_enabled,
        task_board_show_child_boards: user.task_board_show_child_boards,
        user_dynamic_inject_enabled: user.user_dynamic_inject_enabled,
        agent_default_models: user.agent_default_models.clone(),
        agent_task_board_history_trim: user.agent_task_board_history_trim.clone(),
        computer_human_like: user.computer_human_like,
        computer_mouse_fluctuation_percent: clamp_computer_mouse_fluctuation_percent(
            user.computer_mouse_fluctuation_percent,
        ),
        computer_delegation: user.computer_delegation.clone(),
        computer_show_monitor_picker: user.computer_show_monitor_picker,
        computer_auto_switch_monitor: user.computer_auto_switch_monitor,
        memory_enabled: user.memory_enabled,
        user_profile_enabled: user.user_profile_enabled,
        user_coding_rules: user.user_coding_rules.clone(),
        memory_char_limit: user.memory_char_limit,
        user_char_limit: user.user_char_limit,
        memory_nudge_interval: user.memory_nudge_interval,
        background_review_enabled: user.background_review_enabled,
        skill_creation_nudge_interval: user.skill_creation_nudge_interval,
        curator_enabled: user.curator_enabled,
        curator_idle_hours: user.curator_idle_hours,
        curator_interval_days: user.curator_interval_days,
        theme: user.theme.clone(),
        ui_locale: user.ui_locale.clone(),
        agent_ui_overrides: user.agent_ui_overrides.clone(),
        web_search_model: user.web_search_model.clone(),
        media_model_overrides: user.media_model_overrides.clone(),
        agent_performance_modes: user.agent_performance_modes.clone(),
        media_understanding: user.media_understanding.clone(),
        web_search_llm: user.web_search_llm.clone(),
        agent_mode_llm: user.agent_mode_llm.clone(),
        computer_pipeline_llm: user.computer_pipeline_llm.clone(),
        media_oss: platform.media_oss.clone(),
        max_parallel_tool_calls: user.max_parallel_tool_calls,
        max_parallel_sub_agents: user.max_parallel_sub_agents,
        max_parallel_media_jobs: user.max_parallel_media_jobs,
        max_concurrent_runs: user.max_concurrent_runs,
        parallel_tool_execution_enabled: user.parallel_tool_execution_enabled,
        round_enable_thinking: None,
        round_thinking_budget: None,
        round_reasoning_effort: None,
        round_thinking_intensity: None,
        round_thinking_locked: false,
    };
    apply_platform_tier_defaults(&mut settings, &platform.tier_defaults, &platform.providers);
    settings
}

/// 将平台下发的档位默认（tierDefaults）补齐到运行时设置：用户已显式配置的
/// 档位保持不变，仅补缺失项。JSON 按已知形状容错读取。
/// 联网搜索在目录里有 DeepSeek 时，未由用户写过的档位使用 DeepSeek 的第一个模型。
/// tierDefaults 条目只填 providerId+model；maxTokens/enableThinking/thinkingBudget
/// 从 providers 的模型级参数（model_configs，优先）或服务商级默认继承。
pub fn apply_platform_tier_defaults(
    settings: &mut ModelSettings,
    tier_defaults: &serde_json::Value,
    providers: &[ProviderConfig],
) {
    let Some(obj) = tier_defaults.as_object() else {
        return;
    };
    if let Some(agent_defaults) = obj.get("agentDefaultModels").and_then(|v| v.as_object()) {
        for (agent, ref_val) in agent_defaults {
            if settings.agent_default_models.contains_key(agent) {
                continue;
            }
            if let Some(r) = agent_ref_from_json(ref_val) {
                settings.agent_default_models.insert(agent.clone(), r);
            }
        }
    }
    // 官网下发的「按档位」定位链配置：
    //   computerPipelineLlm.byTier[mode] = { locate: {providerId, model, …}, … }
    // 与顶层全局槽位同一套嵌套 ref 形状（管理端写的就是这个）。逐字段补齐 ——
    // 用户已写过的字段不动，这样平台只配「专家档的定位模型」时，另外两槽和
    // 别的档位保持原样。
    if let Some(tiers) = obj
        .get("computerPipelineLlm")
        .and_then(|v| v.as_object())
        .and_then(|p| p.get("byTier"))
        .and_then(|v| v.as_object())
    {
        for (mode, val) in tiers {
            let Some(fields) = val.as_object() else {
                continue;
            };
            let slot = settings
                .computer_pipeline_llm
                .by_tier
                .entry(mode.trim().to_string())
                .or_default();
            fill_tier_slot(
                fields.get("locate"),
                &mut slot.locate,
                &mut slot.locate_provider_id,
                &mut slot.locate_thinking_intensity,
            );
            fill_tier_slot(
                fields.get("locateVerify"),
                &mut slot.locate_verify,
                &mut slot.locate_verify_provider_id,
                &mut slot.locate_verify_thinking_intensity,
            );
            fill_tier_slot(
                fields.get("verify"),
                &mut slot.verify,
                &mut slot.verify_provider_id,
                &mut slot.verify_thinking_intensity,
            );
        }
    }

    for (key, target) in [("agentModeLlm", &mut settings.agent_mode_llm)] {
        let Some(outer) = obj.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        for (outer_key, inner) in outer {
            let inner_map = target.entry(outer_key.clone()).or_default();
            let Some(inner_obj) = inner.as_object() else {
                continue;
            };
            for (mode, cfg_val) in inner_obj {
                if inner_map.contains_key(mode) {
                    continue;
                }
                if let Some(cfg) = tier_cfg_from_json(cfg_val, providers) {
                    inner_map.insert(mode.clone(), cfg);
                }
            }
        }
    }
    // 媒体理解：类型 → 单模型（无档位）。平台只补用户没配的类型。
    if let Some(media) = obj.get("mediaUnderstanding").and_then(|v| v.as_object()) {
        for (kind, cfg_val) in media {
            if settings.media_understanding.contains_key(kind) {
                continue;
            }
            if let Some(cfg) = tier_cfg_from_json(cfg_val, providers) {
                settings.media_understanding.insert(kind.clone(), cfg);
            }
        }
    }
    // 联网搜索：单模型（无档位），和媒体理解同一口径。
    if settings.web_search_llm.model.trim().is_empty() {
        if let Some(cfg) = obj
            .get("webSearchLlm")
            .and_then(|v| tier_cfg_from_json(v, providers))
        {
            settings.web_search_llm = cfg;
        }
    }
    if let Some(pipeline) = obj.get("computerPipelineLlm").and_then(|v| v.as_object()) {
        for (phase, cfg_val) in pipeline {
            let pid = cfg_val
                .get("providerId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let model = cfg_val
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            // 平台条目可带思考强度；只在用户仍是内置默认时补，避免覆盖用户选择。
            let intensity = cfg_val
                .get("thinkingIntensity")
                .and_then(|v| v.as_str())
                .and_then(crate::thinking_strategy::ThinkingIntensity::parse)
                .map(|i| i.as_str().to_string());
            let p = &mut settings.computer_pipeline_llm;
            match phase.as_str() {
                "decision" => {
                    if !pid.is_empty() && !model.is_empty() && p.decision.trim().is_empty() {
                        p.decision = model.into();
                        p.decision_provider_id = pid.into();
                    }
                }
                "position" => {
                    if !pid.is_empty() && !model.is_empty() && p.position.trim().is_empty() {
                        p.position = model.into();
                        p.position_provider_id = pid.into();
                    }
                    if let Some(i) = intensity {
                        if p.position_thinking_intensity.as_deref()
                            == Some(PIPELINE_THINKING_INTENSITY_POSITION)
                        {
                            p.position_thinking_intensity = Some(i);
                        }
                    }
                }
                "verify" => {
                    if !pid.is_empty() && !model.is_empty() && p.verify.trim().is_empty() {
                        p.verify = model.into();
                        p.verify_provider_id = pid.into();
                    }
                    if let Some(i) = intensity {
                        if p.verify_thinking_intensity.as_deref()
                            == Some(PIPELINE_THINKING_INTENSITY_VERIFY)
                        {
                            p.verify_thinking_intensity = Some(i);
                        }
                    }
                }
                "locate" => {
                    if !pid.is_empty() && !model.is_empty() && p.locate.trim().is_empty() {
                        p.locate = model.into();
                        p.locate_provider_id = pid.into();
                    }
                    // 定位模型可留空跟随主模型；思考强度独立生效。
                    if let Some(i) = intensity {
                        if p.locate_thinking_intensity.as_deref()
                            == Some(PIPELINE_THINKING_INTENSITY_LOCATE)
                        {
                            p.locate_thinking_intensity = Some(i);
                        }
                    }
                }
                "locateVerify" => {
                    if !pid.is_empty() && !model.is_empty() && p.locate_verify.trim().is_empty() {
                        p.locate_verify = model.into();
                        p.locate_verify_provider_id = pid.into();
                    }
                    // 留空 = 跟随定位；用户已设置的强度不被平台覆盖。
                    if let Some(i) = intensity {
                        if p.locate_verify_thinking_intensity.is_none() {
                            p.locate_verify_thinking_intensity = Some(i);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(media_gen) = obj.get("mediaGeneration").and_then(|v| v.as_object()) {
        let overrides = &mut settings.media_model_overrides;
        if overrides.image_generation.is_none() {
            if let Some(img) = media_gen.get("image").and_then(agent_ref_from_json) {
                overrides.image_generation = Some(img);
            }
        }
        if overrides.video_generation.is_none() {
            if let Some(vid) = media_gen.get("video").and_then(agent_ref_from_json) {
                overrides.video_generation = Some(vid);
            }
        }
    }
}

fn agent_ref_from_json(v: &serde_json::Value) -> Option<AgentModelRef> {
    let pid = v
        .get("providerId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let model = v.get("model").and_then(|v| v.as_str()).unwrap_or("").trim();
    if pid.is_empty() || model.is_empty() {
        None
    } else {
        Some(AgentModelRef::legacy(pid.to_string(), model.to_string()))
    }
}

/// 把平台下发的 `{providerId, model, thinkingIntensity}` 填进某个档位槽位。
///
/// 只填**空**的字段：用户（或更高优先级的来源）已经写过的值不动。
fn fill_tier_slot(
    v: Option<&serde_json::Value>,
    model: &mut String,
    provider: &mut String,
    thinking: &mut Option<String>,
) {
    let Some(v) = v else { return };
    // model + provider 当**一对**处理：用户已经选了模型，就不再把平台的
    // provider 塞进来 —— 否则会出现「用户的模型 + 平台的 provider」这种
    // 跨服务商的错配。
    if model.trim().is_empty() {
        if let Some(r) = agent_ref_from_json(v) {
            *model = r.model;
            if provider.trim().is_empty() {
                *provider = r.provider_id;
            }
        }
    }
    if thinking.is_none() {
        if let Some(v) = v.get("thinkingIntensity") {
            // 与反序列化同一套归一：非法值落回 None（继承），不会把阶段静默关掉。
            *thinking = normalize_thinking_intensity(v);
        }
    }
}

/// 解析档位条目（providerId+model，可选 thinkingIntensity）；enableThinking/
/// thinkingBudget 从 providers 的模型级参数（model_configs，优先）或服务商级默认继承，
/// 缺省 true/None。档位自带思考强度时优先于模型级继承（平台下发档位口径）。
fn tier_cfg_from_json(
    v: &serde_json::Value,
    providers: &[ProviderConfig],
) -> Option<ComputerTierLlmConfig> {
    let ref_val = agent_ref_from_json(v)?;
    let mut enable_thinking: Option<bool> = None;
    let mut thinking_budget: Option<u32> = None;
    let mut reasoning_effort: Option<String> = None;
    let mut thinking_intensity: Option<String> = None;
    if let Some(raw) = v.get("thinkingIntensity").and_then(|x| x.as_str()) {
        thinking_intensity =
            crate::thinking_strategy::ThinkingIntensity::parse(raw).map(|level| level.as_str().to_string());
    }
    if let Some(p) = providers.iter().find(|p| p.id == ref_val.provider_id) {
        if let Some(m) = p.model_configs.get(&ref_val.model) {
            enable_thinking = m.enable_thinking.or(enable_thinking);
            thinking_budget = m.thinking_budget.or(thinking_budget);
            reasoning_effort = m.reasoning_effort.clone().or(reasoning_effort);
            // 档位下发的强度优先于模型级继承。
            thinking_intensity = thinking_intensity.or(m.thinking_intensity.clone());
        }
        enable_thinking = enable_thinking.or(p.enable_thinking);
        thinking_budget = thinking_budget.or(p.thinking_budget);
        reasoning_effort = reasoning_effort.or(p.reasoning_effort.clone());
        thinking_intensity = thinking_intensity.or(p.thinking_intensity.clone());
    }
    Some(ComputerTierLlmConfig {
        provider_id: ref_val.provider_id,
        model: ref_val.model,
            model_id: None,
        enable_thinking: enable_thinking.unwrap_or(true),
        thinking_budget,
        reasoning_effort,
        thinking_intensity,
    })
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDef {
    pub id: String,
    pub name: String,
    /// 面向用户的展示名（`SKILL.md` 的 `display_name` 或平台目录中文名）。
    /// 缺省时 UI 回退到 `name`。
    #[serde(
        default,
        rename = "displayName",
        skip_serializing_if = "String::is_empty"
    )]
    pub display_name: String,
    pub description: String,
    pub tags: Vec<String>,
    /// 技能分类（`SKILL.md` 的 `category` / `categories`，或控制面目录下发）。
    /// 值保持原文（如 `productivity`、`工具>信息查询`），规范化交给前端。
    #[serde(
        default,
        rename = "categories",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub categories: Vec<String>,
    #[serde(
        default,
        rename = "systemPrompt",
        skip_serializing_if = "String::is_empty"
    )]
    pub system_prompt: String,
    #[serde(rename = "toolNames")]
    pub tool_names: Vec<String>,
    pub scenario: String,
    pub builtin: bool,
    /// Legacy field; catalog load no longer indexes skill-tree files (use `skill_read`).
    #[serde(
        default,
        rename = "resourceFiles",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub resource_files: Vec<String>,
    #[serde(default)]
    pub source: Option<String>,
    /// `system` (bundled), `user` (`~/.pointer/skills`), or `external` (`~/.agents/skills`).
    #[serde(default = "default_skill_provenance", rename = "provenance")]
    pub provenance: String,
    /// Whether the skill is user-managed (not pinned system copy).
    #[serde(default = "default_skill_mutable", rename = "mutable")]
    pub mutable: bool,
    /// Plugin provenance: set when the skill is provided by a plugin (P1).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "pluginId")]
    pub plugin_id: Option<String>,
    /// 企业策略 `default_on`：没被员工显式关掉时，默认进入各 agent 的启用列表。
    #[serde(default, rename = "defaultEnabled")]
    pub default_enabled: bool,
    /// 技能声明 `disable-model-invocation`：为 true 时不进模型可见技能列表
    /// （用户仍可显式 `skill_read` 读取）。
    #[serde(default, rename = "disableModelInvocation")]
    pub disable_model_invocation: bool,
    /// 技能声明 `user-invocable`（默认 true）：为 false 时不进“可调用”提示，
    /// 但注册表仍保留条目供显式读取。
    #[serde(default = "default_skill_user_invocable", rename = "userInvocable")]
    pub user_invocable: bool,
    /// 技能声明 `requires.env`：运行该技能所需的环境变量名。
    #[serde(
        default,
        rename = "requiresEnv",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub requires_env: Vec<String>,
    /// 技能声明 `primaryEnv`：主凭证对应的环境变量名。
    #[serde(
        default,
        rename = "primaryEnv",
        skip_serializing_if = "Option::is_none"
    )]
    pub primary_env: Option<String>,
    /// 技能包内头像的本地绝对路径（`avatars/*` 图片或 `assets/avatar.png`）。
    /// 没有头像文件时缺省；UI 在桌面端直接转 asset URL，Web 走 `/api/skills/:id/avatar`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

fn default_skill_user_invocable() -> bool {
    true
}

impl Default for SkillDef {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            display_name: String::new(),
            description: String::new(),
            tags: Vec::new(),
            categories: Vec::new(),
            system_prompt: String::new(),
            tool_names: Vec::new(),
            scenario: String::new(),
            builtin: false,
            resource_files: Vec::new(),
            source: None,
            provenance: default_skill_provenance(),
            mutable: default_skill_mutable(),
            plugin_id: None,
            default_enabled: false,
            disable_model_invocation: false,
            user_invocable: true,
            requires_env: Vec::new(),
            primary_env: None,
            avatar: None,
        }
    }
}

fn default_skill_provenance() -> String {
    "user".to_string()
}

fn default_skill_mutable() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillImportResult {
    pub imported: Vec<SkillDef>,
    pub skipped: Vec<String>,
}

/// 技能详情正文（设置页详情弹窗用）：`SKILL.md` 正文 + 清单路径。
///
/// 已安装技能走注册表读源目录；未安装但本地缓存里有企业包时读缓存。
/// 两者都没有时 `body` 为空串、`path` 为 `None`（不报错，UI 显示空态）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillDetailContent {
    pub body: String,
    pub path: Option<String>,
}

/// Tool identity exposed to the UI / API. Human-readable docs and argument shapes live in markdown
/// (`tools/prompts/*.md`, `agents/coder/prompts/*.md`, `agents/computer/tools/prompts/*.md`). Native OpenAI `tools` payloads use
/// empty `parameters` objects; the wire format carries real argument structure in JSON (legacy XML path may still exist).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
}

#[cfg(test)]
mod qwen_explicit_cache_tests {
    use super::*;

    #[test]
    fn enabled_for_default_qwen_provider() {
        let s = sample_settings();
        assert!(qwen_explicit_system_cache_enabled(&s));
    }

    #[test]
    fn disabled_for_deepseek_provider() {
        let mut s = ModelSettings {
            active_provider_id: "deepseek".into(),
            ..Default::default()
        };
        s.model = "deepseek-v4-flash".into();
        assert!(!qwen_explicit_system_cache_enabled(&s));
    }

    #[test]
    fn enabled_for_custom_dashscope_base_url() {
        let mut s = sample_settings();
        s.providers[0].id = "custom".into();
        s.providers[0].base_url = "https://dashscope.aliyuncs.com/compatible-mode/v1".into();
        s.model = "qwen-plus".into();
        assert!(qwen_explicit_system_cache_enabled(&s));
    }
}

#[cfg(test)]
mod model_capability_vision_tests {
    use super::*;

    #[test]
    fn capabilities_require_explicit_flags() {
        let s = sample_settings();
        let (vision, image, video) = model_capability_flags(&s, "qwen", "qwen3.5-plus");
        assert!(!vision);
        assert!(!image);
        assert!(!video);
        let (vision, image, video) = model_capability_flags(&s, "qwen", "wan2.7-image-pro");
        assert!(!vision);
        assert!(!image);
        assert!(!video);
        let (_, _, video) = model_capability_flags(&s, "qwen", "happyhorse-1.0-t2v");
        assert!(!video);
    }

    #[test]
    fn provider_id_alone_does_not_imply_vision() {
        let mut s = ModelSettings::default();
        s.providers.push(ProviderConfig {
            id: "qwen".into(),
            name: "not dashscope".into(),
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            models: vec!["gpt-4o".into()],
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
        });
        let (vision, _, _) = model_capability_flags(&s, "qwen", "gpt-4o");
        assert!(!vision);
    }

    #[test]
    fn explicit_catalog_flags_are_honored() {
        let mut s = sample_settings();
        let qwen = s.providers.iter_mut().find(|p| p.id == "qwen").unwrap();
        qwen.models.push("wan2.7-image-pro".into());
        qwen.model_configs.insert(
            "qwen3.5-plus".into(),
            ModelRuntimeOverrides {
                supports_vision: Some(true),
                ..Default::default()
            },
        );
        qwen.model_configs.insert(
            "wan2.7-image-pro".into(),
            ModelRuntimeOverrides {
                can_generate_image: Some(true),
                ..Default::default()
            },
        );
        let (vision, image, video) = model_capability_flags(&s, "qwen", "qwen3.5-plus");
        assert!(vision);
        assert!(!image);
        assert!(!video);
        let (vision, image, video) = model_capability_flags(&s, "qwen", "wan2.7-image-pro");
        assert!(!vision);
        assert!(image);
        assert!(!video);
    }

    #[test]
    fn deepseek_api_models_do_not_support_vision() {
        let mut s = sample_settings();
        ensure_provider_model_capability_defaults(&mut s);
        let (vision, _, _) = model_capability_flags(&s, "deepseek", "deepseek-v4-flash");
        assert!(!vision);
        let (vision, _, _) = model_capability_flags(&s, "deepseek", "deepseek-v4-pro");
        assert!(!vision);
    }

    #[test]
    fn audio_transcription_uses_explicit_flag_only() {
        let mut s = sample_settings();
        assert!(!crate::media::model_supports_audio_transcription(
            &s,
            "qwen",
            "qwen3-asr-flash"
        ));
        let qwen = s.providers.iter_mut().find(|p| p.id == "qwen").unwrap();
        qwen.models.push("qwen3-asr-flash".into());
        qwen.model_configs.insert(
            "qwen3-asr-flash".into(),
            ModelRuntimeOverrides {
                supports_audio: Some(true),
                ..Default::default()
            },
        );
        assert!(crate::media::model_supports_audio_transcription(
            &s,
            "qwen",
            "qwen3-asr-flash"
        ));
        assert!(!crate::media::model_supports_audio_transcription(
            &s,
            "qwen",
            "qwen3.5-plus"
        ));
    }

    #[test]
    fn ensure_provider_does_not_overwrite_capability_flags() {
        let mut s = sample_settings();
        {
            let ds = s.providers.iter_mut().find(|p| p.id == "deepseek").unwrap();
            ds.model_configs.insert(
                "deepseek-v4-flash".into(),
                ModelRuntimeOverrides {
                    supports_vision: Some(true),
                    ..Default::default()
                },
            );
        }
        ensure_provider_model_capability_defaults(&mut s);
        let ds = s.providers.iter().find(|p| p.id == "deepseek").unwrap();
        let entry = ds.model_configs.get("deepseek-v4-flash").unwrap();
        assert_eq!(entry.supports_vision, Some(true));
    }

    /// 测试夹具：只关心 id / source / 模型清单的最小服务商。
    fn provider_with(id: &str, source: &str, models: &[&str]) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: id.into(),
            base_url: "https://example.invalid/v1".into(),
            api_key: String::new(),
            models: models.iter().map(|m| m.to_string()).collect(),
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
            source: Some(source.into()),
        }
    }

    fn set_caps(s: &mut ModelSettings, provider_id: &str, model: &str, caps: ModelRuntimeOverrides) {
        let p = s
            .providers
            .iter_mut()
            .find(|p| p.id == provider_id)
            .expect("provider");
        if !p.models.iter().any(|m| m == model) {
            p.models.push(model.to_string());
        }
        p.model_configs.insert(model.to_string(), caps);
    }

    /// 1. 同名模型挂在不同服务商下（一个 platform、一个 user）能力各自独立，
    ///    谁也不遮蔽谁。
    #[test]
    fn same_model_name_across_providers_keeps_capabilities_independent() {
        let mut s = sample_settings();
        s.providers
            .push(provider_with("my-openai", "user", &["shared-model"]));
        set_caps(
            &mut s,
            "qwen",
            "shared-model",
            ModelRuntimeOverrides {
                supports_vision: Some(true),
                ..Default::default()
            },
        );

        assert_eq!(
            model_capability_flags(&s, "qwen", "shared-model"),
            (true, false, false),
            "platform 侧声明的能力必须只在它自己名下生效"
        );
        assert_eq!(
            model_capability_flags(&s, "my-openai", "shared-model"),
            (false, false, false),
            "user 侧同名模型不能蹭到 platform 侧的能力"
        );

        // 反过来：user 侧声明，platform 侧未声明
        set_caps(
            &mut s,
            "my-openai",
            "shared-model",
            ModelRuntimeOverrides {
                can_generate_image: Some(true),
                ..Default::default()
            },
        );
        assert_eq!(
            model_capability_flags(&s, "my-openai", "shared-model"),
            (false, true, false),
            "三元组是 (视觉, 图像生成, 视频生成)"
        );
        assert_eq!(
            model_capability_flags(&s, "qwen", "shared-model"),
            (true, false, false)
        );

        // id 也必须是两条：带上 provider 派生，不会撞成一个键
        assert_ne!(
            model_id_for(&s, "qwen", "shared-model"),
            model_id_for(&s, "my-openai", "shared-model")
        );
    }

    /// 2. 显式 `modelId` 优先；缺失时派生 id 稳定（同一 `(provider, name)`
    ///    多次调用结果一致，且是 32 位小写 hex）。
    #[test]
    fn explicit_model_id_wins_and_derived_id_is_stable() {
        let derived = derived_model_id("qwen", "qwen3.5-plus");
        assert_eq!(derived.len(), MODEL_ID_HEX_LEN);
        assert!(derived
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
        assert_eq!(derived, derived_model_id("qwen", "qwen3.5-plus"));
        assert_eq!(derived, derived_model_id(" qwen ", " qwen3.5-plus "));
        assert_ne!(derived, derived_model_id("deepseek", "qwen3.5-plus"));
        assert_ne!(derived, derived_model_id("qwen", "qwen3.7-flash"));

        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        assert_eq!(active_model_id(&s).as_deref(), Some(derived.as_str()));

        let explicit = "0123456789abcdef0123456789abcdef";
        set_caps(
            &mut s,
            "qwen",
            "qwen3.5-plus",
            ModelRuntimeOverrides {
                model_id: Some(explicit.into()),
                supports_vision: Some(true),
                ..Default::default()
            },
        );
        assert_eq!(active_model_id(&s).as_deref(), Some(explicit));
        // 显式 id 是索引键，按 (provider, name) 仍能查到同一条记录
        assert!(model_capability_flags(&s, "qwen", "qwen3.5-plus").0);
        let index = ModelIndex::from_settings(&s);
        let record = index.get(explicit).expect("explicit id in index");
        assert_eq!(record.provider_id, "qwen");
        assert_eq!(record.name, "qwen3.5-plus");
        assert!(record.capabilities.supports_vision);
    }

    /// 3. 查不到模型：按不支持处理，**不回落到 `providers.first()`**。
    #[test]
    fn unknown_model_is_unsupported_without_first_provider_fallback() {
        let mut s = sample_settings();
        set_caps(
            &mut s,
            "qwen",
            "qwen3.5-plus",
            ModelRuntimeOverrides {
                supports_vision: Some(true),
                ..Default::default()
            },
        );
        // 未知服务商：旧实现会回落到 providers.first()（qwen）从而误判为支持视觉
        assert_eq!(
            model_capability_flags(&s, "ghost-provider", "qwen3.5-plus"),
            (false, false, false)
        );
        // 已知服务商但模型没登记
        assert_eq!(
            model_capability_flags(&s, "qwen", "unlisted-model"),
            (false, false, false)
        );
        // 空 provider / 空 model 一律不支持
        assert_eq!(
            model_capability_flags(&s, "", "qwen3.5-plus"),
            (false, false, false)
        );
        assert_eq!(model_capability_flags(&s, "qwen", ""), (false, false, false));
        assert!(model_id_for(&s, "", "qwen3.5-plus").is_none());
    }
}

#[cfg(test)]
mod user_settings_defaults_tests {
    use super::*;

    /// 电脑操控「执行时收缩为状态条」默认关（设置 → 桌面自动化 → 电脑行为）；
    /// 显式存过 `true` 的账号仍保持开。
    #[test]
    fn computer_auto_compact_defaults_off() {
        let mut user = UserSettings::default();
        assert!(!user.computer_auto_compact);
        user.computer_auto_compact = true;
        let json = serde_json::to_value(&user).expect("serialize");
        let back: UserSettings = serde_json::from_value(json).expect("deserialize");
        assert!(back.computer_auto_compact);
    }

    #[test]
    fn strips_platform_source_providers_keeps_tier_maps() {
        // source=platform 的服务商条目应清理；source=user（含同 id 的 fork）和档位映射保留。
        let mut user = UserSettings::default();
        user.providers.push(ProviderConfig {
            id: "new-platform-llm".into(),
            name: "平台新服务".into(),
            base_url: "https://platform.example/v1".into(),
            api_key: String::new(),
            models: vec!["qwen3.5-plus".into()],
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
            source: Some("platform".into()),
        });
        user.providers.push(ProviderConfig {
            id: "qwen".into(),
            name: "千问 fork".into(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            api_key: String::new(),
            models: vec!["qwen3.5-plus".into()],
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
        });
        user.providers.push(ProviderConfig {
            id: "custom-llm".into(),
            name: "Custom".into(),
            base_url: "https://custom.example/v1".into(),
            api_key: String::new(),
            models: vec!["custom-model".into()],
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
        });
        user.agent_default_models.insert(
            "general".into(),
            AgentModelRef { provider_id: "deepseek".into(), model: "deepseek-v4-flash".into(), model_id: None },
        );
        user.agent_default_models.insert(
            "coder".into(),
            AgentModelRef { provider_id: "custom-llm".into(), model: "custom-model".into(), model_id: None },
        );
        user.agent_mode_llm.insert(
            "general".into(),
            [(
                "fast".into(),
                ComputerTierLlmConfig {
                    provider_id: "qwen".into(),
                    model: "qwen3.7-flash".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: None,
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );

        ensure_user_settings_defaults(&mut user);

        assert!(
            user.providers
                .iter()
                .all(|p| p.source.as_deref() != Some("platform")),
            "source=platform provider records must be stripped"
        );
        assert!(
            !user.providers.iter().any(|p| p.id == "new-platform-llm"),
            "directory-owned provider must not remain in user layer"
        );
        assert!(
            user.providers
                .iter()
                .any(|p| p.id == "qwen" && p.source.as_deref() == Some("user")),
            "user fork must be kept even when id matches a platform vendor"
        );
        assert!(
            user.providers.iter().any(|p| p.id == "custom-llm"),
            "custom provider should be preserved"
        );
        // 服务商条目清理；指向平台 id 的档位/默认是用户覆盖，要保留。
        assert_eq!(
            user.agent_default_models
                .get("general")
                .map(|r| r.model.as_str()),
            Some("deepseek-v4-flash")
        );
        assert_eq!(
            user.agent_default_models
                .get("coder")
                .map(|r| r.model.as_str()),
            Some("custom-model")
        );
        let general = user
            .agent_mode_llm
            .get("general")
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            general.get("fast").map(|c| c.model.as_str()),
            Some("qwen3.7-flash")
        );
    }

    #[test]
    fn preserves_user_customizations() {
        let mut user = UserSettings::default();
        // User-added custom provider must survive.
        user.providers.push(ProviderConfig {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            api_key: String::new(),
            models: vec!["openai/gpt-5.4-nano".into()],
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
        });
        // User-chosen agent default for `coder` must survive backfill.
        user.agent_default_models.insert(
            "coder".into(),
            AgentModelRef { provider_id: "openrouter".into(), model: "openai/gpt-5.4-nano".into(), model_id: None },
        );

        ensure_user_settings_defaults(&mut user);

        assert!(
            user.providers.iter().any(|p| p.id == "openrouter"),
            "custom provider should be preserved"
        );
        assert_eq!(
            user.agent_default_models
                .get("coder")
                .map(|r| r.model.as_str()),
            Some("openai/gpt-5.4-nano"),
            "user agent default for coder should not be overwritten"
        );
        // No platform defaults are backfilled anymore.
        assert!(user.agent_default_models.is_empty() || user.agent_default_models.len() == 1);
    }

    #[test]
    fn idempotent_when_defaults_already_present() {
        let mut user = UserSettings::default();
        let before = user.clone();
        ensure_user_settings_defaults(&mut user);
        assert_eq!(user.providers.len(), before.providers.len());
        assert_eq!(
            user.agent_default_models.len(),
            before.agent_default_models.len()
        );
    }

    #[test]
    fn strips_session_placeholder_model_configs() {
        let mut user = UserSettings::default();
        // Legacy debug-session pollution: per-mode maps + pipeline all session-*.
        user.agent_mode_llm.insert(
            "general".into(),
            [(
                "standard".into(),
                ComputerTierLlmConfig {
                    provider_id: "session-provider".into(),
                    model: "session-worker".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: Some(2048),
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );
        user.media_understanding.insert(
            "image".into(),
            ComputerTierLlmConfig {
                provider_id: "session-provider".into(),
                model: "session-worker".into(),
            model_id: None,
                enable_thinking: true,
                thinking_budget: Some(2048),
                reasoning_effort: None,
                thinking_intensity: None,
            },
        );
        user.computer_pipeline_llm = ComputerPipelineLlmSettings {
            decision: "session-worker".into(),
            position: "session-worker".into(),
            verify: "session-worker".into(),
            decision_model_id: None,
            position_model_id: None,
            verify_model_id: None,
            decision_provider_id: "session-provider".into(),
            position_provider_id: "session-provider".into(),
            verify_provider_id: "session-provider".into(),
            position_thinking_intensity: Some("medium".into()),
            verify_thinking_intensity: Some("off".into()),
            locate: String::new(),
            locate_provider_id: String::new(),
            locate_model_id: None,
            locate_thinking_intensity: Some("off".into()),
            locate_verify: String::new(),
            locate_verify_provider_id: String::new(),
            locate_verify_model_id: None,
            locate_verify_thinking_intensity: None,
            by_tier: std::collections::BTreeMap::new(),
        };

        ensure_user_settings_defaults(&mut user);

        assert!(
            user.agent_mode_llm
                .get("general")
                .map(|m| m.is_empty())
                .unwrap_or(true),
            "agent_mode_llm session placeholder should be removed"
        );
        assert!(
            !user.media_understanding.contains_key("image"),
            "media_understanding session placeholder should be removed"
        );
        assert_ne!(user.computer_pipeline_llm.decision, "session-worker");
        assert_ne!(
            user.computer_pipeline_llm.position_provider_id,
            "session-provider"
        );
    }

    #[test]
    fn keeps_user_customized_mode_models_not_session_placeholders() {
        // 用户主动改过档位模型（合法值），清理 session 占位时不能误删。
        let mut user = UserSettings::default();
        user.agent_mode_llm.insert(
            "general".into(),
            [
                (
                    "fast".into(),
                    ComputerTierLlmConfig {
                        provider_id: "openrouter".into(),
                        model: "inclusionai/ling-3.0-flash".into(),
            model_id: None,
                        enable_thinking: true,
                        thinking_budget: Some(2048),
                        reasoning_effort: None,
                        thinking_intensity: None,
                    },
                ),
                (
                    "standard".into(),
                    ComputerTierLlmConfig {
                        provider_id: "session-provider".into(),
                        model: "session-worker".into(),
            model_id: None,
                        enable_thinking: true,
                        thinking_budget: Some(2048),
                        reasoning_effort: None,
                        thinking_intensity: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
        );
        user.media_understanding.insert(
            "video".into(),
            ComputerTierLlmConfig {
                provider_id: "qwen".into(),
                model: "qwen3.6-plus".into(),
            model_id: None,
                enable_thinking: true,
                thinking_budget: Some(8192),
                reasoning_effort: None,
                thinking_intensity: None,
            },
        );

        ensure_user_settings_defaults(&mut user);

        let general = user.agent_mode_llm.get("general").expect("general map");
        // 用户自定义 fast 保留
        assert_eq!(
            general
                .get("fast")
                .map(|c| (c.provider_id.as_str(), c.model.as_str())),
            Some(("openrouter", "inclusionai/ling-3.0-flash"))
        );
        // session 占位 standard 被删
        assert!(
            general.get("standard").is_none(),
            "session placeholder removed"
        );
        // media / computer 指向平台 provider（qwen）的用户覆盖必须保留
        assert_eq!(
            user.media_understanding
                .get("video")
                .map(|c| c.model.as_str()),
            Some("qwen3.6-plus")
        );
    }

    #[test]
    fn computer_mode_llm_is_not_locally_seeded() {
        assert!(!ModelSettings::default()
            .agent_mode_llm.contains_key("computer"));
        assert!(!UserSettings::default()
            .agent_mode_llm.contains_key("computer"));
        let mut user = UserSettings::default();
        user.agent_mode_llm.clear();
        ensure_user_settings_defaults(&mut user);
        assert!(!user.agent_mode_llm.contains_key("computer"));
    }

    #[test]
    fn ensure_user_settings_defaults_strips_legacy_computer_tiers() {
        let mut exact = UserSettings::default();
        exact
            .agent_mode_llm
            .insert("computer".into(), legacy_builtin_computer_mode_llm());
        ensure_user_settings_defaults(&mut exact);
        assert!(
            !exact.agent_mode_llm.contains_key("computer"),
            "untouched builtin triple is removed so platform tierDefaults can fill it"
        );

        let mut user = UserSettings::default();
        user.agent_mode_llm
            .insert("computer".into(), legacy_builtin_computer_mode_llm());
        user.agent_mode_llm
            .get_mut("computer")
            .unwrap()
            .get_mut("expert")
            .unwrap()
            .thinking_intensity = Some("high".into());
        user.agent_mode_llm.get_mut("computer").unwrap().insert(
            "custom".into(),
            ComputerTierLlmConfig {
                provider_id: "openrouter".into(),
                model: "inclusionai/ling-3.0-flash".into(),
            model_id: None,
                enable_thinking: true,
                thinking_budget: None,
                reasoning_effort: None,
                thinking_intensity: None,
            },
        );
        ensure_user_settings_defaults(&mut user);
        let computer = user
            .agent_mode_llm
            .get("computer")
            .expect("edited computer modes stay");
        assert!(computer.get("fast").is_none());
        assert!(computer.get("standard").is_none());
        assert_eq!(
            computer
                .get("expert")
                .and_then(|c| c.thinking_intensity.as_deref()),
            Some("high")
        );
        assert_eq!(
            computer.get("custom").map(|c| c.model.as_str()),
            Some("inclusionai/ling-3.0-flash")
        );
    }

    #[test]
    fn platform_tier_defaults_fill_empty_computer_like_other_agents() {
        let defaults = serde_json::json!({
            "agentModeLlm": {
                "computer": {
                    "fast": { "providerId": "qwen", "model": "qwen3.8-flash" },
                    "standard": { "providerId": "qwen", "model": "qwen3.8-max" }
                },
                "general": {
                    "fast": { "providerId": "deepseek", "model": "deepseek-flash" }
                }
            }
        });
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &defaults, &[]);
        assert_eq!(
            settings.agent_mode_llm["computer"]["fast"].model,
            "qwen3.8-flash"
        );
        assert_eq!(
            settings.agent_mode_llm["general"]["fast"].model,
            "deepseek-flash"
        );

        let mut chosen = ModelSettings::default();
        chosen.agent_mode_llm.insert(
            "computer".into(),
            [(
                "fast".into(),
                ComputerTierLlmConfig {
                    provider_id: "openrouter".into(),
                    model: "inclusionai/ling-3.0-flash".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: None,
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );
        apply_platform_tier_defaults(&mut chosen, &defaults, &[]);
        assert_eq!(
            chosen.agent_mode_llm["computer"]["fast"].model,
            "inclusionai/ling-3.0-flash"
        );
        assert_eq!(
            chosen.agent_mode_llm["computer"]["standard"].model,
            "qwen3.8-max"
        );
    }

    #[test]
    fn platform_tier_thinking_intensity_overrides_model_default() {
        let mut model_configs = HashMap::new();
        model_configs.insert(
            "qwen3.5-plus".to_string(),
            ModelRuntimeOverrides {
                thinking_intensity: Some("medium".into()),
                ..Default::default()
            },
        );
        let providers = vec![ProviderConfig {
            id: "qwen".into(),
            name: "千问".into(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            api_key: String::new(),
            models: vec!["qwen3.5-plus".into()],
            reasoning_in_messages: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            context_budget_tokens: None,
            model_configs,
            enable_thinking: None,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_protocol: None,
            thinking_intensity: Some("medium".into()),
            extra_body: None,
            source: Some("platform".into()),
        }];
        let defaults = serde_json::json!({
            "agentModeLlm": {
                "general": {
                    "fast": {
                        "providerId": "qwen",
                        "model": "qwen3.5-plus",
                        "thinkingIntensity": "max"
                    },
                    "standard": { "providerId": "qwen", "model": "qwen3.5-plus" }
                }
            }
        });
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &defaults, &providers);
        // 档位自带强度优先；未下发时仍从模型/服务商参数继承。
        assert_eq!(
            settings.agent_mode_llm["general"]["fast"]
                .thinking_intensity
                .as_deref(),
            Some("max")
        );
        assert_eq!(
            settings.agent_mode_llm["general"]["standard"]
                .thinking_intensity
                .as_deref(),
            Some("medium")
        );
    }

    #[test]
    fn platform_pipeline_reads_locate_and_thinking_intensity() {
        let defaults = serde_json::json!({
            "computerPipelineLlm": {
                "verify": {
                    "providerId": "qwen",
                    "model": "qwen3.7-flash",
                    "thinkingIntensity": "high"
                },
                "locate": {
                    "providerId": "",
                    "model": "",
                    "thinkingIntensity": "low"
                }
            }
        });
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &defaults, &[]);
        let p = &settings.computer_pipeline_llm;
        assert_eq!(p.verify, "qwen3.7-flash");
        assert_eq!(p.verify_provider_id, "qwen");
        assert_eq!(p.verify_thinking_intensity.as_deref(), Some("high"));
        // 定位模型留空 = 跟随主模型，思考强度仍独立生效。
        assert!(p.locate.is_empty());
        assert!(p.locate_provider_id.is_empty());
        assert_eq!(p.locate_thinking_intensity.as_deref(), Some("low"));
    }

    #[test]
    fn pipeline_thinking_reads_legacy_budget_numbers() {
        // Old JSON stored a budget. `0` was the user asking for 「off」, and the
        // old code honoured that only for locate — verify kept its default.
        let p: ComputerPipelineLlmSettings = serde_json::from_value(serde_json::json!({
            "positionThinkingBudget": 1024,
            "verifyThinkingBudget": 0,
            "locateThinkingBudget": 4096,
            "locateVerifyThinkingBudget": 8192
        }))
        .expect("legacy json");
        assert_eq!(p.position_thinking_intensity.as_deref(), Some("low"));
        assert_eq!(p.verify_thinking_intensity.as_deref(), Some("off"));
        assert_eq!(p.locate_thinking_intensity.as_deref(), Some("high"));
        assert_eq!(p.locate_verify_thinking_intensity.as_deref(), Some("max"));
    }

    #[test]
    fn pipeline_thinking_reads_new_rung_names() {
        let p: ComputerPipelineLlmSettings = serde_json::from_value(serde_json::json!({
            "verifyThinkingIntensity": "high",
            "locateVerifyThinkingIntensity": "off"
        }))
        .expect("new json");
        assert_eq!(p.verify_thinking_intensity.as_deref(), Some("high"));
        assert_eq!(p.locate_verify_thinking_intensity.as_deref(), Some("off"));
    }

    #[test]
    fn pipeline_thinking_defaults_are_off_for_verify_and_locate() {
        let p: ComputerPipelineLlmSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty json");
        assert_eq!(p.position_thinking_intensity.as_deref(), Some("medium"));
        // Verify runs on every action for a yes/no judgement; the old default of
        // 256 was 「low」 and cost a reasoning pass per step.
        assert_eq!(p.verify_thinking_intensity.as_deref(), Some("off"));
        assert_eq!(p.locate_thinking_intensity.as_deref(), Some("off"));
        // `None` still means 「follow the locator」.
        assert_eq!(p.locate_verify_thinking_intensity, None);
    }

    #[test]
    fn pipeline_thinking_serializes_as_rungs_not_numbers() {
        let p = ComputerPipelineLlmSettings::default();
        let json = serde_json::to_value(&p).expect("serialize");
        assert_eq!(json["verifyThinkingIntensity"], serde_json::json!("off"));
        assert_eq!(json["positionThinkingIntensity"], serde_json::json!("medium"));
        assert!(json.get("verifyThinkingBudget").is_none());
    }

    #[test]
    fn pipeline_thinking_ignores_unknown_rung() {
        // A typo falls back to 「inherit」 rather than silently disabling a phase.
        let p: ComputerPipelineLlmSettings =
            serde_json::from_value(serde_json::json!({ "verifyThinkingIntensity": "extreme" }))
                .expect("json");
        assert_eq!(p.verify_thinking_intensity, None);
    }

    #[test]
    fn platform_pipeline_reads_locate_verify() {
        let defaults = serde_json::json!({
            "computerPipelineLlm": {
                "locateVerify": {
                    "providerId": "qwen",
                    "model": "qwen3.5-plus",
                    "thinkingIntensity": "max"
                }
            }
        });
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &defaults, &[]);
        let p = &settings.computer_pipeline_llm;
        assert_eq!(p.locate_verify, "qwen3.5-plus");
        assert_eq!(p.locate_verify_provider_id, "qwen");
        assert_eq!(p.locate_verify_thinking_intensity.as_deref(), Some("max"));
    }

    #[test]
    fn platform_pipeline_keeps_user_locate_verify() {
        let defaults = serde_json::json!({
            "computerPipelineLlm": {
                "locateVerify": {
                    "providerId": "qwen",
                    "model": "platform-model",
                    "thinkingIntensity": "max"
                }
            }
        });
        let mut settings = ModelSettings::default();
        settings.computer_pipeline_llm.locate_verify = "user-model".into();
        settings.computer_pipeline_llm.locate_verify_thinking_intensity = Some("off".into());
        apply_platform_tier_defaults(&mut settings, &defaults, &[]);
        // 用户已配的模型/强度不被平台默认覆盖。
        assert_eq!(settings.computer_pipeline_llm.locate_verify, "user-model");
        assert_eq!(
            settings
                .computer_pipeline_llm
                .locate_verify_thinking_intensity
                .as_deref(),
            Some("off")
        );
    }

    #[test]
    fn platform_pipeline_thinking_keeps_user_budget() {
        let defaults = serde_json::json!({
            "computerPipelineLlm": {
                "verify": {
                    "providerId": "qwen",
                    "model": "qwen3.7-flash",
                    "thinkingIntensity": "max"
                },
                "locate": {
                    "providerId": "qwen",
                    "model": "qwen3.5-plus",
                    "thinkingIntensity": "max"
                }
            }
        });
        let mut settings = ModelSettings::default();
        settings.computer_pipeline_llm.verify_thinking_intensity = Some("low".into());
        settings.computer_pipeline_llm.locate_thinking_intensity = Some("medium".into());
        apply_platform_tier_defaults(&mut settings, &defaults, &[]);
        let p = &settings.computer_pipeline_llm;
        // 用户改过的强度不被平台默认覆盖；模型仍按缺失补齐。
        assert_eq!(p.verify_thinking_intensity.as_deref(), Some("low"));
        assert_eq!(p.locate_thinking_intensity.as_deref(), Some("medium"));
        assert_eq!(p.verify, "qwen3.7-flash");
        assert_eq!(p.locate, "qwen3.5-plus");
    }

    #[test]
    fn merges_platform_only_providers() {
        // OAuth / 登录目录注入的 provider 只进 platform 层；
        // merged 视图必须包含它（带 key），否则界面和运行时都不可用。
        let mut platform = PlatformSettings::default();
        platform.providers.push(ProviderConfig {
            id: "vllm-local".into(),
            name: "本地 vLLM".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            api_key: "sk-local".into(),
            models: vec!["qwen3.6-27b".into()],
            reasoning_in_messages: None,
            temperature: None,
            top_p: None,
            max_tokens: None,
            context_budget_tokens: None,
            model_configs: Default::default(),
            enable_thinking: None,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_protocol: None,
            thinking_intensity: None,
            extra_body: None,
            source: Some("platform".into()),
        });
        let mut user = UserSettings {
            active_provider_id: "vllm-local".into(),
            ..Default::default()
        };
        user.model = "qwen3.6-27b".into();

        let merged = merge_user_platform(&user, &platform);

        let vllm = merged
            .providers
            .iter()
            .find(|p| p.id == "vllm-local")
            .expect("server custom provider should appear in merged view");
        assert_eq!(vllm.api_key, "sk-local");
        assert_eq!(merged.active_provider_id, "vllm-local");
        assert!(
            merged.providers.iter().any(|p| !p.api_key.is_empty()),
            "merged has_key should be true"
        );
        // 本地不再内置平台服务商；platform-only provider 直接进入 merged 视图。
        assert_eq!(merged.providers.len(), 1);
        assert_eq!(merged.providers[0].id, "vllm-local");
    }

    /// 身份是 `(source, id)`：同名的用户服务商和平台服务商并存，互不吞掉。
    ///
    /// 旧实现按 id 去重，会把平台那条藏起来、把平台密钥注入用户条目，
    /// 界面于是把平台下发的服务商显示成「自定义服务」。
    #[test]
    fn platform_provider_coexists_with_same_id_user_provider() {
        let mut platform = PlatformSettings::default();
        platform
            .providers
            .push(sample_settings().providers.remove(0));
        platform.providers[0].api_key = "platform-qwen-key".into();
        let mut user = UserSettings::default();
        user.providers.push(sample_settings().providers.remove(0));
        let merged = merge_user_platform(&user, &platform);
        assert_eq!(
            merged.providers.len(),
            2,
            "同名但 source 不同，应并存两条"
        );
        let user_entry = merged
            .providers
            .iter()
            .find(|p| p.source.as_deref() == Some("user"))
            .expect("user entry kept");
        assert_eq!(
            user_entry.api_key, "",
            "平台密钥不注入用户条目——否则用户条目会看起来像平台服务商"
        );
        let platform_entry = merged
            .providers
            .iter()
            .find(|p| p.source.as_deref() == Some("platform"))
            .expect("platform entry appended");
        assert_eq!(platform_entry.api_key, "platform-qwen-key");
    }

    /// 平台密钥落盘的副本不展示：否则界面同时出现两条同名服务商。
    #[test]
    fn stale_copy_of_platform_provider_is_hidden() {
        let mut platform = PlatformSettings::default();
        let mut tpl = sample_settings().providers.remove(0);
        tpl.api_key = "platform-key".into();
        platform.providers.push(tpl.clone());

        // 副本：id / 地址 / 模型 / 密钥全同
        let mut user = UserSettings::default();
        user.providers.push(tpl.clone());

        let merged = merge_user_platform(&user, &platform);
        assert_eq!(merged.providers.len(), 1, "副本被抑制，只剩平台那条");
        assert_eq!(merged.providers[0].source.as_deref(), Some("platform"));

        // 用户换成自己的密钥 → 是真 fork，必须保留
        let mut forked = tpl.clone();
        forked.api_key = "my-own-key".into();
        let mut user2 = UserSettings::default();
        user2.providers.push(forked);
        let merged2 = merge_user_platform(&user2, &platform);
        assert_eq!(merged2.providers.len(), 2, "换了自己的密钥就不是副本");
    }

    /// 运行时按 id 取服务商时，同 id 多条要挑能用的那条。
    #[test]
    fn find_provider_by_id_prefers_usable_entry() {
        let mut providers = sample_settings().providers;
        let platform_entry = providers.remove(0);
        let mut user_entry = platform_entry.clone();
        user_entry.source = Some("user".into());
        user_entry.api_key = String::new();
        let mut platform_entry = platform_entry;
        platform_entry.source = Some("platform".into());
        platform_entry.api_key = "platform-key".into();
        let list = vec![user_entry, platform_entry];

        let picked = crate::platform_config::find_provider_by_id(&list, "qwen").expect("found");
        assert_eq!(picked.source.as_deref(), Some("platform"));
        assert_eq!(picked.api_key, "platform-key");

        // 用户自己填了密钥 → 用户那条优先（显式选择）
        let mut list2 = list.clone();
        list2[0].api_key = "my-own-key".into();
        let picked = crate::platform_config::find_provider_by_id(&list2, "qwen").expect("found");
        assert_eq!(picked.api_key, "my-own-key");
    }
}

#[cfg(test)]
mod effective_web_search_model_tests {
    use super::*;

    fn single(provider: &str, model: &str) -> ComputerTierLlmConfig {
        ComputerTierLlmConfig {
            provider_id: provider.into(),
            model: model.into(),
            model_id: None,
            enable_thinking: true,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_intensity: None,
        }
    }

    /// 联网搜索只有一个模型：配了就一定用它，legacy 字符串不能盖过它。
    #[test]
    fn single_model_beats_legacy_web_search_model_string() {
        let mut settings = ModelSettings {
            web_search_model: "legacy-model".into(),
            ..Default::default()
        };
        settings.web_search_llm = single("qwen", "qwen3-max-2026-01-23");
        assert_eq!(
            effective_web_search_model(&settings, None),
            "qwen3-max-2026-01-23"
        );
    }

    #[test]
    fn empty_single_model_falls_back_to_legacy_string() {
        let settings = ModelSettings {
            web_search_model: "from-legacy".into(),
            ..Default::default()
        };
        assert_eq!(effective_web_search_model(&settings, None), "from-legacy");
    }

    /// 没配也没 legacy 时走目录里的 DashScope 模型，不能返回空串。
    #[test]
    fn unset_everything_falls_back_to_catalog() {
        let settings = ModelSettings::default();
        assert!(!effective_web_search_model(&settings, None).is_empty());
    }

    /// 档位已经是历史概念：agentModeLlm 里的 web_search 不再影响结果。
    #[test]
    fn tier_map_no_longer_affects_the_model() {
        let mut settings = ModelSettings {
            web_search_llm: single("qwen", "qwen3.7-flash"),
            ..Default::default()
        };
        let mut tiers = std::collections::HashMap::new();
        tiers.insert("expert".into(), single("qwen", "should-be-ignored"));
        settings
            .agent_mode_llm
            .insert(WEB_SEARCH_SCENE_ID.into(), tiers);
        assert_eq!(effective_web_search_model(&settings, None), "qwen3.7-flash");
    }
}

#[cfg(test)]
mod effective_reasoning_tests {
    use super::*;

    #[test]
    fn effective_reasoning_defaults_false() {
        let s = ModelSettings::default();
        assert!(!effective_reasoning_in_messages(&s));
    }

    #[test]
    fn effective_reasoning_provider_off() {
        let mut s = sample_settings();
        s.providers[0].reasoning_in_messages = Some(false);
        assert!(!effective_reasoning_in_messages(&s));
    }

    #[test]
    fn effective_reasoning_model_overrides_provider() {
        let mut s = sample_settings();
        let m = s.providers[0].models[0].clone();
        s.model = m.clone();
        s.providers[0].reasoning_in_messages = Some(false);
        s.providers[0].model_configs.insert(
            m,
            ModelRuntimeOverrides {
                reasoning_in_messages: Some(true),
                ..Default::default()
            },
        );
        assert!(effective_reasoning_in_messages(&s));
    }
}

#[cfg(test)]
mod effective_generation_tests {
    use super::*;

    #[test]
    fn effective_temperature_provider_default() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.temperature = 0.2;
        s.providers[0].temperature = Some(0.9);
        assert!((effective_temperature(&s) - 0.9).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_max_tokens_provider_default() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.max_tokens = 512;
        s.providers[0].max_tokens = Some(8192);
        assert_eq!(effective_max_tokens(&s), 8192);
    }

    #[test]
    fn default_output_budget_is_16384() {
        assert_eq!(DEFAULT_MODEL_MAX_TOKENS, 16_384);
        assert_eq!(default_model_max_tokens(), DEFAULT_MODEL_MAX_TOKENS);
        assert_eq!(
            ModelSettings::default().max_tokens,
            DEFAULT_MODEL_MAX_TOKENS
        );
    }

    /// The CLI seeds `user_settings.json` without `maxTokens`; the serde default
    /// is what reaches the provider as the output budget.
    #[test]
    fn user_settings_missing_max_tokens_uses_the_default_budget() {
        let s: UserSettings =
            serde_json::from_str("{}").expect("empty user settings should deserialize");
        assert_eq!(s.max_tokens, DEFAULT_MODEL_MAX_TOKENS);
    }

    #[test]
    fn declared_max_tokens_ignores_the_user_output_setting() {
        let mut s = sample_settings();
        s.providers[0].max_tokens = None;
        s.providers[0].model_configs.clear();
        s.max_tokens = 512;
        assert_eq!(declared_max_tokens(&s), None);
    }

    #[test]
    fn declared_max_tokens_reports_provider_and_model_caps() {
        let mut s = sample_settings();
        s.providers[0].max_tokens = Some(8192);
        assert_eq!(declared_max_tokens(&s), Some(8192));
        s.providers[0]
            .model_configs
            .entry(s.model.clone())
            .or_default()
            .max_tokens = Some(4096);
        assert_eq!(declared_max_tokens(&s), Some(4096));
    }

    #[test]
    fn effective_temperature_model_override() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.temperature = 0.2;
        s.providers[0].model_configs.insert(
            "qwen3.5-plus".into(),
            ModelRuntimeOverrides {
                temperature: Some(1.1),
                ..Default::default()
            },
        );
        assert!((effective_temperature(&s) - 1.1).abs() < f32::EPSILON);
    }

    #[test]
    fn json_number_max_2dp_kills_f32_artifacts() {
        let t = serde_json::to_string(&json_number_max_2dp(0.7)).unwrap();
        assert_eq!(t, "0.7");
        assert!(!t.contains("999"));
        assert_eq!(
            serde_json::to_string(&json_number_max_2dp(0.95)).unwrap(),
            "0.95"
        );
        assert_eq!(
            serde_json::to_string(&json_number_max_2dp(1.234)).unwrap(),
            "1.23"
        );
        assert_eq!(
            serde_json::to_string(&json_number_max_2dp(1.0)).unwrap(),
            "1"
        );
    }

    #[test]
    fn round_chat_sampling_numbers_on_wire_rewrites_root_keys() {
        let mut body = serde_json::json!({
            "temperature": 0.7f32,
            "top_p": 0.95f32,
            "model": "qwen-plus"
        });
        round_chat_sampling_numbers_on_wire(&mut body);
        assert_eq!(
            serde_json::to_string(body.get("temperature").unwrap()).unwrap(),
            "0.7"
        );
        assert_eq!(
            serde_json::to_string(body.get("top_p").unwrap()).unwrap(),
            "0.95"
        );
    }

    #[test]
    fn effective_top_p_defaults_to_0_95() {
        let s = sample_settings();
        assert!((effective_top_p(&s) - DEFAULT_MODEL_TOP_P).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_top_p_provider_then_model() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.providers[0].top_p = Some(0.8);
        assert!((effective_top_p(&s) - 0.8).abs() < f32::EPSILON);
        s.providers[0].model_configs.insert(
            "qwen3.5-plus".into(),
            ModelRuntimeOverrides {
                top_p: Some(0.5),
                ..Default::default()
            },
        );
        assert!((effective_top_p(&s) - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_max_tokens_model_override() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.max_tokens = 512;
        s.providers[0].model_configs.insert(
            "qwen3.5-plus".into(),
            ModelRuntimeOverrides {
                max_tokens: Some(4096),
                ..Default::default()
            },
        );
        assert_eq!(effective_max_tokens(&s), 4096);
    }

    #[test]
    fn effective_context_budget_tokens_provider_then_model() {
        let mut s = sample_settings();
        s.model = "qwen3.5-plus".into();
        s.context_budget_tokens = 32_768;
        s.providers[0].context_budget_tokens = Some(128_000);
        assert_eq!(effective_context_budget_tokens(&s), 128_000);
        s.providers[0].model_configs.insert(
            "qwen3.5-plus".into(),
            ModelRuntimeOverrides {
                context_budget_tokens: Some(64_000),
                ..Default::default()
            },
        );
        assert_eq!(effective_context_budget_tokens(&s), 64_000);
    }

    #[test]
    fn ensure_provider_generation_defaults_fills_context_budget() {
        let mut s = sample_settings();
        s.context_budget_tokens = 80_000;
        s.providers[0].context_budget_tokens = None;
        ensure_provider_generation_defaults(&mut s);
        assert_eq!(s.providers[0].context_budget_tokens.unwrap(), 80_000);
    }

    #[test]
    fn ensure_provider_generation_defaults_migrates_legacy_120kib() {
        let mut s = sample_settings();
        s.context_budget_tokens = 122_880;
        s.providers[0].context_budget_tokens = None;
        ensure_provider_generation_defaults(&mut s);
        assert_eq!(s.context_budget_tokens, 256 * 1024);
        assert_eq!(s.providers[0].context_budget_tokens, Some(256 * 1024));
        assert_eq!(effective_context_budget_tokens(&s), 256 * 1024);
    }

    #[test]
    fn migrate_legacy_context_budget_tokens_keeps_intentional_values() {
        assert_eq!(migrate_legacy_context_budget_tokens(122_880), 256 * 1024);
        assert_eq!(migrate_legacy_context_budget_tokens(102_400), 256 * 1024);
        assert_eq!(migrate_legacy_context_budget_tokens(100_000), 256 * 1024);
        assert_eq!(migrate_legacy_context_budget_tokens(120_000), 256 * 1024);
        assert_eq!(migrate_legacy_context_budget_tokens(128_000), 128_000);
        assert_eq!(migrate_legacy_context_budget_tokens(80_000), 80_000);
    }

    #[test]
    fn ensure_provider_generation_defaults_fills_provider_not_models() {
        let mut s = sample_settings();
        s.temperature = 0.55;
        s.max_tokens = 3000;
        s.providers[0].temperature = None;
        s.providers[0].max_tokens = None;
        ensure_provider_generation_defaults(&mut s);
        let p = &s.providers[0];
        assert!((p.temperature.unwrap() - 0.55).abs() < f32::EPSILON);
        assert_eq!(p.max_tokens.unwrap(), 3000);
        assert!(!p.model_configs.contains_key("qwen3.5-plus"));
    }
}

#[cfg(test)]
mod effective_extra_body_tests {
    use super::*;

    #[test]
    fn effective_extra_body_none_by_default() {
        let s = ModelSettings::default();
        assert!(effective_chat_extra_body(&s).is_none());
    }

    #[test]
    fn merge_provider_then_model() {
        let mut s = sample_settings();
        s.model = s.providers[0].models[0].clone();
        s.providers[0].enable_thinking = Some(true);
        s.providers[0].thinking_intensity = Some("low".into());
        let m = s.model.clone();
        s.providers[0].model_configs.insert(
            m,
            ModelRuntimeOverrides {
                thinking_intensity: Some("high".into()),
                ..Default::default()
            },
        );
        let v = effective_chat_extra_body(&s).expect("merged");
        let o = v.as_object().unwrap();
        assert_eq!(o.get("enable_thinking"), Some(&Value::Bool(true)));
        // 档位语义（c6e7d099「执行只认档位」）：model 档位覆盖 provider 档位，
        // budget 由档位派生（high → 4096），不再透传精确 budget。
        assert_eq!(o.get("thinking_budget"), Some(&Value::Number(4096.into())));
    }

    #[test]
    fn qwen38_and_later_emit_reasoning_effort_on_wire() {
        for model in ["qwen3.8-flash", "qwen4-35b-a3b"] {
            let mut s = sample_settings();
            s.model = model.into();
            s.providers[0].thinking_intensity = Some("high".into());
            let v = effective_chat_extra_body(&s).expect("effort");
            assert_eq!(
                v.get("reasoning_effort"),
                Some(&Value::String("high".into())),
                "{model}"
            );
            assert!(v.get("thinking_budget").is_none(), "{model}");
            assert_eq!(
                v.get("enable_thinking"),
                Some(&Value::Bool(true)),
                "{model}"
            );
            let body = serde_json::json!({"model": model, "extra_body": v});
            let wire = flatten_chat_extra_body_on_wire(body, &s);
            assert_eq!(
                wire.get("reasoning_effort"),
                Some(&Value::String("high".into())),
                "{model}"
            );
            assert!(wire.get("extra_body").is_none(), "{model}");
            assert!(wire.get("thinking_budget").is_none(), "{model}");
        }
    }

    #[test]
    fn deepseek_reasoning_effort_on_wire() {
        let mut s = sample_settings();
        s.active_provider_id = "deepseek".into();
        s.model = "deepseek-v4-flash".into();
        s.providers[1].reasoning_effort = Some("max".into());
        let v = effective_chat_extra_body(&s).expect("effort");
        assert_eq!(
            v.get("reasoning_effort"),
            Some(&Value::String("max".into()))
        );
        assert!(v.get("thinking").is_none());
        assert!(v.get("output_config").is_none());
    }

    #[test]
    fn deepseek_thinking_disabled_omits_effort() {
        let mut s = sample_settings();
        s.active_provider_id = "deepseek".into();
        s.model = "deepseek-v4-flash".into();
        s.providers[1].enable_thinking = Some(false);
        s.providers[1].reasoning_effort = Some("high".into());
        // 「关」必须显式下发：DeepSeek 默认就开思考，少发字段等于没关。
        let v = effective_chat_extra_body(&s).expect("disabled marker");
        assert_eq!(
            v.get("thinking"),
            Some(&serde_json::json!({"type": "disabled"}))
        );
        assert!(v.get("reasoning_effort").is_none());
    }

    #[test]
    fn apply_thinking_disabled_budget_forces_enable_false() {
        let mut s = sample_settings();
        s.model = s.providers[0].models[0].clone();
        s.providers[0].enable_thinking = Some(true);
        s.providers[0].thinking_budget = Some(2048);
        let mut extra = effective_chat_extra_body(&s);
        apply_thinking_disabled_to_extra_body(&s, &mut extra);
        let o = extra.as_ref().and_then(|v| v.as_object()).expect("obj");
        assert_eq!(o.get("enable_thinking"), Some(&Value::Bool(false)));
        assert!(o.get("thinking_budget").is_none());
    }

    #[test]
    fn apply_thinking_disabled_effort_sets_thinking_disabled() {
        let mut s = sample_settings();
        s.active_provider_id = "deepseek".into();
        s.model = "deepseek-v4-flash".into();
        s.providers[1].reasoning_effort = Some("max".into());
        let mut extra = effective_chat_extra_body(&s);
        assert_eq!(
            extra.as_ref().and_then(|v| v.get("reasoning_effort")),
            Some(&Value::String("max".into()))
        );
        apply_thinking_disabled_to_extra_body(&s, &mut extra);
        let o = extra.as_ref();
        assert!(o.and_then(|v| v.get("reasoning_effort")).is_none());
        assert_eq!(
            o.and_then(|v| v.get("thinking")),
            Some(&serde_json::json!({"type": "disabled"}))
        );
        assert!(!thinking_enabled_in_extra_body(o));
    }

    #[test]
    fn flatten_extra_body_to_root_for_deepseek() {
        let mut s = ModelSettings {
            active_provider_id: "deepseek".into(),
            ..Default::default()
        };
        s.model = "deepseek-v4-flash".into();
        assert!(chat_request_flattens_extra_body(&s));
        let body = serde_json::json!({
            "model": "deepseek-v4-flash",
            "extra_body": {"reasoning_effort": "high"}
        });
        let out = flatten_chat_extra_body_on_wire(body, &s);
        let o = out.as_object().unwrap();
        assert!(!o.contains_key("extra_body"));
        assert_eq!(
            o.get("reasoning_effort"),
            Some(&Value::String("high".into()))
        );
    }

    #[test]
    fn web_effective_settings_view_redacts_secrets_for_non_admin() {
        let mut platform = PlatformSettings::default();
        platform
            .providers
            .push(sample_settings().providers.remove(0));
        platform.providers[0].api_key = "sk-live-secret".into();
        platform.media_oss.access_key_secret = "oss-secret".into();
        let mut user = UserSettings {
            raw_content_view_enabled: true,
            ..Default::default()
        };
        user.debug_dump_llm_prompts = true;
        user.debug_menus_enabled = true;
        user.debug_save_computer_captures = true;
        user.terminal_env_overrides
            .insert("OPENAI_BASE_URL".into(), "http://localhost".into());
        let merged = merge_user_platform(&user, &platform);
        let view = EffectiveSettingsView {
            user,
            platform,
            merged,
            can_edit_platform: false,
            is_platform_admin: false,
            is_local_admin: false,
        };
        let json = serde_json::to_string(&WebEffectiveSettingsView(view)).unwrap();
        assert!(!json.contains("secret-auth"));
        assert!(!json.contains("sk-live-secret"));
        assert!(!json.contains("oss-secret"));
        // Admin-only debug switches: a non-admin GET omits them entirely, and the
        // matching PUT restores the stored values (350d20ed). Seeing them here
        // would mean the Web client can read debug state it cannot write.
        assert!(!json.contains("rawContentViewEnabled"), "{json}");
        assert!(!json.contains("debugDumpLlmPrompts"), "{json}");
        assert!(!json.contains("debugMenusEnabled"), "{json}");
        assert!(!json.contains("debugSaveComputerCaptures"), "{json}");
        assert!(!json.contains("terminalEnvOverrides"), "{json}");
        assert!(json.contains("\"apiKey\":\"****\""));
    }

    #[test]
    fn web_effective_settings_view_keeps_debug_fields_for_admin() {
        let mut platform = PlatformSettings::default();
        platform
            .providers
            .push(sample_settings().providers.remove(0));
        platform.providers[0].api_key = "sk-live-secret".into();
        let mut user = UserSettings {
            debug_menus_enabled: true,
            ..Default::default()
        };
        user.raw_content_view_enabled = true;
        user.agent_mode_llm = default_agent_mode_llm();
        let merged = merge_user_platform(&user, &platform);
        let view = EffectiveSettingsView {
            user,
            platform,
            merged,
            can_edit_platform: true,
            is_platform_admin: true,
            is_local_admin: false,
        };
        let json = serde_json::to_string(&WebEffectiveSettingsView(view)).unwrap();
        assert!(json.contains("debugMenusEnabled"));
        assert!(json.contains("rawContentViewEnabled"));
        assert!(json.contains("agentModeLlm"));
        assert!(!json.contains("sk-live-secret"));
        assert!(json.contains("\"apiKey\":\"****\""));
    }

    #[test]
    fn preserve_platform_debug_settings_in_model_keeps_server_values() {
        let mut user = UserSettings {
            raw_content_view_enabled: true,
            ..Default::default()
        };
        user.debug_menus_enabled = true;
        let mut incoming = ModelSettings {
            raw_content_view_enabled: false,
            ..Default::default()
        };
        incoming.debug_menus_enabled = false;
        preserve_platform_debug_settings_in_model(&mut incoming, &user);
        assert!(incoming.raw_content_view_enabled);
        assert!(incoming.debug_menus_enabled);
    }

    /// Regression: the delegation caps are user preferences, not debug state. The
    /// preserve helpers must not revert an incoming save (the reported bug: a value
    /// typed in the settings UI was silently replaced by the stored one).
    #[test]
    fn preserve_no_longer_reverts_the_delegation_caps() {
        let above_old_fixed_ceiling = MIN_CEILING_MAX_CHILDREN_PER_AGENT + 1;

        let mut user = UserSettings {
            max_sub_agent_spawn_depth: 2,
            ..Default::default()
        };
        user.max_children_per_agent = 8;

        let mut incoming_model = ModelSettings {
            max_sub_agent_spawn_depth: 4,
            ..Default::default()
        };
        incoming_model.max_children_per_agent = above_old_fixed_ceiling;
        preserve_platform_debug_settings_in_model(&mut incoming_model, &user);
        assert_eq!(incoming_model.max_sub_agent_spawn_depth, 4);
        assert_eq!(
            incoming_model.max_children_per_agent,
            above_old_fixed_ceiling
        );

        let mut incoming_user = UserSettings {
            max_sub_agent_spawn_depth: 4,
            ..Default::default()
        };
        incoming_user.max_children_per_agent = above_old_fixed_ceiling;
        preserve_platform_debug_settings_in_user(&mut incoming_user, &user);
        assert_eq!(incoming_user.max_sub_agent_spawn_depth, 4);
        assert_eq!(
            incoming_user.max_children_per_agent,
            above_old_fixed_ceiling
        );
    }

    /// Regression: non-admin Web GET must not strip the delegation caps, otherwise
    /// the settings UI falls back to the default and the PUT round-trip loses the
    /// user's value.
    #[test]
    fn non_admin_web_get_keeps_the_delegation_caps() {
        let platform = PlatformSettings::default();
        let mut user = UserSettings {
            max_sub_agent_spawn_depth: 3,
            ..Default::default()
        };
        user.max_children_per_agent = MIN_CEILING_MAX_CHILDREN_PER_AGENT + 1;
        let merged = merge_user_platform(&user, &platform);
        let expected_children =
            clamp_max_children_per_agent(MIN_CEILING_MAX_CHILDREN_PER_AGENT + 1);
        let view = EffectiveSettingsView {
            user,
            platform,
            merged,
            can_edit_platform: false,
            is_platform_admin: false,
            is_local_admin: false,
        };
        let json = serde_json::to_string(&WebEffectiveSettingsView(view)).unwrap();
        assert!(json.contains("\"maxSubAgentSpawnDepth\":3"), "{json}");
        assert!(
            json.contains(&format!("\"maxChildrenPerAgent\":{expected_children}")),
            "{json}"
        );
    }

    /// The debug classification itself: the delegation caps are user preferences
    /// and must never be stripped, while the admin-only debug switches must be.
    #[test]
    fn delegation_caps_are_not_classified_as_debug_keys() {
        assert!(!DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"maxSubAgentSpawnDepth"));
        assert!(!DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"maxChildrenPerAgent"));
        // Admin-only since 350d20ed: stripped from a non-admin GET, and restored
        // from the stored user settings on a non-admin PUT.
        assert!(DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"debugMenusEnabled"));
        assert!(DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"rawContentViewEnabled"));
        assert!(DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"debugDumpLlmPrompts"));
        assert!(DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"debugSaveComputerCaptures"));
        assert!(DEBUG_WEB_SETTINGS_JSON_KEYS.contains(&"terminalEnvOverrides"));
    }

    /// Non-admin PUT: the admin-only debug switches keep the stored value (they
    /// were stripped from GET, so the incoming field is a serde default, not
    /// user intent), while the user's own scene tier maps still take the
    /// incoming value.
    #[test]
    fn preserve_user_debug_keeps_stored_switches_but_incoming_scene_tier_maps() {
        let mut existing = UserSettings {
            debug_menus_enabled: true,
            ..Default::default()
        };
        existing.raw_content_view_enabled = true;
        existing.debug_dump_llm_prompts = true;
        existing.debug_save_computer_captures = true;
        existing
            .terminal_env_overrides
            .insert("OPENAI_BASE_URL".into(), "http://stored".into());
        existing.agent_mode_llm.insert(
            "general".into(),
            [(
                "fast".into(),
                ComputerTierLlmConfig {
                    provider_id: "qwen".into(),
                    model: "platform-fast".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: None,
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );

        let mut incoming = UserSettings {
            debug_menus_enabled: false,
            ..Default::default()
        };
        incoming.agent_mode_llm.insert(
            "general".into(),
            [
                (
                    "fast".into(),
                    ComputerTierLlmConfig {
                        provider_id: "custom".into(),
                        model: "custom-fast".into(),
            model_id: None,
                        enable_thinking: true,
                        thinking_budget: None,
                        reasoning_effort: None,
                        thinking_intensity: None,
                    },
                ),
                (
                    "standard".into(),
                    ComputerTierLlmConfig {
                        provider_id: "custom".into(),
                        model: "custom-standard".into(),
            model_id: None,
                        enable_thinking: true,
                        thinking_budget: None,
                        reasoning_effort: None,
                        thinking_intensity: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
        );

        preserve_platform_debug_settings_in_user(&mut incoming, &existing);
        // Admin-only switches: the incoming PUT cannot change them, so the stored
        // values win (they were absent from the non-admin GET).
        assert!(incoming.debug_menus_enabled);
        assert!(incoming.raw_content_view_enabled);
        assert!(incoming.debug_dump_llm_prompts);
        assert!(incoming.debug_save_computer_captures);
        assert_eq!(
            incoming.terminal_env_overrides.get("OPENAI_BASE_URL"),
            Some(&"http://stored".to_string())
        );
        // Scene tier maps are user preferences: the incoming value wins.
        let general = incoming.agent_mode_llm.get("general").expect("general");
        assert_eq!(general["fast"].model, "custom-fast");
        assert_eq!(general["standard"].model, "custom-standard");
    }

    /// Non-admin GET keeps the user's scene tier maps but not the admin-only
    /// debug switches: only the switches are stripped.
    #[test]
    fn web_effective_settings_view_keeps_scene_tier_maps_for_non_admin() {
        let platform = PlatformSettings::default();
        let mut user = UserSettings::default();
        user.agent_mode_llm.insert(
            "general".into(),
            [(
                "fast".into(),
                ComputerTierLlmConfig {
                    provider_id: "custom".into(),
                    model: "custom-fast".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: None,
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );
        let merged = merge_user_platform(&user, &platform);
        let view = EffectiveSettingsView {
            user,
            platform,
            merged,
            can_edit_platform: false,
            is_platform_admin: false,
            is_local_admin: false,
        };
        let json = serde_json::to_string(&WebEffectiveSettingsView(view)).unwrap();
        assert!(json.contains("custom-fast"));
        assert!(json.contains("agentModeLlm"));
        // The admin-only switch is stripped for non-admins; the tier map survives.
        assert!(!json.contains("debugMenusEnabled"), "{json}");
    }

    #[test]
    fn agent_skill_state_round_trip_and_default_empty() {
        let default_user = UserSettings::default();
        assert!(default_user.agent_skill_state.is_empty());

        let user: UserSettings = serde_json::from_value(serde_json::json!({
            "agentSkillState": {
                "coder": { "skill-manager": "on", "travel": "off" }
            }
        }))
        .unwrap();
        assert_eq!(
            user.agent_skill_state
                .get("coder")
                .and_then(|toggles| toggles.get("skill-manager")),
            Some(&SkillToggle::On)
        );
        assert_eq!(
            user.agent_skill_state
                .get("coder")
                .and_then(|toggles| toggles.get("travel")),
            Some(&SkillToggle::Off)
        );
        let json = serde_json::to_value(user).unwrap();
        assert_eq!(
            json["agentSkillState"]["coder"]["skill-manager"],
            serde_json::json!("on")
        );
        assert_eq!(
            json["agentSkillState"]["coder"]["travel"],
            serde_json::json!("off")
        );
    }

    #[test]
    fn collapse_process_by_default_round_trip_and_default_false() {
        let default_user = UserSettings::default();
        assert!(!default_user.collapse_process_by_default);

        let user: UserSettings = serde_json::from_value(serde_json::json!({
            "collapseProcessByDefault": true
        }))
        .unwrap();
        assert!(user.collapse_process_by_default);
        let json = serde_json::to_value(user).unwrap();
        assert_eq!(json["collapseProcessByDefault"], serde_json::json!(true));

        // Missing field falls back to the default (false) instead of erroring.
        let absent: UserSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!absent.collapse_process_by_default);
    }

    #[test]
    fn show_turn_file_changes_round_trip_and_default_true() {
        let default_user = UserSettings::default();
        assert!(default_user.show_turn_file_changes);

        let user: UserSettings = serde_json::from_value(serde_json::json!({
            "showTurnFileChanges": false
        }))
        .unwrap();
        assert!(!user.show_turn_file_changes);
        let json = serde_json::to_value(user).unwrap();
        assert_eq!(json["showTurnFileChanges"], serde_json::json!(false));

        let absent: UserSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(absent.show_turn_file_changes);
    }

    #[test]
    fn flatten_extra_body_to_root_for_qwen() {
        let s = ModelSettings::default();
        assert!(chat_request_flattens_extra_body(&s));
        let body = serde_json::json!({
            "model": "qwen-plus",
            "extra_body": {"enable_thinking": true, "thinking_budget": 100}
        });
        let out = flatten_chat_extra_body_on_wire(body, &s);
        let o = out.as_object().unwrap();
        assert!(!o.contains_key("extra_body"));
        assert_eq!(o.get("enable_thinking"), Some(&Value::Bool(true)));
        assert_eq!(o.get("thinking_budget"), Some(&Value::Number(100.into())));
    }

    #[test]
    fn hermes_style_extra_body_merges_and_flattens_for_openai_compatible() {
        let mut s = sample_settings();
        s.providers.push(ProviderConfig {
            id: "doubao".into(),
            name: "豆包".into(),
            base_url: "https://ark.cn-beijing.volces.com/api/v3".into(),
            api_key: String::new(),
            models: vec!["ep-demo".into()],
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
            extra_body: Some(serde_json::json!({
                "repetition_penalty": 1.1,
                "top_p": 0.8
            })),
            source: Some("platform".into()),
        });
        s.active_provider_id = "doubao".into();
        s.model = "ep-demo".into();
        s.providers[2].model_configs.insert(
            "ep-demo".into(),
            ModelRuntimeOverrides {
                extra_body: Some(serde_json::json!({ "top_p": 0.9 })),
                ..Default::default()
            },
        );
        let v = effective_chat_extra_body(&s).expect("extra");
        assert_eq!(v.get("repetition_penalty"), Some(&serde_json::json!(1.1)));
        assert_eq!(v.get("top_p"), Some(&serde_json::json!(0.9)));
        assert!(chat_request_flattens_extra_body(&s));
        let body = serde_json::json!({
            "model": "ep-demo",
            "temperature": 0.7,
            "extra_body": v
        });
        let out = flatten_chat_extra_body_on_wire(body, &s);
        let o = out.as_object().unwrap();
        assert!(!o.contains_key("extra_body"));
        assert_eq!(o.get("temperature"), Some(&serde_json::json!(0.7)));
        assert_eq!(o.get("repetition_penalty"), Some(&serde_json::json!(1.1)));
        assert_eq!(o.get("top_p"), Some(&serde_json::json!(0.9)));
    }

    #[test]
    fn debug_session_web_redaction_keeps_mappings_and_masks_keys() {
        let mut debug = DebugSessionSettings::from(&sample_settings());
        debug.providers[0].api_key = "sk-secret".into();
        debug.agent_mode_llm.insert(
            "general".into(),
            [(
                "fast".into(),
                ComputerTierLlmConfig {
                    provider_id: "qwen".into(),
                    model: "session-model".into(),
            model_id: None,
                    enable_thinking: true,
                    thinking_budget: None,
                    reasoning_effort: None,
                    thinking_intensity: None,
                },
            )]
            .into_iter()
            .collect(),
        );

        redact_debug_session_settings_for_web(&mut debug);

        assert_eq!(debug.providers[0].api_key, "****");
        assert_eq!(
            debug.agent_mode_llm["general"]["fast"].model,
            "session-model"
        );
    }
}

#[cfg(test)]
mod web_search_tier_default_tests {
    use super::*;

    fn provider(id: &str, base: &str, models: &[&str]) -> ProviderConfig {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": id,
            "baseUrl": base,
            "apiKey": "sk",
            "models": models,
        }))
        .unwrap()
    }

    /// 平台下发 webSearchLlm → 直接落到单模型字段。
    #[test]
    fn platform_web_search_single_model_is_applied() {
        let providers = vec![provider(
            "qwen",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            &["qwen3.7-flash"],
        )];
        let defaults = serde_json::json!({
            "webSearchLlm": { "providerId": "qwen", "model": "qwen3.7-flash" }
        });
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &defaults, &providers);
        assert_eq!(settings.web_search_llm.provider_id, "qwen");
        assert_eq!(settings.web_search_llm.model, "qwen3.7-flash");
    }

    /// 用户已经选了模型，平台下发不能覆盖。
    #[test]
    fn user_web_search_model_is_kept() {
        let providers = vec![provider(
            "qwen",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            &["qwen3.7-flash"],
        )];
        let mut settings = ModelSettings {
            web_search_llm: ComputerTierLlmConfig {
                        provider_id: "qwen".into(),
                        model: "user-picked".into(),
                        model_id: None,
                        enable_thinking: false,
                        thinking_budget: None,
                        reasoning_effort: None,
                        thinking_intensity: None,
                    },
            ..Default::default()
        };
        let defaults = serde_json::json!({
            "webSearchLlm": { "providerId": "qwen", "model": "qwen3.7-flash" }
        });
        apply_platform_tier_defaults(&mut settings, &defaults, &providers);
        assert_eq!(settings.web_search_llm.model, "user-picked");
    }

    /// 平台没下发 webSearchLlm 时保持空，交给解析链往下找，不编造模型。
    #[test]
    fn missing_platform_web_search_default_stays_empty() {
        let providers = vec![provider(
            "deepseek",
            "https://api.deepseek.com/v1",
            &["deepseek-flash"],
        )];
        let mut settings = ModelSettings::default();
        apply_platform_tier_defaults(&mut settings, &serde_json::json!({}), &providers);
        assert!(settings.web_search_llm.model.is_empty());
    }

    #[test]
    fn tier_overrides_replace_only_the_slots_they_name() {
        use crate::agents::computer::runtime::ComputerModelConfig;
        let mut cfg = ComputerModelConfig::default();
        cfg.pipeline_llm.model_locate = "global-locate".into();
        cfg.pipeline_llm.model_locate_verify = "global-lv".into();
        cfg.pipeline_llm.model_verify = "global-verify".into();

        let mut s = ComputerPipelineLlmSettings::default();
        s.by_tier.insert(
            "expert".into(),
            TierPipelineLlm {
                locate: "expert-locate".into(),
                locate_provider_id: "deepseek".into(),
                ..Default::default()
            },
        );
        let model_settings = crate::models::ModelSettings::default();

        cfg.apply_tier_overrides(&model_settings, &s, "expert");
        assert_eq!(cfg.pipeline_llm.model_locate, "expert-locate");
        assert_eq!(cfg.pipeline_llm.provider_locate, "deepseek");
        // 没写的槽位继续走全局值 —— 用户只改一项时另外两项不能被动。
        assert_eq!(cfg.pipeline_llm.model_locate_verify, "global-lv");
        assert_eq!(cfg.pipeline_llm.model_verify, "global-verify");

        // 没有配置的档位 = 全局值原样。
        let mut fast = ComputerModelConfig::default();
        fast.pipeline_llm.model_locate = "global-locate".into();
        fast.apply_tier_overrides(&model_settings, &s, "fast");
        assert_eq!(fast.pipeline_llm.model_locate, "global-locate");
    }

    #[test]
    fn platform_tier_defaults_fill_computer_pipeline_slots() {
        let mut s = ModelSettings::default();
        // 用户在 expert 档上已经选了定位模型 → 平台不得覆盖这一项。
        s.computer_pipeline_llm.by_tier.insert(
            "expert".into(),
            TierPipelineLlm {
                locate: "user-picked".into(),
                ..Default::default()
            },
        );
        // 官网管理端写的就是嵌套 ref：{providerId, model, thinkingIntensity}。
        let tier = serde_json::json!({
            "computerPipelineLlm": {
                "locate": { "providerId": "qwen", "model": "global-locate" },
                "byTier": {
                    "expert": {
                        "locate": { "providerId": "deepseek", "model": "platform-locate" },
                        "locateVerify": { "providerId": "qwen", "model": "platform-lv" },
                        "verify": {
                            "providerId": "deepseek",
                            "model": "platform-verify",
                            "thinkingIntensity": "High"
                        }
                    },
                    "fast": {
                        "locate": {
                            "providerId": "qwen",
                            "model": "fast-locate",
                            "thinkingIntensity": "turbo"
                        }
                    }
                }
            }
        });
        apply_platform_tier_defaults(&mut s, &tier, &[]);

        let expert = s.computer_pipeline_llm.by_tier.get("expert").unwrap();
        // 用户已选 → 平台不覆盖，provider 也不补（这一项整体归用户）。
        assert_eq!(expert.locate, "user-picked");
        assert_eq!(expert.locate_provider_id, "");
        assert_eq!(expert.locate_verify, "platform-lv");
        assert_eq!(expert.locate_verify_provider_id, "qwen");
        assert_eq!(expert.verify, "platform-verify");
        assert_eq!(expert.verify_provider_id, "deepseek");
        // 思考强度归一成小写。
        assert_eq!(expert.verify_thinking_intensity.as_deref(), Some("high"));
        assert_eq!(
            s.computer_pipeline_llm.by_tier.get("fast").unwrap().locate,
            "fast-locate"
        );
        // 顶层全局槽位不是档位，不能被当成 mode 塞进 by_tier。
        assert!(!s.computer_pipeline_llm.by_tier.contains_key("locate"));
        // 非法强度落回「继承」，不会把阶段静默关掉。
        assert_eq!(
            s.computer_pipeline_llm
                .by_tier
                .get("fast")
                .unwrap()
                .locate_thinking_intensity,
            None
        );
    }

    fn provider_with_models(
        id: &str,
        source: &str,
        api_key: &str,
        models: &[(&str, Option<&str>)],
    ) -> ProviderConfig {
        let mut p = ProviderConfig {
            id: id.into(),
            name: id.into(),
            base_url: format!("https://{id}.example.com/v1"),
            api_key: api_key.into(),
            models: Vec::new(),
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
            source: Some(source.into()),
        };
        for (name, model_id) in models {
            p.models.push((*name).to_string());
            if let Some(model_id) = model_id {
                let over = ModelRuntimeOverrides {
                    model_id: Some((*model_id).to_string()),
                    ..Default::default()
                };
                p.model_configs.insert((*name).to_string(), over);
            }
        }
        p
    }

    fn tier_cfg(provider_id: &str, model: &str) -> ComputerTierLlmConfig {
        ComputerTierLlmConfig {
            provider_id: provider_id.into(),
            model: model.into(),
            model_id: None,
            enable_thinking: true,
            thinking_budget: None,
            reasoning_effort: None,
            thinking_intensity: None,
        }
    }

    /// 必测 1：老数据（只有 providerId + model）解析到正确 id，写回后只剩 id。
    #[test]
    fn legacy_model_ref_resolves_to_id_and_writes_back_only_the_id() {
        const ID: &str = "11111111111111111111111111111111";
        let mut s = ModelSettings::default();
        s.providers
            .push(provider_with_models("qwen", "platform", "sk", &[("qwen3.5-plus", Some(ID))]));
        s.agent_default_models.insert(
            "explore".into(),
            AgentModelRef {
                provider_id: "qwen".into(),
                model: "qwen3.5-plus".into(),
                model_id: None,
            },
        );

        let report = ensure_model_ref_ids(&mut s);
        assert_eq!(report.resolved, 1);
        assert_eq!(report.unresolved, 0);
        let r = &s.agent_default_models["explore"];
        assert_eq!(r.model_id.as_deref(), Some(ID));
        // 双读：内存里仍能拿到落地值，下游不必再猜。
        assert_eq!(r.provider_id, "qwen");
        assert_eq!(r.model, "qwen3.5-plus");

        // 单写：落盘只剩 modelId。
        let json = serde_json::to_value(&s).unwrap();
        let entry = &json["agentDefaultModels"]["explore"];
        assert_eq!(entry["modelId"], ID);
        assert!(entry.get("providerId").is_none(), "写回不得再带 providerId");
        assert!(entry.get("model").is_none(), "写回不得再带 model");
    }

    /// 必测 2：同名歧义 —— 平台优先 → 有密钥者 → 都没有就不猜。
    #[test]
    fn ambiguous_model_name_prefers_platform_then_keyed_and_never_guesses() {
        // 平台 + 用户同名：平台赢。
        let mut platform_wins = ModelSettings::default();
        platform_wins.providers.push(provider_with_models(
            "user-a",
            "user",
            "sk-a",
            &[("shared-model", None)],
        ));
        platform_wins.providers.push(provider_with_models(
            "plat",
            "platform",
            "",
            &[("shared-model", None)],
        ));
        let r = resolve_model_ref_by_name(&platform_wins, "shared-model").expect("平台优先");
        assert_eq!(r.provider_id, "plat");

        // 无平台：取有密钥者。
        let mut keyed_wins = ModelSettings::default();
        keyed_wins.providers.push(provider_with_models(
            "no-key",
            "user",
            "",
            &[("shared-model", None)],
        ));
        keyed_wins.providers.push(provider_with_models(
            "keyed",
            "user",
            "sk",
            &[("shared-model", None)],
        ));
        let r = resolve_model_ref_by_name(&keyed_wins, "shared-model").expect("有密钥者");
        assert_eq!(r.provider_id, "keyed");

        // 都没有：不猜，也不写出假 id。
        let mut unresolved = ModelSettings::default();
        unresolved.providers.push(provider_with_models(
            "a",
            "user",
            "",
            &[("shared-model", None)],
        ));
        unresolved.providers.push(provider_with_models(
            "b",
            "user",
            "",
            &[("shared-model", None)],
        ));
        assert!(resolve_model_ref_by_name(&unresolved, "shared-model").is_none());
        unresolved.agent_default_models.insert(
            "coder".into(),
            AgentModelRef {
                provider_id: String::new(),
                model: "shared-model".into(),
                model_id: None,
            },
        );
        let report = ensure_model_ref_ids(&mut unresolved);
        assert_eq!(report.unresolved, 1);
        assert!(
            unresolved.agent_default_models["coder"].model_id.is_none(),
            "歧义时不得凭空造一个 id"
        );
    }

    /// 必测 6：管道五阶段 + byTier + 媒体生成 + 三档 + agent 默认，全部按 id 解析。
    #[test]
    fn every_model_reference_resolves_by_id() {
        const QWEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const QWEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        const DS_A: &str = "cccccccccccccccccccccccccccccccc";
        let mut s = ModelSettings::default();
        s.providers.push(provider_with_models(
            "qwen",
            "platform",
            "sk-q",
            &[("qwen-a", Some(QWEN_A)), ("qwen-b", Some(QWEN_B))],
        ));
        s.providers
            .push(provider_with_models("deepseek", "platform", "sk-d", &[("ds-a", Some(DS_A))]));

        // 三档（agentModeLlm）
        s.agent_mode_llm
            .entry("general".into())
            .or_default()
            .insert("fast".into(), tier_cfg("qwen", "qwen-a"));
        s.agent_mode_llm
            .entry("general".into())
            .or_default()
            .insert("expert".into(), tier_cfg("deepseek", "ds-a"));
        s.agent_mode_llm
            .entry("computer".into())
            .or_default()
            .insert("standard".into(), tier_cfg("qwen", "qwen-b"));
        // agent 默认
        s.agent_default_models.insert(
            "explore".into(),
            AgentModelRef {
                provider_id: "qwen".into(),
                model: "qwen-b".into(),
                model_id: None,
            },
        );
        // 媒体生成（图 / 视频）
        s.media_model_overrides.image_generation = Some(AgentModelRef {
            provider_id: "qwen".into(),
            model: "qwen-a".into(),
            model_id: None,
        });
        s.media_model_overrides.video_generation = Some(AgentModelRef {
            provider_id: "deepseek".into(),
            model: "ds-a".into(),
            model_id: None,
        });
        // 媒体理解
        s.media_understanding
            .insert("image".into(), tier_cfg("qwen", "qwen-a"));
        // 管道五阶段
        let p = &mut s.computer_pipeline_llm;
        p.decision = "qwen-a".into();
        p.decision_provider_id = "qwen".into();
        p.position = "ds-a".into();
        p.position_provider_id = "deepseek".into();
        p.verify = "qwen-b".into();
        p.verify_provider_id = "qwen".into();
        p.locate = "qwen-a".into();
        p.locate_provider_id = "qwen".into();
        p.locate_verify = "qwen-b".into();
        p.locate_verify_provider_id = "qwen".into();
        // byTier
        p.by_tier.insert(
            "expert".into(),
            TierPipelineLlm {
                locate: "ds-a".into(),
                locate_provider_id: "deepseek".into(),
                locate_verify: "qwen-b".into(),
                locate_verify_provider_id: "qwen".into(),
                verify: "qwen-a".into(),
                verify_provider_id: "qwen".into(),
                ..Default::default()
            },
        );

        let report = ensure_model_ref_ids(&mut s);
        assert_eq!(report.unresolved, 0, "所有引用都应该能解析");

        let json = serde_json::to_value(&s).unwrap();
        for (agent, tier) in [("general", "fast"), ("general", "expert"), ("computer", "standard")] {
            let entry = &json["agentModeLlm"][agent][tier];
            assert!(entry.get("modelId").is_some(), "{agent}/{tier} 应有 modelId");
            assert!(entry.get("model").is_none());
            assert!(entry.get("providerId").is_none());
        }
        assert!(json["agentDefaultModels"]["explore"].get("model").is_none());
        assert!(json["mediaModelOverrides"]["imageGeneration"].get("model").is_none());
        assert!(json["mediaModelOverrides"]["videoGeneration"].get("model").is_none());
        assert!(json["mediaUnderstanding"]["image"].get("model").is_none());
        for key in [
            "decisionModelId",
            "positionModelId",
            "verifyModelId",
            "locateModelId",
            "locateVerifyModelId",
        ] {
            assert!(json["computerPipelineLlm"][key].is_string(), "{key} 应写成 id");
        }
        assert!(json["computerPipelineLlm"].get("decision").is_none());
        assert!(json["computerPipelineLlm"].get("locateProviderId").is_none());
        for key in ["locateModelId", "locateVerifyModelId", "verifyModelId"] {
            assert!(
                json["computerPipelineLlm"]["byTier"]["expert"][key].is_string(),
                "byTier {key} 应写成 id"
            );
        }

        // 解析回来：id → (服务商, 模型名)
        let resolved = resolve_model_ref(
            &s,
            s.computer_pipeline_llm.locate_model_id.as_deref(),
            "",
            "",
        )
        .expect("locate 槽位应能按 id 解析");
        assert_eq!(resolved.model, "qwen-a");
        assert_eq!(resolved.provider_id, "qwen");
        let tier_resolved = resolve_model_ref(
            &s,
            s.computer_pipeline_llm.by_tier["expert"]
                .verify_model_id
                .as_deref(),
            "",
            "",
        )
        .expect("byTier verify 应能按 id 解析");
        assert_eq!(tier_resolved.model, "qwen-a");
        // 幂等：再跑一次结果不变。
        let second = ensure_model_ref_ids(&mut s);
        assert_eq!(second, report);
        assert_eq!(serde_json::to_value(&s).unwrap(), json);
    }
}

#[cfg(test)]
mod legacy_user_settings_tests {
    use super::*;

    /// 旧字段（`enabledSkillIds`、`agentSkillOverrides`、`_orgOptOut:*`）已从
    /// `UserSettings` 删除：读到就忽略，下一次保存自然不再写回 —— 用户
    /// settings.json 里的残留键由此一次性清掉。
    #[test]
    fn mouse_fluctuation_percent_defaults_clamps_and_round_trips() {
        let parsed: UserSettings = serde_json::from_str("{}").expect("parse defaults");
        assert_eq!(
            parsed.computer_mouse_fluctuation_percent,
            DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT
        );

        let mut user: UserSettings =
            serde_json::from_str(r#"{"computerMouseFluctuationPercent":99}"#).unwrap();
        ensure_user_settings_defaults(&mut user);
        assert_eq!(user.computer_mouse_fluctuation_percent, 20.0);

        let mut user: UserSettings =
            serde_json::from_str(r#"{"computerMouseFluctuationPercent":-5}"#).unwrap();
        ensure_user_settings_defaults(&mut user);
        assert_eq!(user.computer_mouse_fluctuation_percent, 0.0);

        let user = UserSettings {
            computer_mouse_fluctuation_percent: 7.5,
            ..Default::default()
        };
        let json = serde_json::to_value(&user).unwrap();
        assert_eq!(json["computerMouseFluctuationPercent"], 7.5);
    }

    #[test]
    fn legacy_skill_fields_are_ignored_and_dropped_on_rewrite() {
        let raw = r#"{"enabledSkillIds":["pdf"],"agentSkillOverrides":{"general":["docx"],"_orgOptOut:general":["travel"]}}"#;
        let parsed: UserSettings = serde_json::from_str(raw).expect("parse legacy settings");
        assert!(parsed.agent_skill_state.is_empty());
        let rewritten = serde_json::to_string(&parsed).expect("serialize");
        assert!(
            !rewritten.contains("enabledSkillIds"),
            "旧字段不应再写回: {rewritten}"
        );
        assert!(
            !rewritten.contains("agentSkillOverrides"),
            "旧的启用白名单不应再写回: {rewritten}"
        );
        assert!(
            !rewritten.contains("_orgOptOut"),
            "旧的 opt-out 键不应再写回: {rewritten}"
        );
    }
}

