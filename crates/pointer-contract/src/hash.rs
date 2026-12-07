//! 凭证指纹与目录哈希。
//!
//! 客户端用 `modelCatalogHash` 判断「要不要重新拉凭证」
//! （`chat_service/session_inner.rs` 的 `refresh_llm_credentials_if_model_catalog_changed`）。
//! 哈希必须在两端算出同一个值，否则会出现「管理员改了 Key，员工端永远不刷新」——
//! 所以算法放在契约 crate 里，只有一份实现。

use std::collections::{BTreeMap, HashMap};

use sha2::{Digest, Sha256};

use crate::provider::PlatformProviderTemplate;

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// 单个 provider 的密钥指纹（前 8 位十六进制）。
///
/// **只进哈希，不进任何下发给浏览器的响应。**
pub fn key_fingerprint(api_key: &str) -> String {
    let digest = Sha256::digest(api_key.trim().as_bytes());
    hex(&digest)[..8].to_string()
}

/// 目录哈希：`sha256(规范化(modelCatalog) ‖ 规范化(tierDefaults) ‖ keyFingerprints)` 的前 16 位。
///
/// 规范化 = provider 名排序、模型列表排序、JSON 对象的键排序，保证与插入顺序无关。
/// 把密钥指纹算进来是刻意的：只换 Key、不换模型目录时哈希也会变，客户端才会刷新。
pub fn model_catalog_hash(
    model_catalog: &HashMap<String, Vec<String>>,
    tier_defaults: &serde_json::Value,
    key_fingerprints: &BTreeMap<String, String>,
) -> String {
    let mut providers: Vec<(&String, &Vec<String>)> = model_catalog.iter().collect();
    providers.sort_by(|a, b| a.0.cmp(b.0));

    let catalog: Vec<(String, Vec<String>)> = providers
        .into_iter()
        .map(|(name, models)| {
            let mut sorted = models.clone();
            sorted.sort();
            (name.clone(), sorted)
        })
        .collect();

    let payload = serde_json::json!({
        "modelCatalog": catalog,
        "tierDefaults": canonicalize(tier_defaults),
        "keyFingerprints": key_fingerprints,
    });
    let text = serde_json::to_string(&payload).unwrap_or_default();
    hex(&Sha256::digest(text.as_bytes()))[..16].to_string()
}

/// 平台目录哈希：覆盖**完整服务商模板**（含模型级字段），供控制面下发。
///
/// 与 [`model_catalog_hash`] 的区别：后者只覆盖「服务商名 + 模型名列表」，
/// 所以管理端只改 `modelId`、视觉能力、上下文长度这些**模型级字段**时哈希不变，
/// 客户端「哈希相同就不重拉」的判断会让改动永远到不了客户端
/// （线上目录里 16 个模型的 `modelId` 全是 `null` 就是这么来的）。
///
/// 覆盖范围：
/// - 服务商：`id` / `sortOrder` / `name` / `baseUrl` + 服务商级默认参数
///   （`reasoningInMessages` / `enableThinking` / `thinkingBudget` /
///   `reasoningEffort` / `thinkingProtocol` / `thinkingIntensity` /
///   `temperature` / `topP` / `maxTokens` / `contextBudgetTokens`）
/// - 模型：`name` / `modelId` + 上列参数 + `supportsVision` / `supportsAudio` /
///   `canGenerateImage` / `canGenerateVideo`
/// - 档位映射 `tier_defaults`、每个服务商的**密钥指纹** `key_fingerprints`
///
/// **明文密钥永不进哈希**：`key_fingerprints` 是 `sha256(api_key)` 的前 8 位，
/// 只用来保证「只换 Key、不换目录」时客户端也会刷新。
///
/// 规范化保证与插入顺序无关：服务商按 `id` 排序、模型按 `name` 排序、
/// JSON 对象键排序（`id` / `name` 相同时用序列化内容兜底，结果完全确定）。
///
/// 输出形状与 [`model_catalog_hash`] 相同（16 位 hex），但参与哈希的内容不同，
/// 因此**新旧哈希必然不同**——上线后客户端会重拉一次目录，这正是期望行为。
pub fn platform_providers_hash(
    providers: &[PlatformProviderTemplate],
    tier_defaults: &serde_json::Value,
    key_fingerprints: &BTreeMap<String, String>,
) -> String {
    let mut canonical: Vec<((String, String, String), serde_json::Value)> = providers
        .iter()
        .map(|provider| {
            let value = canonical_provider(provider);
            let key = (
                provider.id.clone(),
                provider.name.clone(),
                serde_json::to_string(&value).unwrap_or_default(),
            );
            (key, value)
        })
        .collect();
    canonical.sort_by(|a, b| a.0.cmp(&b.0));

    let payload = serde_json::json!({
        "platformProviders": canonical.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "tierDefaults": canonicalize(tier_defaults),
        "keyFingerprints": key_fingerprints,
    });
    let text = serde_json::to_string(&payload).unwrap_or_default();
    hex(&Sha256::digest(text.as_bytes()))[..16].to_string()
}

/// 单个服务商模板的规范化 JSON：模型按 `name` 排序，对象键排序。
fn canonical_provider(provider: &PlatformProviderTemplate) -> serde_json::Value {
    let mut models: Vec<((String, String, String), serde_json::Value)> = provider
        .models
        .iter()
        .map(|model| {
            let value =
                canonicalize(&serde_json::to_value(model).unwrap_or(serde_json::Value::Null));
            let key = (
                model.name.clone(),
                model.model_id.clone().unwrap_or_default(),
                serde_json::to_string(&value).unwrap_or_default(),
            );
            (key, value)
        })
        .collect();
    models.sort_by(|a, b| a.0.cmp(&b.0));

    let mut value = serde_json::to_value(provider).unwrap_or(serde_json::Value::Null);
    if let serde_json::Value::Object(map) = &mut value {
        map.insert(
            "models".to_string(),
            serde_json::Value::Array(models.into_iter().map(|(_, v)| v).collect()),
        );
    }
    canonicalize(&value)
}

/// JSON 对象按键排序，数组保持顺序（数组顺序本身有语义）。
fn canonicalize(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), canonicalize(&map[key]));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::PlatformProviderModel;

    fn catalog(pairs: &[(&str, &[&str])]) -> HashMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    #[test]
    fn fingerprint_is_8_hex_chars_and_stable() {
        let a = key_fingerprint("sk-abc");
        assert_eq!(a.len(), 8);
        assert_eq!(a, key_fingerprint("sk-abc"));
        assert_ne!(a, key_fingerprint("sk-abd"));
        assert_eq!(a, key_fingerprint("  sk-abc  "), "应忽略首尾空白");
    }

    #[test]
    fn hash_is_order_independent() {
        let a = catalog(&[("qwen", &["m1", "m2"]), ("deepseek", &["d1"])]);
        let b = catalog(&[("deepseek", &["d1"]), ("qwen", &["m2", "m1"])]);
        let empty = serde_json::json!({});
        let keys = BTreeMap::new();
        assert_eq!(
            model_catalog_hash(&a, &empty, &keys),
            model_catalog_hash(&b, &empty, &keys)
        );
    }

    #[test]
    fn key_rotation_changes_hash() {
        let cat = catalog(&[("qwen", &["m1"])]);
        let empty = serde_json::json!({});
        let mut before = BTreeMap::new();
        before.insert("qwen".to_string(), key_fingerprint("sk-old"));
        let mut after = BTreeMap::new();
        after.insert("qwen".to_string(), key_fingerprint("sk-new"));

        assert_ne!(
            model_catalog_hash(&cat, &empty, &before),
            model_catalog_hash(&cat, &empty, &after),
            "只换 Key 也必须换哈希，否则客户端不会刷新"
        );
    }

    #[test]
    fn tier_change_changes_hash() {
        let cat = catalog(&[("qwen", &["m1"])]);
        let keys = BTreeMap::new();
        let a = serde_json::json!({"agentModeLlm": {"general": {"fast": {"model": "m1"}}}});
        let b = serde_json::json!({"agentModeLlm": {"general": {"fast": {"model": "m2"}}}});
        assert_ne!(
            model_catalog_hash(&cat, &a, &keys),
            model_catalog_hash(&cat, &b, &keys)
        );
    }

    #[test]
    fn tier_key_order_does_not_change_hash() {
        let cat = HashMap::new();
        let keys = BTreeMap::new();
        let a: serde_json::Value =
            serde_json::from_str(r#"{"x":1,"y":2}"#).expect("json");
        let b: serde_json::Value =
            serde_json::from_str(r#"{"y":2,"x":1}"#).expect("json");
        assert_eq!(
            model_catalog_hash(&cat, &a, &keys),
            model_catalog_hash(&cat, &b, &keys)
        );
    }

    #[test]
    fn hash_is_16_hex_chars() {
        let h = model_catalog_hash(&HashMap::new(), &serde_json::Value::Null, &BTreeMap::new());
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    // ---- platform_providers_hash ----

    fn model(name: &str) -> PlatformProviderModel {
        PlatformProviderModel {
            name: name.to_string(),
            model_id: Some("0123456789abcdef0123456789abcdef".to_string()),
            ..Default::default()
        }
    }

    fn provider(id: &str, models: Vec<PlatformProviderModel>) -> PlatformProviderTemplate {
        PlatformProviderTemplate {
            id: id.to_string(),
            name: format!("{id}-name"),
            base_url: format!("https://{id}.example.invalid/v1"),
            models,
            ..Default::default()
        }
    }

    /// 一份「像线上那样」的目录：带模型级参数，供各用例做单点差异。
    fn base_providers() -> Vec<PlatformProviderTemplate> {
        let mut plus = model("qwen3.5-plus");
        plus.supports_vision = Some(true);
        plus.context_budget_tokens = Some(131_072);
        vec![
            provider("qwen", vec![plus, model("qwen3.5-max")]),
            provider("deepseek", vec![model("deepseek-v3")]),
        ]
    }

    fn keys(provider_id: &str, api_key: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        out.insert(provider_id.to_string(), key_fingerprint(api_key));
        out
    }

    #[test]
    fn provider_hash_is_16_hex_chars() {
        let h = platform_providers_hash(&[], &serde_json::Value::Null, &BTreeMap::new());
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn model_id_change_changes_provider_hash() {
        let keys = keys("qwen", "sk-qwen");
        let before = base_providers();
        let mut after = base_providers();
        after[0].models[0].model_id = Some("fedcba9876543210fedcba9876543210".to_string());

        assert_ne!(
            platform_providers_hash(&before, &serde_json::Value::Null, &keys),
            platform_providers_hash(&after, &serde_json::Value::Null, &keys),
            "只改 modelId 也必须换哈希，否则客户端不会重拉，modelId 永远到不了客户端"
        );
    }

    #[test]
    fn capability_change_changes_provider_hash() {
        let keys = keys("qwen", "sk-qwen");
        let before = base_providers();
        let mut after = base_providers();
        after[0].models[0].supports_vision = Some(false);

        assert_ne!(
            platform_providers_hash(&before, &serde_json::Value::Null, &keys),
            platform_providers_hash(&after, &serde_json::Value::Null, &keys),
            "视觉能力变更必须下发"
        );
    }

    #[test]
    fn context_and_thinking_change_changes_provider_hash() {
        let keys = keys("qwen", "sk-qwen");
        let before = base_providers();

        let mut context = base_providers();
        context[0].models[0].context_budget_tokens = Some(32_768);
        assert_ne!(
            platform_providers_hash(&before, &serde_json::Value::Null, &keys),
            platform_providers_hash(&context, &serde_json::Value::Null, &keys),
            "上下文长度变更必须下发"
        );

        let mut thinking = base_providers();
        thinking[0].models[0].enable_thinking = Some(true);
        thinking[0].models[0].thinking_budget = Some(4_096);
        assert_ne!(
            platform_providers_hash(&before, &serde_json::Value::Null, &keys),
            platform_providers_hash(&thinking, &serde_json::Value::Null, &keys),
            "思考参数变更必须下发"
        );

        let mut provider_level = base_providers();
        provider_level[0].thinking_intensity = Some("high".to_string());
        assert_ne!(
            platform_providers_hash(&before, &serde_json::Value::Null, &keys),
            platform_providers_hash(&provider_level, &serde_json::Value::Null, &keys),
            "服务商级默认参数同样参与哈希"
        );
    }

    #[test]
    fn provider_hash_is_order_independent() {
        let keys = keys("qwen", "sk-qwen");
        let forward = base_providers();

        // 服务商顺序反过来、模型顺序也反过来，内容一字不改。
        let mut reversed: Vec<PlatformProviderTemplate> =
            base_providers().into_iter().rev().collect();
        for provider in &mut reversed {
            provider.models.reverse();
        }

        assert_eq!(
            platform_providers_hash(&forward, &serde_json::Value::Null, &keys),
            platform_providers_hash(&reversed, &serde_json::Value::Null, &keys),
            "纯顺序差异不能换哈希，否则每次查询都会触发全量重拉"
        );
    }

    #[test]
    fn key_fingerprint_change_changes_provider_hash() {
        let providers = base_providers();
        assert_ne!(
            platform_providers_hash(
                &providers,
                &serde_json::Value::Null,
                &keys("qwen", "sk-old")
            ),
            platform_providers_hash(
                &providers,
                &serde_json::Value::Null,
                &keys("qwen", "sk-new")
            ),
            "只换 Key 也必须换哈希"
        );
    }

    #[test]
    fn empty_and_single_provider_boundaries() {
        let empty = serde_json::Value::Null;
        let no_keys = BTreeMap::new();

        let zero = platform_providers_hash(&[], &empty, &no_keys);
        assert_eq!(zero.len(), 16);

        let one = platform_providers_hash(&base_providers()[..1], &empty, &no_keys);
        assert_eq!(one.len(), 16);
        assert_ne!(zero, one, "空目录与单服务商不能撞哈希");

        let single_no_models = vec![provider("solo", Vec::new())];
        let h = platform_providers_hash(&single_no_models, &empty, &no_keys);
        assert_eq!(h.len(), 16);
        assert_ne!(h, one, "没有模型的服务商也是不同的目录内容");
    }

    /// 新旧哈希的输出形状相同、内容必然不同：上线后客户端会重拉一次目录。
    #[test]
    fn provider_hash_differs_from_legacy_catalog_hash() {
        let providers = base_providers();
        let keys = keys("qwen", "sk-qwen");
        let mut catalog: HashMap<String, Vec<String>> = HashMap::new();
        catalog.insert(
            "qwen".to_string(),
            vec!["qwen3.5-max".to_string(), "qwen3.5-plus".to_string()],
        );
        catalog.insert("deepseek".to_string(), vec!["deepseek-v3".to_string()]);

        let legacy = model_catalog_hash(&catalog, &serde_json::Value::Null, &keys);
        let current = platform_providers_hash(&providers, &serde_json::Value::Null, &keys);
        assert_eq!(legacy.len(), current.len());
        assert_ne!(
            legacy, current,
            "即使目录同名同序，模型级字段也必须让哈希不同"
        );
    }
}
