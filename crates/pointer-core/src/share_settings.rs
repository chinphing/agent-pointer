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
    user.computer_mouse_fluctuation_percent = share.computer_mouse_fluctuation_percent;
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
/// `agentSkillState` / `globalMcpServers` to their defaults, because the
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
    to.agent_skill_state = from.agent_skill_state.clone();
    to.global_mcp_servers = from.global_mcp_servers.clone();
}

/// **唯一判据**：这个服务商是不是「平台副本」。
///
/// 两条任一成立即算：
/// 1. `source = platform` —— 平台层注入的运行时副本；
/// 2. id 落在平台已知集合里 —— 老 share / 老用户层里的平台数据快照，即使它被
///    标成了 `source = user`（这正是 dev 环境那套 `deepseek` / `qwen` 的来源）。
///
/// 平台集合为空（standalone、还没登录过）时只剩第 1 条：绝不因为「平台没有」
/// 就把用户自建的服务商判成副本删掉。
///
/// 迁移、保存、存量清理三处都只调这一个函数，不再各写一套判据。
pub fn is_platform_provider_copy(
    provider: &crate::models::ProviderConfig,
    platform_ids: &std::collections::HashSet<String>,
) -> bool {
    provider.source.as_deref() == Some("platform") || platform_ids.contains(provider.id.trim())
}

/// 旧 share 的服务商按判据分成两份：可继承的（平台没有的）与被丢弃的平台副本。
#[derive(Debug, Default)]
pub struct LegacyShareOwnership {
    /// 真正的用户自建服务商：要并入用户层。
    pub inherited: Vec<crate::models::ProviderConfig>,
    /// 平台数据的旧副本：直接丢弃（平台层会重新下发）。
    pub discarded: Vec<String>,
}

/// 旧 share 把 `providers` / `active_provider_id` / `model` 当共享字段。
///
/// 新口径下 share 只管组织策略：读盘时把这三项**取出来**，但只有平台没有的
/// 服务商才交给用户层继承；与平台同 id 的一律丢弃（那是平台数据的老快照，
/// 搬进用户层只会多一套同名）。
///
/// 返回的服务商必须由调用方落盘到用户层，否则就是丢配置。
pub fn take_legacy_provider_ownership(
    share: &mut UserSettings,
    platform_ids: &std::collections::HashSet<String>,
) -> LegacyShareOwnership {
    let mut ownership = LegacyShareOwnership::default();
    for mut provider in share.providers.drain(..) {
        if is_platform_provider_copy(&provider, platform_ids) {
            ownership.discarded.push(provider.id.trim().to_string());
            continue;
        }
        provider.source = Some("user".into());
        ownership.inherited.push(provider);
    }
    share.active_provider_id.clear();
    share.model.clear();
    ownership
}

/// 清掉用户层里的平台副本（存量污染）；返回被删掉的 id。
///
/// 判据与迁移、保存同一个：与平台同 id 的都不算用户自建。
pub fn purge_platform_provider_copies(
    user: &mut UserSettings,
    platform_ids: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut removed = Vec::new();
    user.providers.retain(|provider| {
        if is_platform_provider_copy(provider, platform_ids) {
            if !provider.api_key.trim().is_empty() {
                // 平台副本里带着密钥：删掉是刻意的（平台层才是权威），但要留痕，
                // 否则用户会以为「我填过 key，怎么没了」却查不到原因。
                log::warn!(
                    "share-settings: 丢弃平台副本 {} 时带着密钥（平台同 id，以平台层为准）",
                    provider.id
                );
            }
            removed.push(provider.id.trim().to_string());
            false
        } else {
            true
        }
    });
    removed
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
        let mut full = UserSettings {
            model: "gpt-test".into(),
            ..Default::default()
        };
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
        let mut existing = UserSettings {
            temperature: 0.3,
            ..Default::default()
        };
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
        let existing = UserSettings {
            temperature: 0.3,
            ..Default::default()
        };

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

        let mut user = UserSettings {
            active_provider_id: "platform-llm".into(),
            ..Default::default()
        };
        user.model = "platform-model".into();

        apply_share_onto_user(&mut user, &share);
        assert_eq!(user.model, "platform-model", "share 的旧 model 不得覆盖");
        assert_eq!(user.active_provider_id, "platform-llm");
        assert!(user.providers.is_empty(), "share 的旧 providers 不得覆盖");
    }

    fn platform_ids(ids: &[&str]) -> std::collections::HashSet<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    /// 幂等：交权 + 并入用户层跑两次结果一致（平台没有这些 id，全部该留）。
    #[test]
    fn provider_ownership_handoff_is_idempotent() {
        let ids = platform_ids(&[]);
        let mut share = UserSettings::default();
        share.providers.push(provider("custom-a", "sk-legacy"));
        share.active_provider_id = "custom-a".into();
        share.model = "m".into();

        let mut user = UserSettings::default();
        let first = take_legacy_provider_ownership(&mut share, &ids);
        assert_eq!(first.inherited.len(), 1);
        assert!(first.discarded.is_empty());
        assert!(absorb_providers_into_user(&mut user, first.inherited));
        let after_first = serde_json::to_value(&user).unwrap();

        // 第二次：share 已经空了，用户层不该再变。
        let second = take_legacy_provider_ownership(&mut share, &ids);
        assert!(second.inherited.is_empty());
        assert!(!absorb_providers_into_user(&mut user, second.inherited));
        assert_eq!(serde_json::to_value(&user).unwrap(), after_first);
        assert_eq!(user.providers[0].api_key, "sk-legacy");
    }

    /// 守卫 1：与平台同 id 的服务商是平台数据的老快照 —— 丢弃，不并入用户层。
    #[test]
    fn platform_same_id_providers_are_discarded_from_legacy_share() {
        let ids = platform_ids(&["deepseek", "qwen"]);
        let mut share = UserSettings::default();
        share.providers.push(provider("deepseek", "sk-old"));
        share.providers.push(provider("qwen", "sk-old"));
        share.providers.push(provider("custom-a", "sk-mine"));
        share.active_provider_id = "deepseek".into();
        share.model = "deepseek-chat".into();

        let ownership = take_legacy_provider_ownership(&mut share, &ids);
        assert_eq!(
            ownership.discarded,
            vec!["deepseek".to_string(), "qwen".to_string()],
            "平台同 id 的一个都不能留"
        );
        assert_eq!(ownership.inherited.len(), 1, "只有自建的进用户层");
        assert_eq!(ownership.inherited[0].id, "custom-a");

        let mut user = UserSettings::default();
        assert!(absorb_providers_into_user(&mut user, ownership.inherited));
        assert!(
            !user
                .providers
                .iter()
                .any(|p| ids.contains(p.id.as_str())),
            "迁移后用户层不得含任何平台 id: {:?}",
            user.providers.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        );
        assert!(share.providers.is_empty());
    }

    /// 守卫 2：平台没有的自建服务商仍然被保留（判据不能误伤）。
    #[test]
    fn user_built_providers_survive_the_criterion() {
        let ids = platform_ids(&["deepseek", "qwen"]);
        let mut user = UserSettings::default();
        user.providers.push(provider("deepseek", "sk-old"));
        user.providers.push(provider("my-vllm", "sk-mine"));

        let removed = purge_platform_provider_copies(&mut user, &ids);
        assert_eq!(removed, vec!["deepseek".to_string()]);
        assert_eq!(user.providers.len(), 1);
        assert_eq!(user.providers[0].id, "my-vllm");
        assert_eq!(user.providers[0].api_key, "sk-mine");
    }

    /// 守卫 3：清理幂等 —— 跑两次结果一致，第二次什么都不动。
    #[test]
    fn platform_copy_purge_is_idempotent() {
        let ids = platform_ids(&["deepseek", "qwen"]);
        let mut user = UserSettings::default();
        user.providers.push(provider("deepseek", "sk-old"));
        user.providers.push(provider("my-vllm", "sk-mine"));

        let first = purge_platform_provider_copies(&mut user, &ids);
        assert_eq!(first.len(), 1);
        let snapshot = serde_json::to_value(&user).unwrap();
        let second = purge_platform_provider_copies(&mut user, &ids);
        assert!(second.is_empty(), "第二次不该再删东西");
        assert_eq!(serde_json::to_value(&user).unwrap(), snapshot);
    }

    /// 守卫 4：平台目录为空（standalone）时，share 的服务商照常并入 ——
    /// 不能因为「平台没有」就当成副本删掉。
    #[test]
    fn empty_platform_set_keeps_every_share_provider() {
        let ids = platform_ids(&[]);
        let mut share = UserSettings::default();
        share.providers.push(provider("deepseek", "sk-legacy"));
        share.providers.push(provider("custom-a", "sk-mine"));
        // `source=platform` 的运行时副本仍然不继承（它不是用户的东西）。
        let mut runtime_copy = provider("qwen", "sk-platform");
        runtime_copy.source = Some("platform".into());
        share.providers.push(runtime_copy);

        let ownership = take_legacy_provider_ownership(&mut share, &ids);
        let kept: Vec<&str> = ownership
            .inherited
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(kept, vec!["deepseek", "custom-a"], "平台集合为空时不能误删");
        assert_eq!(ownership.discarded, vec!["qwen".to_string()]);
    }

    /// 个人层：只带 `theme` 的 payload 不得重置 locale / 技能 / MCP。
    #[test]
    fn personal_merge_keeps_fields_absent_from_payload() {
        let mut existing = UserSettings {
            theme: "dark".into(),
            ..Default::default()
        };
        existing.ui_locale = "zh-CN".into();
        existing.user_nickname = Some("阿伟".into());
        existing.agent_skill_state.insert(
            "general".into(),
            std::collections::BTreeMap::from([(
                "docx".into(),
                crate::models::SkillToggle::On,
            )]),
        );

        let payload = serde_json::json!({ "theme": "light" });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let personal = merge_personal_slice(&existing, &incoming, &keys);
        assert_eq!(personal.theme, "light");
        assert_eq!(personal.ui_locale, "zh-CN");
        assert_eq!(personal.user_nickname.as_deref(), Some("阿伟"));
        assert_eq!(
            personal
                .agent_skill_state
                .get("general")
                .and_then(|toggles| toggles.get("docx")),
            Some(&crate::models::SkillToggle::On)
        );
        // 只取个人层：共享 / 特权字段仍是默认值。
        assert!(personal.providers.is_empty());
        assert!(!personal.debug_dump_llm_prompts);
    }

    /// 个人层：显式空值必须清得掉，其它字段不受影响。
    #[test]
    fn personal_merge_honours_explicit_empty_skill_state() {
        let mut existing = UserSettings {
            ui_locale: "zh-CN".into(),
            ..Default::default()
        };
        existing.agent_skill_state.insert(
            "general".into(),
            std::collections::BTreeMap::from([(
                "pdf".into(),
                crate::models::SkillToggle::On,
            )]),
        );

        let payload = serde_json::json!({ "agentSkillState": {} });
        let incoming: UserSettings = serde_json::from_value(payload.clone()).unwrap();
        let keys = payload_keys(&payload);

        let personal = merge_personal_slice(&existing, &incoming, &keys);
        assert!(
            personal.agent_skill_state.is_empty(),
            "显式空对象必须能清空开关表"
        );
        assert_eq!(personal.ui_locale, "zh-CN");
    }

    #[test]
    fn mouse_fluctuation_percent_is_share_owned() {
        let full = UserSettings {
            computer_mouse_fluctuation_percent: 7.5,
            ..Default::default()
        };

        let share = extract_share_slice(&full);
        assert_eq!(share.computer_mouse_fluctuation_percent, 7.5);

        let mut user = UserSettings::default();
        apply_share_onto_user(&mut user, &share);
        assert_eq!(user.computer_mouse_fluctuation_percent, 7.5);

        clear_share_fields(&mut user);
        assert_eq!(
            user.computer_mouse_fluctuation_percent,
            crate::models::DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT
        );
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
