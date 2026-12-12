//! Performance mode → LLM resolution for general/coder agents and media understanding.

use crate::models::{
    resolve_model_ref, AgentModelRef, ComputerTierLlmConfig, ModelSettings,
};

pub const PERFORMANCE_MODE_FAST: &str = "fast";
pub const PERFORMANCE_MODE_STANDARD: &str = "standard";
pub const PERFORMANCE_MODE_EXPERT: &str = "expert";

/// Canonical tiers, in display order. Use for user-facing error messages
/// ("expected one of …") so the accepted set never drifts from
/// [`parse_performance_mode`].
pub const PERFORMANCE_MODES: [&str; 3] = [
    PERFORMANCE_MODE_FAST,
    PERFORMANCE_MODE_STANDARD,
    PERFORMANCE_MODE_EXPERT,
];

/// Strict parse of a performance mode (aliases included).
///
/// Returns `None` for anything unknown so a caller can **reject** an explicit
/// request instead of silently downgrading it. [`normalize_performance_mode`]
/// keeps the lenient behaviour for stored settings.
pub fn parse_performance_mode(input: &str) -> Option<&'static str> {
    match input.trim().to_ascii_lowercase().as_str() {
        "fast" | "quick" | "primary" => Some(PERFORMANCE_MODE_FAST),
        "standard" => Some(PERFORMANCE_MODE_STANDARD),
        "expert" | "advanced" | "high" => Some(PERFORMANCE_MODE_EXPERT),
        _ => None,
    }
}

/// Lenient normalisation for stored settings: unknown → `standard`.
pub fn normalize_performance_mode(mode: &str) -> &'static str {
    parse_performance_mode(mode).unwrap_or(PERFORMANCE_MODE_STANDARD)
}

/// Sub-agent mode chain: explicit `performanceMode` > local
/// `agentPerformanceModes[agent_id]` > built-in `standard`.
///
/// Kept separate from [`agent_performance_mode`] so the caller-specific fallback
/// (agent `standard` vs. non-agent scene `fast`) can never drift. Returns the
/// effective tier only — the tier's origin is an internal detail and is not
/// surfaced to callers.
pub fn resolve_sub_agent_performance_mode(
    settings: &ModelSettings,
    agent_id: &str,
    explicit: Option<&str>,
) -> &'static str {
    if let Some(mode) = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(parse_performance_mode)
    {
        return mode;
    }
    let key = agent_id.trim();
    if !key.is_empty() {
        if let Some(raw) = settings.agent_performance_modes.get(key) {
            if !raw.trim().is_empty() {
                return normalize_performance_mode(raw);
            }
        }
    }
    PERFORMANCE_MODE_STANDARD
}

/// 档位配置 → 引用：有 `modelId` 走 id，没有才退回老形状。
///
/// 两条路都收敛到 [`resolve_model_ref`]：这里不做任何「按名字猜服务商」的判断。
fn tier_cfg_to_ref(settings: &ModelSettings, cfg: &ComputerTierLlmConfig) -> Option<AgentModelRef> {
    resolve_model_ref(
        settings,
        cfg.model_id.as_deref(),
        &cfg.provider_id,
        &cfg.model,
    )
    .map(|resolved| resolved.to_ref())
}

/// Stored tier for `agent_id`, falling back to `default_mode` when unset.
///
/// The fallback is a **caller** decision, not a global constant: agents default to
/// [`PERFORMANCE_MODE_STANDARD`] while non-agent scenes (e.g. the `web_search`
/// tool) keep [`PERFORMANCE_MODE_FAST`]. Prefer
/// [`agent_performance_mode`] for agents and this form for scenes.
pub fn agent_performance_mode_with_default(
    settings: &ModelSettings,
    agent_id: &str,
    default_mode: &'static str,
) -> &'static str {
    settings
        .agent_performance_modes
        .get(agent_id.trim())
        .map(|s| s.as_str())
        .map(normalize_performance_mode)
        .unwrap_or(default_mode)
}

/// Agent tier for `agent_id`; unset → [`PERFORMANCE_MODE_STANDARD`].
pub fn agent_performance_mode(settings: &ModelSettings, agent_id: &str) -> &'static str {
    agent_performance_mode_with_default(settings, agent_id, PERFORMANCE_MODE_STANDARD)
}

pub fn resolve_agent_mode_llm(settings: &ModelSettings, agent_id: &str) -> Option<AgentModelRef> {
    if let Some(cfg) = resolve_agent_mode_llm_config(settings, agent_id) {
        return tier_cfg_to_ref(settings, cfg);
    }
    let pref = settings.agent_default_models.get(agent_id.trim())?;
    resolve_model_ref(
        settings,
        pref.model_id.as_deref(),
        &pref.provider_id,
        &pref.model,
    )
    .map(|resolved| resolved.to_ref())
}

/// Resolve the `agentModeLlm` entry for an explicit `mode`.
///
/// Support is decided by the data — the agent has an entry for that mode — not
/// by a hard-coded agent allow-list. A worker such as `explore` therefore
/// resolves its tier as soon as one is configured, and an agent with no entry
/// simply falls through to `agentDefaultModels`.
pub fn resolve_agent_mode_llm_config_for_mode<'a>(
    settings: &'a ModelSettings,
    agent_id: &str,
    mode: &str,
) -> Option<&'a ComputerTierLlmConfig> {
    let key = agent_id.trim();
    if key.is_empty() {
        return None;
    }
    let inner = settings.agent_mode_llm.get(key)?;
    let cfg = inner.get(mode)?;
    if !cfg.is_configured() {
        return None;
    }
    Some(cfg)
}

pub fn resolve_agent_mode_llm_config<'a>(
    settings: &'a ModelSettings,
    agent_id: &str,
) -> Option<&'a ComputerTierLlmConfig> {
    let key = agent_id.trim();
    if key.is_empty() {
        return None;
    }
    let mode = agent_performance_mode(settings, key);
    resolve_agent_mode_llm_config_for_mode(settings, key, mode)
}

/// 媒体理解：类型（image / audio / video）→ 单模型，无档位。
pub fn resolve_media_understanding_config<'a>(
    settings: &'a ModelSettings,
    kind: &str,
) -> Option<&'a ComputerTierLlmConfig> {
    let cfg = settings.media_understanding.get(kind.trim())?;
    if !cfg.is_configured() {
        return None;
    }
    Some(cfg)
}

pub fn resolve_media_understanding_model(settings: &ModelSettings, kind: &str) -> AgentModelRef {
    if let Some(cfg) = resolve_media_understanding_config(settings, kind) {
        if let Some(resolved) = tier_cfg_to_ref(settings, cfg) {
            return resolved;
        }
    }
    // 媒体理解未配置（或 id 解析不出来）时返回空引用，由调用方按「未配置」处理。
    AgentModelRef::empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn sample_mode_llm(
        agent: &str,
        mode: &str,
        model: &str,
    ) -> HashMap<String, HashMap<String, ComputerTierLlmConfig>> {
        let mut inner = HashMap::new();
        inner.insert(
            mode.into(),
            ComputerTierLlmConfig {
                provider_id: "qwen".into(),
                model: model.into(),
            model_id: None,
                enable_thinking: true,
                thinking_budget: Some(2048),
                reasoning_effort: None,
                thinking_intensity: None,
            },
        );
        let mut outer = HashMap::new();
        outer.insert(agent.into(), inner);
        outer
    }

    #[test]
    fn resolve_general_fast_mode() {
        let mut settings = ModelSettings::default();
        settings
            .agent_performance_modes
            .insert("general".into(), "fast".into());
        settings.agent_mode_llm = sample_mode_llm("general", "fast", "qwen3.7-flash");
        let r = resolve_agent_mode_llm(&settings, "general").unwrap();
        assert_eq!(r.model, "qwen3.7-flash");
    }

    #[test]
    fn resolve_media_understanding_empty_without_config() {
        let settings = ModelSettings::default();
        let r = resolve_media_understanding_model(&settings, "image");
        // 本地不内置平台默认模型；未配置时返回空引用，由调用方按未配置处理。
        assert!(r.model.is_empty());
        assert!(r.provider_id.is_empty());
    }

    #[test]
    fn resolve_media_understanding_reads_one_model_per_kind() {
        let mut settings = ModelSettings::default();
        settings.media_understanding.insert(
            "image".into(),
            ComputerTierLlmConfig {
                provider_id: "qwen".into(),
                model: "qwen3.8-flash".into(),
            model_id: None,
                enable_thinking: false,
                thinking_budget: None,
                reasoning_effort: None,
                thinking_intensity: None,
            },
        );
        let r = resolve_media_understanding_model(&settings, "image");
        assert_eq!(r.provider_id, "qwen");
        assert_eq!(r.model, "qwen3.8-flash");
        // 其它类型互不影响
        assert!(resolve_media_understanding_model(&settings, "audio")
            .model
            .is_empty());
    }

    #[test]
    fn parse_performance_mode_accepts_aliases_and_rejects_unknown() {
        assert_eq!(parse_performance_mode("fast"), Some(PERFORMANCE_MODE_FAST));
        assert_eq!(
            parse_performance_mode("  QUICK "),
            Some(PERFORMANCE_MODE_FAST)
        );
        assert_eq!(
            parse_performance_mode("primary"),
            Some(PERFORMANCE_MODE_FAST)
        );
        assert_eq!(
            parse_performance_mode("standard"),
            Some(PERFORMANCE_MODE_STANDARD)
        );
        assert_eq!(
            parse_performance_mode("expert"),
            Some(PERFORMANCE_MODE_EXPERT)
        );
        assert_eq!(
            parse_performance_mode("advanced"),
            Some(PERFORMANCE_MODE_EXPERT)
        );
        assert_eq!(parse_performance_mode("high"), Some(PERFORMANCE_MODE_EXPERT));
        // Unknown input must not silently normalise when parsed strictly.
        assert_eq!(parse_performance_mode("turbo"), None);
        assert_eq!(parse_performance_mode(""), None);
        // Lenient normalisation keeps the legacy `standard` fallback.
        assert_eq!(normalize_performance_mode("turbo"), PERFORMANCE_MODE_STANDARD);
    }

    #[test]
    fn sub_agent_mode_prefers_explicit_then_local_then_standard() {
        let mut settings = ModelSettings::default();
        // No local setting, no explicit → built-in standard (not the global fast).
        assert_eq!(
            resolve_sub_agent_performance_mode(&settings, "coder", None),
            PERFORMANCE_MODE_STANDARD
        );
        settings
            .agent_performance_modes
            .insert("coder".into(), "fast".into());
        assert_eq!(
            resolve_sub_agent_performance_mode(&settings, "coder", None),
            PERFORMANCE_MODE_FAST
        );
        // Explicit wins over the local setting; aliases normalise.
        assert_eq!(
            resolve_sub_agent_performance_mode(&settings, "coder", Some("high")),
            PERFORMANCE_MODE_EXPERT
        );
        // A different agent keeps the built-in standard.
        assert_eq!(
            resolve_sub_agent_performance_mode(&settings, "explore", None),
            PERFORMANCE_MODE_STANDARD
        );
    }

    #[test]
    fn explore_resolves_mode_llm_without_agent_allow_list() {
        let settings = ModelSettings {
            agent_mode_llm: sample_mode_llm("explore", "standard", "explore-std"),
            ..Default::default()
        };
        // No hard-coded agent id: the entry itself makes the tier resolvable.
        let r = resolve_agent_mode_llm_config_for_mode(&settings, "explore", "standard").unwrap();
        assert_eq!(r.model, "explore-std");
        // An agent with no entry stays unresolved.
        assert!(resolve_agent_mode_llm_config_for_mode(&settings, "computer", "standard").is_none());
        assert!(resolve_agent_mode_llm_config_for_mode(&settings, "explore", "expert").is_none());
    }

    #[test]
    fn agent_performance_mode_defaults_to_standard_when_unset() {
        let settings = ModelSettings::default();
        // Agent-side fallback is `standard` (was `fast`).
        assert_eq!(
            agent_performance_mode(&settings, "general"),
            PERFORMANCE_MODE_STANDARD
        );
        assert_eq!(
            agent_performance_mode(&settings, "explore"),
            PERFORMANCE_MODE_STANDARD
        );
        // An explicit local value still wins.
        let mut with_local = ModelSettings::default();
        with_local
            .agent_performance_modes
            .insert("coder".into(), "fast".into());
        assert_eq!(agent_performance_mode(&with_local, "coder"), PERFORMANCE_MODE_FAST);
    }

    #[test]
    fn non_agent_scene_keeps_fast_fallback() {
        let settings = ModelSettings::default();
        // Caller-supplied default: the `web_search` tool scene stays `fast`.
        assert_eq!(
            agent_performance_mode_with_default(
                &settings,
                "web_search",
                PERFORMANCE_MODE_FAST
            ),
            PERFORMANCE_MODE_FAST
        );
        // …and an explicit scene tier still wins.
        let mut with_local = ModelSettings::default();
        with_local
            .agent_performance_modes
            .insert("web_search".into(), "expert".into());
        assert_eq!(
            agent_performance_mode_with_default(
                &with_local,
                "web_search",
                PERFORMANCE_MODE_FAST
            ),
            PERFORMANCE_MODE_EXPERT
        );
    }

}