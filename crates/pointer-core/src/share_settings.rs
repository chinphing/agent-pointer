//! Shared vs per-user settings split.
//!
//! - **share** (`share_settings.json`): org-wide fields (providers/keys, model,
//!   generation/execution, desktop experience, parallel caps). Admin write only.
//! - **user** (per-home `.pointer/settings.json`): personal prefs + MCP/skills.
//! - **privileged** (same user file / `runtime.json` for terminal env): debug
//!   toggles + `terminalEnvOverrides`. Admin UI/write of *own* user file only.
//!
//! API still speaks a single [`UserSettings`] blob: load overlays share onto the
//! user slice; save splits by role.

use crate::models::UserSettings;

/// Overlay every share-owned field from `share` onto `user` (in place).
///
/// **share 只管组织策略**：服务商与「当前模型」属于平台层 / 用户层，
/// 这里不再覆盖 `providers` / `active_provider_id` / `model`。
pub fn apply_share_onto_user(user: &mut UserSettings, share: &UserSettings) {
    user.temperature = share.temperature;
    user.max_tokens = share.max_tokens;
    user.tool_approval_mode = share.tool_approval_mode.clone();
    user.lead_agent_id = share.lead_agent_id.clone();
    user.context_compression_enabled = share.context_compression_enabled;
    user.context_budget_tokens = share.context_budget_tokens;
    user.context_keep_recent_user_turns = share.context_keep_recent_user_turns;
    user.context_summary_max_tokens = share.context_summary_max_tokens;
    user.max_tool_rounds = share.max_tool_rounds;
    user.file_read_max_bytes = share.file_read_max_bytes;
    user.file_line_max_bytes = share.file_line_max_bytes;
    user.file_grep_max_results = share.file_grep_max_results;
    user.terminal_output_max_bytes = share.terminal_output_max_bytes;
    user.terminal_timeout_seconds = share.terminal_timeout_seconds;
    user.terminal_max_wall_hours = share.terminal_max_wall_hours;
    user.attachment_upload_max_bytes = share.attachment_upload_max_bytes;
    user.max_sub_agent_tool_rounds = share.max_sub_agent_tool_rounds;
    user.max_sub_agent_spawn_depth = share.max_sub_agent_spawn_depth;
    user.max_children_per_agent = share.max_children_per_agent;
    user.memory_enabled = share.memory_enabled;
    user.user_profile_enabled = share.user_profile_enabled;
    user.user_coding_rules = share.user_coding_rules.clone();
    user.memory_char_limit = share.memory_char_limit;
    user.user_char_limit = share.user_char_limit;
    user.memory_nudge_interval = share.memory_nudge_interval;
    user.background_review_enabled = share.background_review_enabled;
    user.skill_creation_nudge_interval = share.skill_creation_nudge_interval;
    user.curator_enabled = share.curator_enabled;
    user.curator_idle_hours = share.curator_idle_hours;
    user.curator_interval_days = share.curator_interval_days;
    user.computer_auto_compact = share.computer_auto_compact;
    user.collapse_process_by_default = share.collapse_process_by_default;
    user.show_turn_file_changes = share.show_turn_file_changes;
    user.task_board_show_child_boards = share.task_board_show_child_boards;
    user.user_dynamic_inject_enabled = share.user_dynamic_inject_enabled;
    user.agent_default_models = share.agent_default_models.clone();
    user.agent_task_board_history_trim = share.agent_task_board_history_trim.clone();
    user.computer_human_like = share.computer_human_like;
    user.computer_delegation = share.computer_delegation.clone();
    user.computer_show_monitor_picker = share.computer_show_monitor_picker;
    user.computer_auto_switch_monitor = share.computer_auto_switch_monitor;
    user.computer_paste_restore_delay_ms = share.computer_paste_restore_delay_ms;
    user.agent_ui_overrides = share.agent_ui_overrides.clone();
    user.web_search_model = share.web_search_model.clone();
    user.media_model_overrides = share.media_model_overrides.clone();
    user.agent_performance_modes = share.agent_performance_modes.clone();
    user.media_understanding = share.media_understanding.clone();
    user.web_search_llm = share.web_search_llm.clone();
    user.computer_pipeline_llm = share.computer_pipeline_llm.clone();
    user.agent_mode_llm = share.agent_mode_llm.clone();
    user.max_parallel_tool_calls = share.max_parallel_tool_calls;
    user.max_parallel_sub_agents = share.max_parallel_sub_agents;
    user.max_parallel_media_jobs = share.max_parallel_media_jobs;
    user.max_concurrent_runs = share.max_concurrent_runs;
    user.parallel_tool_execution_enabled = share.parallel_tool_execution_enabled;
}

/// Copy share-owned fields from `from` into a fresh defaults-based share blob.
pub fn extract_share_slice(from: &UserSettings) -> UserSettings {
    let mut share = UserSettings::default();
    apply_share_onto_user(&mut share, from);
    share
}

/// Merge the share-owned slice of `incoming` into `existing_share`, honouring
/// **which keys the caller actually sent**.
///
/// `payload_keys` holds the top-level keys of the raw request body. A
/// share-owned field is replaced only when its key appears in the payload, so an
/// explicit `[]` / `null` / `""` still clears it, while an omitted key keeps the
/// stored value.
///
/// Without this, `PUT {"theme":"dark"}` from an admin would overwrite the
/// org-wide providers with the defaults produced by deserialization, and every
/// user would immediately see "no API key configured".
pub fn merge_share_slice(
    existing_share: &UserSettings,
    incoming: &UserSettings,
    payload_keys: &std::collections::HashSet<String>,
) -> UserSettings {
    merge_by_presence(existing_share, incoming, payload_keys, extract_share_slice)
}

/// Merge the **personal** slice of `incoming` into `existing_user`, with the same
/// presence semantics as [`merge_share_slice`].
///
/// `PUT {"theme":"light"}` used to reset `uiLocale` / `enabledSkillIds` /
/// `agentSkillOverrides` / `globalMcpServers` to their defaults, because the
/// deserialized `incoming` carries a default for every omitted key. Here an
/// omitted key keeps the stored value, while an explicit `[]` / `null` / `""`
/// still clears the field.
pub fn merge_personal_slice(
    existing_user: &UserSettings,
    incoming: &UserSettings,
    payload_keys: &std::collections::HashSet<String>,
) -> UserSettings {
    merge_by_presence(existing_user, incoming, payload_keys, extract_personal_slice)
}

/// Personal (non-privileged) slice of `from`; share / privileged fields stay default.
pub fn extract_personal_slice(from: &UserSettings) -> UserSettings {
    let mut slice = UserSettings::default();
    copy_personal_fields(from, &mut slice);
    slice
}

/// Presence merge: a field replaces the stored value only when its JSON key
/// appears in the request body; otherwise `existing` wins. The merged blob is
/// then reduced by `extract` to the layer being written.
fn merge_by_presence(
    existing: &UserSettings,
    incoming: &UserSettings,
    payload_keys: &std::collections::HashSet<String>,
    extract: fn(&UserSettings) -> UserSettings,
) -> UserSettings {
    let (Ok(serde_json::Value::Object(mut merged)), Ok(serde_json::Value::Object(sent))) = (
        serde_json::to_value(existing),
        serde_json::to_value(incoming),
    ) else {
        return extract(incoming);
    };
    for (key, value) in sent {
        if payload_keys.contains(&key) {
            merged.insert(key, value);
        }
    }
    match serde_json::from_value::<UserSettings>(serde_json::Value::Object(merged)) {
        Ok(merged) => extract(&merged),
        Err(err) => {
            log::warn!(
                "settings: presence merge failed ({err}); falling back to full payload slice"
            );
            extract(incoming)
        }
    }
}

/// Clear share-owned fields on a user blob before persisting the per-user file.
pub fn clear_share_fields(user: &mut UserSettings) {
    let defaults = UserSettings::default();
    apply_share_onto_user(user, &defaults);
    user.user_coding_rules.clear();
    user.agent_ui_overrides.clear();
    user.agent_default_models.clear();
    user.agent_task_board_history_trim.clear();
    user.agent_performance_modes.clear();
    user.media_understanding.clear();
    user.agent_mode_llm.clear();
    user.max_parallel_tool_calls = None;
    user.max_parallel_sub_agents = None;
    user.max_parallel_media_jobs = None;
}

/// Privileged user-level fields (admin-only UI/write of own user file).
pub fn copy_privileged_fields(from: &UserSettings, to: &mut UserSettings) {
    to.raw_content_view_enabled = from.raw_content_view_enabled;
    to.debug_dump_llm_prompts = from.debug_dump_llm_prompts;
    to.debug_menus_enabled = from.debug_menus_enabled;
    to.debug_save_computer_captures = from.debug_save_computer_captures;
    to.terminal_env_overrides = from.terminal_env_overrides.clone();
}

pub fn clear_privileged_fields(user: &mut UserSettings) {
    let d = UserSettings::default();
    user.raw_content_view_enabled = d.raw_content_view_enabled;
    user.debug_dump_llm_prompts = d.debug_dump_llm_prompts;
    user.debug_menus_enabled = d.debug_menus_enabled;
    user.debug_save_computer_captures = false;
    user.terminal_env_overrides.clear();
}

/// Personal (non-privileged) user fields that any logged-in user may write.
pub fn copy_personal_fields(from: &UserSettings, to: &mut UserSettings) {
    to.theme = from.theme.clone();
    to.ui_locale = from.ui_locale.clone();
    to.user_nickname = from.user_nickname.clone();
    to.play_sound_on_finish = from.play_sound_on_finish;
    to.enabled_skill_ids = from.enabled_skill_ids.clone();
    to.agent_skill_overrides = from.agent_skill_overrides.clone();
    to.global_mcp_servers = from.global_mcp_servers.clone();
}

/// 旧 share 把 `providers` / `active_provider_id` / `model` 当共享字段。
///
/// 新口径下 share 只管组织策略：读盘时把这三项**取出来**（不是静默丢掉），
/// 交给用户层继承。返回的服务商必须由调用方落盘到用户层，否则就是丢配置。
///
/// `source=platform` 的副本不继承：那是平台层的历史残留，重新登录会再下发。
pub fn take_legacy_provider_ownership(share: &mut UserSettings) -> Vec<crate::models::ProviderConfig> {
    let mut inherited: Vec<crate::models::ProviderConfig> = share
        .providers
        .drain(..)
        .filter(|p| p.source.as_deref() != Some("platform"))
        .collect();
    for provider in &mut inherited {
        provider.source = Some("user".into());
    }
    share.active_provider_id.clear();
    share.model.clear();
    inherited
}

/// 把继承来的服务商并进用户层：同 id 已存在时保留有密钥的那一份。
///
/// 返回是否真的改动了用户层（决定要不要落盘）。
pub fn absorb_providers_into_user(
    user: &mut UserSettings,
    inherited: Vec<crate::models::ProviderConfig>,
) -> bool {
    let mut changed = false;
    for mut provider in inherited {
        provider.source = Some("user".into());
        match user.providers.iter_mut().find(|p| p.id == provider.id) {
            Some(existing) => {
                if existing.api_key.trim().is_empty() && !provider.api_key.trim().is_empty() {
                    existing.api_key = provider.api_key;
                    changed = true;
                }
                if existing.models.is_empty() && !provider.models.is_empty() {
                    existing.models = provider.models;
                    changed = true;
                }
            }
            None => {
                user.providers.push(provider);
                changed = true;
            }
        }
    }
    changed
}

/// Whether `share` still looks like the legacy shape (it carried providers).
///
/// 迁移后恒为 `false`：providers 不再属于共享层。保留它是为了老文件 / 老测试的
/// 可读性，新代码判断「共享层是否已建立」用 `storage::share_settings_seeded()`。
pub fn share_looks_seeded(share: &UserSettings) -> bool {
    !share.providers.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// share 只管组织策略：`providers` / `activeProviderId` / `model` 不进共享层。
    #[test]
    fn share_slice_no_longer_owns_providers_or_model() {
        let mut full = UserSettings::default();
        full.model = "gpt-test".into();
        full.active_provider_id = "p1".into();
        full.theme = "dark".into();
        full.temperature = 0.42;
        full.user_coding_rules = "org-rule".into();
        full.debug_dump_llm_prompts = true;
        full.providers.push(provider("p1", "sk-user"));

        let share = extract_share_slice(&full);
        // 服务商与当前模型属于平台层 / 用户层，共享层不再持有。
        assert!(share.providers.is_empty());
        assert!(share.active_provider_id.is_empty());
        assert!(share.model.is_empty());
        // 组织策略照旧。
        assert_eq!(share.temperature, 0.42);
        assert_eq!(share.user_coding_rules, "org-rule");

        let mut user_only = full.clone();
        clear_share_fields(&mut user_only);
        // 用户自己的服务商留在用户层（不能因为「曾经是共享字段」被清掉）。
        assert_eq!(user_only.providers.len(), 1);
        assert_eq!(user_only.providers[0].id, "p1");
        assert_eq!(user_only.theme, "dark");
        assert!(user_only.debug_dump_llm_prompts);

        let mut merged = user_only;
        apply_share_onto_user(&mut merged, &share);
        assert_eq!(merged.temperature, 0.42);
        assert_eq!(merged.providers.len(), 1, "共享层覆盖不得动用户的服务商");
        assert_eq!(merged.theme, "dark");
    }

    /// 管理员只带 `theme` 的 payload：组织策略原样保留，服务商不进共享层。
    #[test]
    fn merge_keeps_share_policy_absent_from_payload() {
        let mut existing = UserSettings::default();
        existing.temperature = 0.3;
        existing.user_coding_rules = "org-rule".into();
        existing.providers.push(provider("deepseek", "sk-org"));
        existing.active_provider_id = "deepseek".into();
        existing.model = "deepseek-chat".into();

        let payload = serde_json::json!({ "theme": "dark" });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let share = merge_share_slice(&existing, &incoming, &keys);
        assert_eq!(share.temperature, 0.3);
        assert_eq!(share.user_coding_rules, "org-rule");
        assert!(share.providers.is_empty());
        assert!(share.active_provider_id.is_empty());
        assert!(share.model.is_empty());
    }

    /// 就算 payload 带 `providers` / `model`，共享层也一律忽略。
    ///
    /// 这是「share 只管组织策略」的硬约束：谁能写服务商只取决于它属于平台还是用户。
    #[test]
    fn share_ignores_providers_and_model_from_payload() {
        let mut existing = UserSettings::default();
        existing.temperature = 0.3;

        let payload = serde_json::json!({
            "providers": [{
                "id": "qwen",
                "name": "qwen",
                "baseUrl": "https://qwen.example.com/v1",
                "apiKey": "sk-new",
                "models": ["qwen-plus"]
            }],
            "activeProviderId": "qwen",
            "model": "qwen-plus"
        });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let share = merge_share_slice(&existing, &incoming, &keys);
        assert!(share.providers.is_empty(), "共享层不得再存服务商");
        assert!(share.active_provider_id.is_empty());
        assert!(share.model.is_empty());
        // 未提供的组织策略仍然保留。
        assert_eq!(share.temperature, 0.3);
    }

    /// 必测 3：share 里存着旧 `qwen-plus`，最终生效模型仍是平台/用户层的那个。
    #[test]
    fn legacy_share_model_never_overrides_the_effective_model() {
        let mut share = UserSettings::default();
        share.providers.push(provider("qwen", "sk-share"));
        share.active_provider_id = "qwen".into();
        share.model = "qwen-plus".into();

        let mut user = UserSettings::default();
        user.active_provider_id = "platform-llm".into();
        user.model = "platform-model".into();

        apply_share_onto_user(&mut user, &share);
        assert_eq!(user.model, "platform-model", "share 的旧 model 不得覆盖");
        assert_eq!(user.active_provider_id, "platform-llm");
        assert!(user.providers.is_empty(), "share 的旧 providers 不得覆盖");
    }

    /// 必测 5（纯函数部分）：交权 + 并入用户层跑两次结果一致。
    #[test]
    fn provider_ownership_handoff_is_idempotent() {
        let mut share = UserSettings::default();
        share.providers.push(provider("deepseek", "sk-legacy"));
        share.active_provider_id = "deepseek".into();
        share.model = "deepseek-chat".into();

        let mut user = UserSettings::default();
        let first = take_legacy_provider_ownership(&mut share);
        assert!(absorb_providers_into_user(&mut user, first));
        let after_first = serde_json::to_value(&user).unwrap();

        // 第二次：share 已经空了，用户层不该再变。
        let second = take_legacy_provider_ownership(&mut share);
        assert!(!absorb_providers_into_user(&mut user, second));
        assert_eq!(serde_json::to_value(&user).unwrap(), after_first);
        assert_eq!(user.providers.len(), 1);
        assert_eq!(user.providers[0].api_key, "sk-legacy");
    }

    #[test]
    fn legacy_share_providers_are_handed_to_user_layer() {
        let mut share = UserSettings::default();
        share.providers.push(provider("deepseek", "sk-legacy"));
        let mut platform_copy = provider("qwen", "sk-platform");
        platform_copy.source = Some("platform".into());
        share.providers.push(platform_copy);
        share.active_provider_id = "deepseek".into();
        share.model = "deepseek-chat".into();

        let inherited = take_legacy_provider_ownership(&mut share);
        assert_eq!(inherited.len(), 1, "只继承非平台服务商");
        assert_eq!(inherited[0].id, "deepseek");
        assert_eq!(inherited[0].source.as_deref(), Some("user"));
        assert!(share.providers.is_empty());
        assert!(share.active_provider_id.is_empty());
        assert!(share.model.is_empty());

        let mut user = UserSettings::default();
        assert!(absorb_providers_into_user(&mut user, inherited));
        assert_eq!(user.providers.len(), 1);
        assert_eq!(user.providers[0].api_key, "sk-legacy");

        // 幂等：再继承一次没有东西可搬。
        assert!(take_legacy_provider_ownership(&mut share).is_empty());
        assert!(!absorb_providers_into_user(&mut user, Vec::new()));
    }

    /// 个人层：只带 `theme` 的 payload 不得重置 locale / 技能 / MCP。
    #[test]
    fn personal_merge_keeps_fields_absent_from_payload() {
        let mut existing = UserSettings::default();
        existing.theme = "dark".into();
        existing.ui_locale = "zh-CN".into();
        existing.user_nickname = Some("阿伟".into());
        existing.enabled_skill_ids = vec!["pdf".into()];
        existing
            .agent_skill_overrides
            .insert("general".into(), vec!["docx".into()]);

        let payload = serde_json::json!({ "theme": "light" });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let personal = merge_personal_slice(&existing, &incoming, &keys);
        assert_eq!(personal.theme, "light");
        assert_eq!(personal.ui_locale, "zh-CN");
        assert_eq!(personal.user_nickname.as_deref(), Some("阿伟"));
        assert_eq!(personal.enabled_skill_ids, vec!["pdf".to_string()]);
        assert_eq!(
            personal.agent_skill_overrides.get("general"),
            Some(&vec!["docx".to_string()])
        );
        // 只取个人层：共享 / 特权字段仍是默认值。
        assert!(personal.providers.is_empty());
        assert!(!personal.debug_dump_llm_prompts);
    }

    /// 个人层：显式 `"enabledSkillIds": []` 必须清得掉，其它字段不受影响。
    #[test]
    fn personal_merge_honours_explicit_empty_skills() {
        let mut existing = UserSettings::default();
        existing.ui_locale = "zh-CN".into();
        existing.enabled_skill_ids = vec!["pdf".into()];

        let payload = serde_json::json!({ "enabledSkillIds": [] });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let personal = merge_personal_slice(&existing, &incoming, &keys);
        assert!(personal.enabled_skill_ids.is_empty());
        assert_eq!(personal.ui_locale, "zh-CN");
    }

    fn payload_keys(payload: &serde_json::Value) -> std::collections::HashSet<String> {
        payload
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn provider(id: &str, api_key: &str) -> crate::models::ProviderConfig {
        crate::models::ProviderConfig {
            id: id.into(),
            name: id.into(),
            base_url: format!("https://{id}.example.com/v1"),
            api_key: api_key.into(),
            models: vec!["m".into()],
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
            source: Some("user".into()),
        }
    }
}
