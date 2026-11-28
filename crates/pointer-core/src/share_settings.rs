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
}
