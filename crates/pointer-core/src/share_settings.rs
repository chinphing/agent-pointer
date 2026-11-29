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
pub fn apply_share_onto_user(user: &mut UserSettings, share: &UserSettings) {
    user.providers = share.providers.clone();
    user.active_provider_id = share.active_provider_id.clone();
    user.model = share.model.clone();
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
    user.providers.clear();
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

/// Whether `share` looks seeded (has at least one provider or a non-default model id).
pub fn share_looks_seeded(share: &UserSettings) -> bool {
    !share.providers.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_share_overlay_clears_from_user_file_slice() {
        let mut full = UserSettings::default();
        full.model = "gpt-test".into();
        full.theme = "dark".into();
        full.debug_dump_llm_prompts = true;
        full.providers.push(crate::models::ProviderConfig {
            id: "p1".into(),
            name: "P1".into(),
            base_url: "https://example.test".into(),
            api_key: String::new(),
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
        });

        let share = extract_share_slice(&full);
        assert_eq!(share.model, "gpt-test");
        assert_eq!(share.providers.len(), 1);

        let mut user_only = full.clone();
        clear_share_fields(&mut user_only);
        assert!(user_only.providers.is_empty());
        assert_eq!(user_only.theme, "dark");
        assert!(user_only.debug_dump_llm_prompts);

        let mut merged = user_only;
        apply_share_onto_user(&mut merged, &share);
        assert_eq!(merged.model, "gpt-test");
        assert_eq!(merged.providers.len(), 1);
        assert_eq!(merged.theme, "dark");
    }

    /// 管理员只带 `theme` 的 payload（前端/脚本部分字段保存）：
    /// 共享层 provider / model / activeProviderId 必须原样保留。
    #[test]
    fn merge_keeps_share_fields_absent_from_payload() {
        let mut existing = UserSettings::default();
        existing.providers.push(provider("deepseek", "sk-org"));
        existing.active_provider_id = "deepseek".into();
        existing.model = "deepseek-chat".into();

        let payload = serde_json::json!({ "theme": "dark" });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let share = merge_share_slice(&existing, &incoming, &keys);
        assert_eq!(share.providers.len(), 1);
        assert_eq!(share.providers[0].id, "deepseek");
        assert_eq!(share.providers[0].api_key, "sk-org");
        assert_eq!(share.active_provider_id, "deepseek");
        assert_eq!(share.model, "deepseek-chat");
    }

    /// 显式 `"providers": []` 是用户主动清空 —— 必须清得掉，不能被当成「没提供」。
    #[test]
    fn merge_honours_explicit_empty_providers() {
        let mut existing = UserSettings::default();
        existing.providers.push(provider("deepseek", "sk-org"));
        existing.active_provider_id = "deepseek".into();

        let payload = serde_json::json!({ "providers": [] });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let share = merge_share_slice(&existing, &incoming, &keys);
        assert!(share.providers.is_empty());
        // 未提供的字段仍然保留。
        assert_eq!(share.active_provider_id, "deepseek");
    }

    /// 完整 providers payload：正常替换（含显式空串 key，由调用方回填后再落盘）。
    #[test]
    fn merge_replaces_providers_when_payload_carries_them() {
        let mut existing = UserSettings::default();
        existing.providers.push(provider("deepseek", "sk-org"));
        existing.model = "deepseek-chat".into();

        let payload = serde_json::json!({
            "providers": [{
                "id": "qwen",
                "name": "qwen",
                "baseUrl": "https://qwen.example.com/v1",
                "apiKey": "sk-new",
                "models": ["qwen-plus"]
            }],
            "model": "qwen-plus"
        });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let share = merge_share_slice(&existing, &incoming, &keys);
        assert_eq!(share.providers.len(), 1);
        assert_eq!(share.providers[0].id, "qwen");
        assert_eq!(share.providers[0].api_key, "sk-new");
        assert_eq!(share.model, "qwen-plus");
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
