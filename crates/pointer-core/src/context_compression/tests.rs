use super::budget::*;
use super::precompress::*;
use super::summary::*;
use super::*;
use crate::agent_instance_scope::AgentInstanceScope;
use crate::message_context::find_split_at_user_boundary;
use crate::models::{ChatMessage, Role};

fn u(s: &str) -> ChatMessage {
    ChatMessage {
        turn_elapsed_ms: None,
        id: "u".into(),
        role: Role::User,
        content: s.into(),
        status: "done".into(),
        created_at: 0,
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        error_message: None,
        reasoning: None,
        thoughts: None,
        headline: None,
        raw_content: None,
        tool_raw_output: None,
        agent_id: None,
        agent_instance_id: None,
        agent_name: None,
        agent_trace: None,
        image_slot_labels: None,
        images_base64: None,
        computer_round_screen_rel_path: None,
        ui_bindings: None,
        context_state: None,
        attachments: None,
        anchor_message_id: None,
        trace_id: None,
        task_id: None,
        spawn_depth: None,
        agent_chain: None,
    }
}

#[test]
fn split_keeps_last_n_users() {
    let msgs = vec![u("a"), u("b"), u("c")];
    assert_eq!(find_split_at_user_boundary(&msgs, 1), 2);
    assert_eq!(find_split_at_user_boundary(&msgs, 2), 1);
    assert_eq!(find_split_at_user_boundary(&msgs, 3), 0);
}

#[test]
fn split_fewer_users_than_keep_returns_zero() {
    let msgs = vec![u("only")];
    assert_eq!(find_split_at_user_boundary(&msgs, 2), 0);
}

#[test]
fn compressed_prefix_excludes_old_summaries_and_regular_messages() {
    let mut old_summary = u(&format!("{SUMMARY_PREFIX_BUDGET}\nold summary"));
    old_summary.id = "old-summary".into();
    let mut regular = u("regular history");
    regular.id = "regular".into();
    let ids = mark_compressed_prefix_excluded(std::slice::from_mut(&mut old_summary));
    assert_eq!(ids, vec!["old-summary"]);
    assert!(!crate::message_context::is_context_included(&old_summary));

    let ids = mark_compressed_prefix_excluded(std::slice::from_mut(&mut regular));
    assert_eq!(ids, vec!["regular"]);
    assert!(!crate::message_context::is_context_included(&regular));
}

#[test]
fn sub_agent_ui_context_carries_agent_fields() {
    let ui = CompressionUiContext::sub_agent(
        AgentInstanceScope::new("test-run", "conv", "explore"),
        "msg_1",
        "explore",
        "Explore Agent",
        "task_a",
    );
    assert_eq!(ui.scope, CompressionScope::SubAgent);
    assert_eq!(ui.sub_agent_id.as_deref(), Some("explore"));
    assert_eq!(ui.task_id.as_deref(), Some("task_a"));
}

#[test]
fn user_messages_get_larger_snippet_than_assistant() {
    assert!(content_snippet_limit(&Role::User) > content_snippet_limit(&Role::Assistant));
}

#[test]
fn grep_tool_output_limit_exceeds_file_read() {
    assert!(tool_output_snippet_limit("file_grep") > tool_output_snippet_limit("file_read"));
}

#[test]
fn text_token_heuristic_matches_python_est_tokens() {
    assert_eq!(estimate_text_tokens_heuristic(""), 0);
    // 4000 ASCII → 1000 tokens (other/4)
    assert_eq!(estimate_text_tokens_heuristic(&"x".repeat(4000)), 1000);
    // 1500 CJK unified → 1000 tokens (cjk/1.5)
    assert_eq!(estimate_text_tokens_heuristic(&"中".repeat(1500)), 1000);
}

#[test]
fn summary_max_tokens_scales_with_content_and_caps_at_12k() {
    // Small content still gets the 1.5k floor.
    assert_eq!(compute_summary_max_tokens(1_000), 1_500);
    // 20k content → 4k budget (×0.20).
    assert_eq!(compute_summary_max_tokens(20_000), 4_000);
    // Huge content caps at one-shot ceiling 12k.
    assert_eq!(compute_summary_max_tokens(500_000), 12_000);
}

#[test]
fn evaluate_compress_gate_uses_api_prompt_when_larger_than_payload() {
    let budget = 10_000;
    let prefix_heavy = vec![u(&"old ".repeat(20_000)), u(&"keep ".repeat(500))];
    let d = evaluate_compress_gate(&prefix_heavy, Some(200_000), budget, 1);
    assert!(d.total > compress_gate_threshold(budget));
    assert_eq!(d.gate_source, "api_prompt");
    assert!(d.payload_est > 0);
    assert!(d.payload_est < 200_000);
    assert_eq!(d.api_prompt, Some(200_000));
    assert!(d.should_trigger);
    assert!(d.split > 0);
}

#[test]
fn evaluate_compress_gate_requires_prefix_ratio() {
    let budget = 10_000;
    // Keep zone huge, compressible prefix tiny → do not trigger.
    let keep_heavy = vec![
        u(&"old ".repeat(500)),     // compressible
        u(&"keep ".repeat(20_000)), // keep (newest)
    ];
    let d = evaluate_compress_gate(&keep_heavy, None, budget, 1);
    assert!(d.total > compress_gate_threshold(budget));
    assert!(d.ratio < COMPRESSIBLE_MIN_RATIO);
    assert!(!d.should_trigger);

    // Prefix carries most mass → trigger.
    let prefix_heavy = vec![u(&"old ".repeat(20_000)), u(&"keep ".repeat(500))];
    let d2 = evaluate_compress_gate(&prefix_heavy, None, budget, 1);
    assert!(d2.total > compress_gate_threshold(budget));
    assert!(d2.ratio >= COMPRESSIBLE_MIN_RATIO);
    assert!(d2.should_trigger);
}

#[test]
fn token_tail_split_compresses_older_turn_despite_keep_users() {
    // Three user turns: keep-3 would be split=0. Token tail (~20%) still
    // leaves the oldest (token-heavy) message outside the keep window.
    let msgs = vec![u(&"old ".repeat(40_000)), u("follow-up"), u("current")];
    assert_eq!(find_split_at_user_boundary(&msgs, 3), 0);
    let budget = 20_000;
    let split = find_summary_split(&msgs, budget, 3, false);
    assert!(
        split > 0,
        "oldest turn must be outside the token tail, split={split}"
    );
    let d = evaluate_compress_gate(&msgs, None, budget, 3);
    assert!(d.should_trigger);
    assert!(d.ratio >= COMPRESSIBLE_MIN_RATIO);
}

const EVEN: &str = "xxxxxxxx";

#[test]
fn token_tail_keeps_newest_twenty_percent() {
    let msgs: Vec<_> = (0..20)
        .map(|i| msg(&format!("m{i}"), Role::Assistant, EVEN))
        .collect();
    let start = find_suffix_start_for_token_share(&msgs, TAIL_TOKEN_RATIO);
    assert_eq!(start, 16);
    assert!(suffix_token_share(&msgs, start) >= TAIL_TOKEN_RATIO);
    assert!(suffix_token_share(&msgs, start + 1) < TAIL_TOKEN_RATIO);
    let overflow_start = find_suffix_start_for_token_share(&msgs, OVERFLOW_TAIL_TOKEN_RATIO);
    assert!(overflow_start >= start);
    assert_eq!(find_tail_start(&msgs, false), start);
}

#[test]
fn align_split_keeps_assistant_when_cut_lands_on_first_tool() {
    // 20 equal-size rows → 20% token tail is 4 → unaligned cut index 16,
    // which is the first tool row after its assistant.
    let mut msgs = Vec::new();
    msgs.push(msg("u0", Role::User, EVEN));
    for i in 0..14 {
        msgs.push(msg(&format!("pad{i}"), Role::Assistant, EVEN));
    }
    msgs.push(msg("a_own", Role::Assistant, EVEN));
    msgs.push(msg("t_own", Role::Tool, EVEN));
    msgs.push(msg("k0", Role::Assistant, EVEN));
    msgs.push(msg("k1", Role::Assistant, EVEN));
    msgs.push(msg("k2", Role::Assistant, EVEN));
    assert_eq!(msgs.len(), 20);
    assert_eq!(msgs[16].id, "t_own");
    assert_eq!(
        find_suffix_start_for_token_share(&msgs, TAIL_TOKEN_RATIO),
        16
    );
    let tail_start = find_tail_start(&msgs, false);
    assert_eq!(tail_start, 15);
    assert_eq!(msgs[tail_start].id, "a_own");
    let (drop_start, range_tail) =
        find_in_run_drop_range(&msgs, 8_000, false).expect("drop window");
    assert_eq!(drop_start, 1);
    assert_eq!(range_tail, 15);
    assert!(
        !matches!(msgs[range_tail].role, Role::Tool),
        "keep must not start on a tool row"
    );
}

#[test]
fn align_split_still_pulls_back_when_cut_is_mid_tool_run() {
    let mut msgs = Vec::new();
    msgs.push(msg("u0", Role::User, EVEN));
    for i in 0..13 {
        msgs.push(msg(&format!("pad{i}"), Role::Assistant, EVEN));
    }
    msgs.push(msg("a_own", Role::Assistant, EVEN));
    msgs.push(msg("t0", Role::Tool, EVEN));
    msgs.push(msg("t1", Role::Tool, EVEN));
    msgs.push(msg("k0", Role::Assistant, EVEN));
    msgs.push(msg("k1", Role::Assistant, EVEN));
    msgs.push(msg("k2", Role::Assistant, EVEN));
    assert_eq!(msgs.len(), 20);
    assert_eq!(msgs[16].id, "t1");
    let tail_start = find_tail_start(&msgs, false);
    assert_eq!(msgs[tail_start].id, "a_own");
}

#[test]
fn splice_pending_into_history_replaces_prefix_with_summary() {
    let mut old = u("old");
    old.id = "old".into();
    let mut keep = u("keep");
    keep.id = "keep".into();
    let mut summary = u("summary");
    summary.id = "sum".into();
    let mut history = vec![old.clone(), keep.clone()];
    let pending = PendingCompressionSplice {
        queue_key: "c".into(),
        conversation_id: "c".into(),
        ui: CompressionUiContext::default(),
        fingerprint_prefix_ids: vec!["old".into()],
        insert_before_message_id: "keep".into(),
        excluded_for_persist: vec![old],
        summary_msg: summary.clone(),
        preview_for_disk: String::new(),
        dropped_count: 1,
        keep_users: 1,
        apply_reason: "budget".into(),
        summary_failed: false,
    };
    assert!(splice_pending_into_history(&mut history, &pending));
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id, "sum");
    assert_eq!(history[1].id, "keep");
}

#[test]
fn splice_pending_keeps_fallback_user_and_concluding_assistant() {
    let mut history = vec![
        msg("u_old", Role::User, "older"),
        msg("a_old", Role::Assistant, "older reply"),
        msg("u0", Role::User, "first"),
        msg("a0", Role::Assistant, "tools"),
        msg("t0", Role::Tool, "out"),
        msg("a0f", Role::Assistant, "done first"),
        msg("u1", Role::User, "second"),
        msg("a1f", Role::Assistant, "done second"),
        msg("u2", Role::User, "third"),
        msg("a2f", Role::Assistant, "done third"),
        msg("u_cur", Role::User, "current"),
    ];
    let drop_end = 10;
    let keep_ids = super::run::drop_fallback_keep_ids(&history, 0, drop_end);
    assert!(!keep_ids.contains("u_old"));
    assert!(!keep_ids.contains("a_old"));
    assert!(!keep_ids.contains("u0"));
    assert!(!keep_ids.contains("a0f"));
    assert!(keep_ids.contains("u1"));
    assert!(keep_ids.contains("a1f"));
    assert!(keep_ids.contains("u2"));
    assert!(keep_ids.contains("a2f"));
    assert!(!keep_ids.contains("a0"));
    assert!(!keep_ids.contains("t0"));

    let excluded = history[..drop_end]
        .iter()
        .filter(|m| !keep_ids.contains(&m.id))
        .cloned()
        .collect::<Vec<_>>();
    let pending = PendingCompressionSplice {
        queue_key: "c".into(),
        conversation_id: "c".into(),
        ui: CompressionUiContext::default(),
        fingerprint_prefix_ids: history[..drop_end].iter().map(|m| m.id.clone()).collect(),
        insert_before_message_id: "u1".into(),
        excluded_for_persist: excluded,
        summary_msg: msg("sum", Role::User, "summary"),
        preview_for_disk: String::new(),
        dropped_count: 6,
        keep_users: 1,
        apply_reason: "budget_drop".into(),
        summary_failed: true,
    };
    assert!(splice_pending_into_history(&mut history, &pending));
    let ids: Vec<&str> = history.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["sum", "u1", "a1f", "u2", "a2f", "u_cur"]);
}

#[test]
fn drop_fallback_skips_unconcluded_assistant_with_trailing_tools() {
    let history = vec![
        msg("u0", Role::User, "task"),
        msg("a0", Role::Assistant, "call"),
        msg("t0", Role::Tool, "out"),
        msg("keep", Role::User, "current"),
    ];
    let keep_ids = super::run::drop_fallback_keep_ids(&history, 0, 3);
    assert!(keep_ids.contains("u0"));
    assert!(!keep_ids.contains("a0"));
    assert!(!keep_ids.contains("t0"));
}

#[test]
fn drop_fallback_ignores_users_already_in_tail() {
    let history = vec![
        msg("u0", Role::User, "old"),
        msg("a0", Role::Assistant, "old reply"),
        msg("u1", Role::User, "mid"),
        msg("a1", Role::Assistant, "mid reply"),
        msg("u2", Role::User, "keep-a"),
        msg("a2", Role::Assistant, "a"),
        msg("u3", Role::User, "keep-b"),
        msg("a3", Role::Assistant, "b"),
        msg("u4", Role::User, "keep-c"),
    ];
    let keep_ids = super::run::drop_fallback_keep_ids(&history, 0, 4);
    assert!(
        keep_ids.is_empty(),
        "last 3 user turns start at u2, all in the tail: {keep_ids:?}"
    );
}

#[test]
fn in_run_summary_is_assistant_prefix_is_user() {
    let prefix = new_summary_message("body".into(), false);
    assert!(matches!(prefix.role, Role::User));
    let in_run = new_summary_message("body".into(), true);
    assert!(matches!(in_run.role, Role::Assistant));
    assert_eq!(
        in_run.reasoning.as_deref(),
        Some(COMPRESSION_SUMMARY_REASONING)
    );
    assert!(prefix.reasoning.is_none());
}

fn msg(id: &str, role: Role, content: &str) -> ChatMessage {
    let mut m = u(content);
    m.id = id.into();
    m.role = role;
    m
}

#[test]
fn current_turn_share_selects_in_run_by_tokens() {
    let mut long_turn = vec![msg("u0", Role::User, "task")];
    for i in 0..9 {
        long_turn.push(msg(&format!("a{i}"), Role::Assistant, "step"));
    }
    assert!(should_use_in_run_compression(&long_turn));
    assert!((current_turn_token_share(&long_turn) - 1.0).abs() < f64::EPSILON);

    let mixed = vec![
        msg("u0", Role::User, "old-goal-text"),
        msg("a0", Role::Assistant, "old-reply-ok"),
        msg("u1", Role::User, "new-goal-text"),
        msg("a1", Role::Assistant, "new-reply-ok"),
    ];
    assert!(current_turn_token_share(&mixed) < IN_RUN_TURN_TOKEN_RATIO);
    assert!(!should_use_in_run_compression(&mixed));
}

#[test]
fn in_run_when_current_turn_is_most_tokens_even_if_under_count_ratio() {
    // Last user at 7 → count share 12/19 ≈ 0.63. Prefix is tiny; current-turn
    // assistants hold the tokens. Newest keep rows cover the 20% token tail
    // so in-run still has a drop window.
    let mut msgs = Vec::new();
    for i in 0..7 {
        msgs.push(msg(&format!("old{i}"), Role::Assistant, EVEN));
    }
    msgs.push(msg("u_now", Role::User, EVEN));
    for i in 0..8 {
        msgs.push(msg(&format!("big{i}"), Role::Assistant, &"x".repeat(8_000)));
    }
    for i in 0..3 {
        msgs.push(msg(
            &format!("keep{i}"),
            Role::Assistant,
            &"y".repeat(24_000),
        ));
    }
    assert_eq!(msgs.len(), 19);
    let count_share = (msgs.len() - 7) as f64 / msgs.len() as f64;
    assert!(count_share < IN_RUN_TURN_TOKEN_RATIO);
    assert!(current_turn_token_share(&msgs) >= IN_RUN_TURN_TOKEN_RATIO);
    match plan_compression(&msgs, None, 8_000, 1, false, true) {
        CompressionPlan::InRun { drop_start, .. } => assert_eq!(drop_start, 8),
        other => panic!("expected InRun, got {other:?}"),
    }
}

#[test]
fn prefix_when_current_turn_is_many_short_rows_but_few_tokens() {
    let mut msgs = vec![
        msg("u0", Role::User, "old"),
        msg("a0", Role::Assistant, &"x".repeat(80_000)),
    ];
    msgs.push(msg("u1", Role::User, "now"));
    for i in 0..20 {
        msgs.push(msg(&format!("a{i}"), Role::Assistant, "ok"));
    }
    let last_user = 2usize;
    let count_share = (msgs.len() - last_user) as f64 / msgs.len() as f64;
    assert!(count_share > IN_RUN_TURN_TOKEN_RATIO);
    assert!(current_turn_token_share(&msgs) < IN_RUN_TURN_TOKEN_RATIO);
    assert!(!should_use_in_run_compression(&msgs));
    match plan_compression(&msgs, None, 8_000, 1, false, true) {
        CompressionPlan::Prefix { split } => {
            assert!(split > 0);
            assert!(split <= last_user);
        }
        other => panic!("expected Prefix, got {other:?}"),
    }
}

#[test]
fn stamped_sub_prefix_without_reason_plans_prefix_not_thin_in_run() {
    use crate::models::MessageContextState;

    let mut msgs = Vec::new();
    for i in 0..8 {
        let mut row = msg(&format!("p{i}"), Role::Assistant, &"x".repeat(20_000));
        row.anchor_message_id = Some("lead".into());
        row.agent_instance_id = Some("worker".into());
        row.context_state = Some(MessageContextState {
            included: false,
            excluded_reason: None,
        });
        msgs.push(row);
    }
    let mut follow = msg("follow", Role::User, "continue this same worker");
    follow.agent_instance_id = Some("worker".into());
    msgs.push(follow);
    for i in 0..4 {
        let mut row = msg(&format!("t{i}"), Role::Assistant, "short");
        row.agent_instance_id = Some("worker".into());
        msgs.push(row);
    }
    let prefix_tokens: usize = msgs[..8]
        .iter()
        .map(estimate_one_message_payload_tokens)
        .sum();
    assert!(prefix_tokens > 0, "legacy scope stamp must still count tokens");
    assert!(current_turn_token_share(&msgs) < IN_RUN_TURN_TOKEN_RATIO);
    match plan_compression(&msgs, None, 8_000, 1, false, true) {
        CompressionPlan::Prefix { split } => {
            assert!(split > 0);
            assert!(split <= 8);
        }
        other => panic!("expected Prefix, got {other:?}"),
    }
}

#[test]
fn compression_reason_estimates_zero_tokens() {
    let mut row = msg("old", Role::Assistant, &"x".repeat(20_000));
    row.anchor_message_id = Some("lead".into());
    crate::message_context::mark_excluded(
        &mut row,
        crate::models::ExcludedReason::ContextCompression,
    );
    assert!(!crate::message_context::is_context_included(&row));
    assert_eq!(estimate_one_message_payload_tokens(&row), 0);
}

#[test]
fn plan_compression_in_run_when_latest_turn_dominates_tokens() {
    let mut msgs = vec![msg("u0", Role::User, "task")];
    for i in 0..12 {
        msgs.push(msg(&format!("a{i}"), Role::Assistant, &"x".repeat(8_000)));
    }
    let plan = plan_compression(&msgs, None, 8_000, 1, false, false);
    match plan {
        CompressionPlan::InRun {
            drop_start,
            tail_start,
        } => {
            assert_eq!(drop_start, 1);
            assert!(tail_start > drop_start);
        }
        other => panic!("expected InRun, got {other:?}"),
    }
}

#[test]
fn sub_agent_queue_key_is_isolated_from_lead() {
    let lead = "conv-1";
    let key = sub_agent_compression_queue_key(lead, "inst-a");
    assert_ne!(key, lead);
    assert!(key.starts_with("sub:"));
    assert_ne!(
        sub_agent_compression_queue_key(lead, "inst-a"),
        sub_agent_compression_queue_key(lead, "inst-b")
    );
}

#[test]
fn between_round_uses_single_gate() {
    let mut msgs = vec![msg("u0", Role::User, "task")];
    for i in 0..12 {
        msgs.push(msg(&format!("a{i}"), Role::Assistant, &"x".repeat(8_000)));
    }
    let budget = 100_000;
    // Over the single gate (0.90) → compress.
    assert!(should_compress_history(&msgs, Some(95_000), budget, 1));
    // Over the old 80% soft gate but under the single gate → no longer fires.
    assert!(!should_compress_history(&msgs, Some(85_000), budget, 1));
    // Well under → no compression.
    assert!(!should_compress_history(&msgs, Some(1_000), budget, 1));
}

#[test]
fn splice_pending_in_run_keeps_last_user() {
    let mut history = vec![
        msg("u0", Role::User, "task"),
        msg("a0", Role::Assistant, "mid"),
        msg("a1", Role::Assistant, "tail"),
    ];
    let pending = PendingCompressionSplice {
        queue_key: "c".into(),
        conversation_id: "c".into(),
        ui: CompressionUiContext::default(),
        fingerprint_prefix_ids: vec!["a0".into()],
        insert_before_message_id: "a1".into(),
        excluded_for_persist: vec![msg("a0", Role::Assistant, "mid")],
        summary_msg: msg("sum", Role::User, "summary"),
        preview_for_disk: String::new(),
        dropped_count: 1,
        keep_users: 1,
        apply_reason: "in_run".into(),
        summary_failed: false,
    };
    assert!(splice_pending_into_history(&mut history, &pending));
    let ids: Vec<&str> = history.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["u0", "sum", "a1"]);
}

#[test]
fn is_context_overflow_error_matches_common_phrases() {
    assert!(is_context_overflow_error(&anyhow::anyhow!(
        "HTTP 400: context_length_exceeded"
    )));
    assert!(is_context_overflow_error(&anyhow::anyhow!(
        "maximum context length is 128000 tokens"
    )));
    assert!(is_context_overflow_error(&anyhow::anyhow!(
        "Range of input is too long"
    )));
    assert!(!is_context_overflow_error(&anyhow::anyhow!(
        "HTTP 429 rate limit"
    )));
    assert!(!is_context_overflow_error(&anyhow::anyhow!(
        "connection reset"
    )));
    assert!(is_context_overflow_error(&anyhow::anyhow!(
        "HTTP 413 Request Entity Too Large"
    )));
    assert!(is_context_overflow_error(&anyhow::anyhow!(
        "prompt exceeds the limit of the context window"
    )));
}

#[test]
fn should_recover_after_overflow_caps_consecutive_streak() {
    assert!(should_recover_after_overflow(0));
    assert!(should_recover_after_overflow(MAX_OVERFLOW_RECOVERIES - 1));
    assert!(!should_recover_after_overflow(MAX_OVERFLOW_RECOVERIES));
    assert!(!should_recover_after_overflow(MAX_OVERFLOW_RECOVERIES + 1));
}

#[test]
fn should_compress_history_uses_single_gate_and_ratio() {
    let budget = 100_000;
    assert_eq!(compress_gate_threshold(budget), 90_000);
    let small = vec![u("hi"), u("there")];
    assert!(!should_compress_history(&small, None, budget, 1));
}

#[test]
fn cjk_dense_includes_fullwidth_and_punctuation() {
    assert!(is_cjk_dense_rune('中'));
    assert!(is_cjk_dense_rune('。'));
    assert!(is_cjk_dense_rune('Ａ'));
    assert!(!is_cjk_dense_rune('A'));
}

#[test]
fn normalize_context_budget_tokens_floors_small_values() {
    assert_eq!(normalize_context_budget_tokens(120_000), 120_000);
    assert_eq!(normalize_context_budget_tokens(1000), 4096);
}

#[test]
fn apply_completion_reserve_subtracts_max_tokens_when_window_unknown() {
    // 160k configured + 32k completion must stay under vLLM's 131840 prompt line.
    let budget = apply_completion_reserve(160_000, None, 32_000);
    assert_eq!(budget, 160_000 - 32_000 - PROMPT_BUDGET_MARGIN_TOKENS);
    assert!(budget < 131_841);
}

#[test]
fn qwen_local_gate_fires_before_vllm_prompt_cap() {
    let prompt = apply_completion_reserve(160_000, None, 32_000);
    let gate = compress_gate_threshold(prompt);
    // 0.90 x 127936 (prompt budget) — still under vLLM's 131840 prompt line.
    assert_eq!(gate, 115_143);
    assert!(gate < 131_841);
    assert!(gate < prompt);
    // Last successful round (~62k) stays under the gate; a grown history
    // (~120k) precompresses instead of waiting for a 400.
    assert!(62_489 < gate);
    assert!(120_000 > gate);
}

#[test]
fn apply_completion_reserve_caps_to_learned_window() {
    let budget = apply_completion_reserve(262_144, Some(163_840), 32_000);
    assert_eq!(budget, 163_840 - 32_000 - PROMPT_BUDGET_MARGIN_TOKENS);
}

#[test]
fn apply_completion_reserve_keeps_smaller_configured_budget() {
    let budget = apply_completion_reserve(64_000, Some(1_000_000), 8_192);
    assert_eq!(budget, 64_000);
}

#[test]
fn parse_model_context_length_from_vllm_overflow() {
    let err = "This model's maximum context length is 163840 tokens. \
         However, you requested 32000 output tokens and your prompt contains at least 131841 input tokens.";
    assert_eq!(parse_model_context_length(err), Some(163_840));
    assert_eq!(
        parse_model_context_length("maximum context length is 128000 tokens"),
        Some(128_000)
    );
    assert_eq!(parse_model_context_length("HTTP 429 rate limit"), None);
}

#[test]
fn compress_budget_tokens_subtracts_max_tokens_from_configured() {
    // The remembered-window map is process-global; serialize with the sibling
    // test that inserts/clears the same map.
    let _window_lock = crate::test_support::remembered_model_window_lock();
    clear_remembered_model_windows_for_test();
    let mut s = crate::models::sample_settings();
    s.model = "budget-no-window".into();
    s.context_budget_tokens = 160_000;
    s.max_tokens = 32_000;
    s.providers[0].models.push("budget-no-window".into());
    s.providers[0].context_budget_tokens = Some(160_000);
    s.providers[0].max_tokens = Some(32_000);
    let budget = compress_budget_tokens(&s);
    assert_eq!(budget, 160_000 - 32_000 - PROMPT_BUDGET_MARGIN_TOKENS);
    assert!(budget < 131_841);
    clear_remembered_model_windows_for_test();
}

#[test]
fn compress_budget_tokens_caps_to_remembered_window() {
    let _window_lock = crate::test_support::remembered_model_window_lock();
    clear_remembered_model_windows_for_test();
    let mut s = crate::models::sample_settings();
    s.model = "budget-with-window".into();
    s.context_budget_tokens = 262_144;
    s.max_tokens = 32_000;
    s.providers[0].models.push("budget-with-window".into());
    s.providers[0].context_budget_tokens = Some(262_144);
    s.providers[0].max_tokens = Some(32_000);
    remember_model_context_window(&s, 163_840);
    let budget = compress_budget_tokens(&s);
    assert_eq!(budget, 163_840 - 32_000 - PROMPT_BUDGET_MARGIN_TOKENS);
    clear_remembered_model_windows_for_test();
}

#[test]
fn compression_gate_uses_api_prompt_when_larger_than_payload() {
    let msgs = vec![u("short")];
    let payload = estimate_message_payload_tokens(&msgs);
    let (gate, payload_est, api, source) = compression_gate_tokens(&msgs, Some(150_000));
    assert_eq!(payload_est, payload);
    assert!(payload_est < 150_000);
    assert_eq!(api, Some(150_000));
    assert_eq!(gate, 150_000);
    assert_eq!(source, "api_prompt");
}

#[test]
fn compression_gate_prefers_payload_when_stale_api_is_lower() {
    let long = "word ".repeat(25_000);
    let msgs = vec![u(&long)];
    let payload = estimate_message_payload_tokens(&msgs);
    assert!(payload > 20_000);
    let (gate, payload_est, api, source) = compression_gate_tokens(&msgs, Some(5_000));
    assert_eq!(gate, payload);
    assert_eq!(payload_est, payload);
    assert_eq!(api, Some(5_000));
    assert_eq!(source, "payload_est");
}

#[test]
fn compression_gate_uses_payload_when_no_api_report() {
    let long = "word ".repeat(25_000);
    let msgs = vec![u(&long)];
    let payload = estimate_message_payload_tokens(&msgs);
    let (gate, payload2, api, source) = compression_gate_tokens(&msgs, None);
    assert_eq!(payload, payload2);
    assert_eq!(api, None);
    assert_eq!(gate, payload);
    assert_eq!(source, "payload_est");
}

#[test]
fn payload_tokens_include_image_slots() {
    let mut m = u("screen");
    m.images_base64 = Some(vec!["aaa".into(), "bbb".into()]);
    let t = estimate_message_payload_tokens(&[m]);
    assert!(t >= EST_IMAGE_TOKENS_PER_SLOT * 2);
}

#[test]
fn token_estimate_triggers_against_token_budget_for_dense_ascii() {
    let long = "word ".repeat(25_000); // ~31_250 est tokens
    let msgs = vec![u(&long)];
    let est = estimate_message_payload_tokens(&msgs);
    assert!(est > normalize_context_budget_tokens(30_000));
    assert!(est < 125_000);
}

#[test]
fn cjk_history_counts_higher_than_ascii_char_ratio() {
    let ascii = "a".repeat(6000);
    let cjk = "中".repeat(6000);
    let ascii_t = estimate_text_tokens_heuristic(&ascii);
    let cjk_t = estimate_text_tokens_heuristic(&cjk);
    assert_eq!(ascii_t, 1500);
    assert_eq!(cjk_t, 4000);
    assert!(cjk_t > ascii_t);
}

#[test]
fn summary_system_prompt_includes_token_tail_and_explore_hint() {
    let ui = CompressionUiContext::sub_agent(
        AgentInstanceScope::new("test-run", "conv", "explore"),
        "m",
        "explore",
        "Explore Agent",
        "t",
    );
    let p = build_summary_system_prompt(&ui, false);
    assert!(p.contains("## Goal"));
    assert!(p.contains("## Progress"));
    assert!(p.contains("## State"));
    assert!(p.contains("## Open"));
    assert!(!p.contains("## Active Task"));
    assert!(!p.contains("## Pending User Asks"));
    assert!(p.contains("recent-message tail"));
    assert!(p.contains("read-only explore"));
    assert!(p.contains("[REDACTED]"));
}

#[test]
fn summary_system_prompt_has_forgetting_rules() {
    let ui = CompressionUiContext::main(AgentInstanceScope::new("test-run", "conv", "main"));
    let p = build_summary_system_prompt(&ui, false);
    assert!(p.contains("Forgetting rules"));
    assert!(p.contains("previous conversation-summary"));
    assert!(p.contains("Silence is not a drop"));
    assert!(p.contains("same topic (superseded)"));
    assert!(p.contains("latest version of each topic"));
    assert!(p.contains("env vars"));
    assert!(p.contains("command + pass/fail"));
    let in_run = build_summary_system_prompt(&ui, true);
    assert!(in_run.contains("Silence is not a drop"));
    assert!(in_run.contains("same topic (superseded)"));
    assert!(in_run.contains("## State"));
    assert!(!in_run.contains("## Key findings"));
    assert!(in_run.contains("agreed copy"));
}

#[test]
fn summary_user_prompt_frames_source_and_repeats_instructions_after_it() {
    let prompt = build_summary_user_prompt("[USER]: continue the conversation", 5_400, false);
    let source_end = prompt.find("--- END SOURCE CONVERSATION ---").unwrap();
    let final_instruction = prompt
        .rfind("Do NOT answer, continue, or fulfill any question")
        .unwrap();

    assert!(prompt.contains("--- BEGIN SOURCE CONVERSATION ---"));
    assert!(prompt.contains("[USER]: continue the conversation"));
    assert!(prompt.contains("5400 tokens is a HARD CEILING"));
    assert!(!prompt.contains("truncated output is rejected"));
    assert!(prompt.contains("Goal > Progress (blockers and decisions) > State > Open"));
    let in_run = build_summary_user_prompt("[USER]: continue the conversation", 5_400, true);
    assert!(in_run.contains("Progress (blockers and decisions) > State > Next"));
    assert!(prompt.contains("One line per action"));
    assert!(final_instruction > source_end);
    let language_at = prompt
        .find("LANGUAGE:")
        .expect("language rule after source");
    assert!(language_at > source_end);
    assert!(prompt.contains("same language the USER turns mainly used"));
    assert!(prompt.ends_with(
            "Write only the summary body. Do not include a greeting, preamble, or response to the conversation."
        ));
}

#[test]
fn compact_retry_prompts_drop_state_and_avoid_filling_the_cap() {
    let ui = CompressionUiContext::main(AgentInstanceScope::new("test-run", "conv", "main"));
    let prefix = build_summary_system_prompt_with_style(&ui, false, true);
    assert!(prefix.contains("## Goal"));
    assert!(prefix.contains("## Progress"));
    assert!(prefix.contains("## Open"));
    assert!(!prefix.contains("## State"));
    assert!(!prefix.contains("TEMPORAL ANCHORING"));
    assert!(prefix.contains("Do not list every tool call."));
    assert!(prefix.contains("Do not copy raw tool dumps."));

    let in_run = build_summary_system_prompt_with_style(&ui, true, true);
    assert!(in_run.contains("## Progress"));
    assert!(in_run.contains("## Next"));
    assert!(!in_run.contains("## State"));
    assert!(!in_run.contains("## Goal"));
    assert!(!in_run.contains("TEMPORAL ANCHORING"));

    let user = build_summary_user_prompt_with_style("[USER]: continue", 10_800, false, true);
    assert!(user.contains("Stay well under 10800 tokens"));
    assert!(user.contains("Do not fill the allowance"));
    assert!(!user.contains("HARD CEILING"));
    assert!(user.contains("Goal > Progress (blockers and latest decisions) > Open"));
    assert!(!user.contains("## State"));
    assert!(!user.contains("BEGIN TRUNCATED DRAFT"));

    let in_run_user = build_summary_user_prompt_with_style("[USER]: continue", 10_800, true, true);
    assert!(in_run_user.contains("Progress (blockers and latest decisions) > Next"));
    assert!(in_run_user.contains("## Next"));
    assert!(!in_run_user.contains("## State"));
    assert!(!in_run_user.contains("BEGIN TRUNCATED DRAFT"));
}

#[test]
fn detect_summary_body_language_follows_real_user_turns() {
    assert_eq!(
        detect_summary_body_language(&[u("请帮我修一下上下文压缩")]),
        SummaryBodyLanguage::Chinese
    );
    assert_eq!(
        detect_summary_body_language(&[u("please fix context compression")]),
        SummaryBodyLanguage::English
    );
    let mut toolish = u("error: file not found at src/lib.rs");
    toolish.role = Role::Tool;
    assert_eq!(
        detect_summary_body_language(&[u("把这个报错修好"), toolish]),
        SummaryBodyLanguage::Chinese
    );
}

#[test]
fn summary_prompts_pin_body_language_after_the_source() {
    let ui = CompressionUiContext::main(AgentInstanceScope::new("test-run", "conv", "main"));
    let system =
        build_summary_system_prompt_with_language(&ui, false, false, SummaryBodyLanguage::Chinese);
    assert!(system.contains("Write every section body in Chinese"));
    assert!(system.contains("write 无"));
    assert!(system.contains("Do not write bodies in English because tool output is English"));

    let user = build_summary_user_prompt_with_language(
        "--- user ---\n请继续",
        5_400,
        false,
        false,
        SummaryBodyLanguage::Chinese,
    );
    let source_end = user.find("--- END SOURCE CONVERSATION ---").unwrap();
    let language_at = user.find("LANGUAGE:").unwrap();
    assert!(language_at > source_end);
    assert!(user.contains("Write every section body in Chinese"));
}

#[test]
fn length_output_fallback_keeps_raw_truncated_text() {
    assert!(length_output_for_fallback("   \n").is_none());
    let kept = length_output_for_fallback("## Progress\nkept\n## State\nfiles").unwrap();
    assert_eq!(kept, "## Progress\nkept\n## State\nfiles");
    let fallback = keep_length_output_fallback("conv", Some(kept.clone()));
    assert_eq!(fallback.as_deref(), Some(kept.as_str()));
    assert!(keep_length_output_fallback("conv", None).is_none());
}

#[test]
fn summary_max_tokens_requested_uses_1_5x_headroom() {
    assert_eq!(summary_max_tokens_requested(5_400), 8_100);
    assert_eq!(summary_max_tokens_requested(1_500), 2_250);
    assert_eq!(summary_max_tokens_requested(12_000), 18_000);
}

#[test]
fn summary_max_tokens_retry_uses_3x_budget() {
    assert_eq!(summary_max_tokens_retry(5_400), 16_200);
    assert_eq!(summary_max_tokens_retry(1_500), 4_500);
}

#[test]
fn summary_max_tokens_retry_prompt_uses_2x_budget() {
    assert_eq!(summary_max_tokens_retry_prompt(5_400), 10_800);
    assert_eq!(summary_max_tokens_retry_prompt(1_500), 3_000);
}

#[test]
fn should_retry_summary_on_reject_only_for_length() {
    assert!(should_retry_summary_on_reject("finish_reason=length"));
    assert!(should_retry_summary_on_reject("finish_reason=LENGTH"));
    assert!(!should_retry_summary_on_reject("empty output"));
    assert!(!should_retry_summary_on_reject(
        "finish_reason=content_filter"
    ));
    assert!(!should_retry_summary_on_reject("finish_reason=stop"));
}

#[test]
fn persisted_summary_marks_compacted_content_as_reference_only() {
    let body = build_persisted_summary(SUMMARY_PREFIX_BUDGET, "## Decisions\n- Keep it.");
    assert!(body.starts_with(SUMMARY_PREFIX_BUDGET));
    assert!(body.contains("[REFERENCE ONLY]"));
    assert!(body.contains("not as a new user request"));
    assert!(body.ends_with("## Decisions\n- Keep it."));
}

#[test]
fn summary_input_preserves_anchor_and_split_adjacent_tail() {
    let mut messages = Vec::new();
    for index in 0..35 {
        let marker = if index == 0 {
            "ORIGINAL_GOAL"
        } else if index == 34 {
            "SPLIT_ADJACENT_TASK_STATE"
        } else {
            "middle"
        };
        messages.push(u(&format!("{marker}-{}", "x".repeat(5_000))));
    }

    let formatted = format_prefix_for_summary(&messages);
    assert!(formatted.contains("ORIGINAL_GOAL"));
    assert!(formatted.contains("SPLIT_ADJACENT_TASK_STATE"));
    assert!(formatted.contains("omitted"));
    assert!(formatted.chars().count() <= MAX_PREFIX_CHARS_FOR_API);
}

#[test]
fn summary_input_ignores_soft_excluded_rows_after_reload() {
    let mut excluded = u("STALE_EXCLUDED_CONTEXT");
    crate::message_context::mark_excluded(
        &mut excluded,
        crate::models::ExcludedReason::ContextCompression,
    );
    let formatted = format_prefix_for_summary(&[excluded, u("ACTIVE_CONTEXT")]);
    assert!(!formatted.contains("STALE_EXCLUDED_CONTEXT"));
    assert!(formatted.contains("ACTIVE_CONTEXT"));
}

fn summary_output(text: String, finish_reason: Option<&str>) -> crate::provider::ChatOnceOutput {
    crate::provider::ChatOnceOutput {
        text,
        usage: None,
        model: "test-model".into(),
        tool_calls: vec![],
        reasoning_content: None,
        finish_reason: finish_reason.map(str::to_string),
    }
}

fn prefix_full_headings() -> String {
    "## Goal\nFix compression.\n## Progress\nRetried once.\n## State\nOn main.\n## Open\nNone."
        .into()
}

fn in_run_full_headings() -> String {
    "## Progress\nPatched validate.\n## State\nsummary.rs.\n## Next\nRetry compact.".into()
}

fn compact_in_run_headings() -> String {
    "## Progress\nDropped tool dump.\n## Next\nContinue the turn.".into()
}

#[test]
fn summary_validation_accepts_nonempty_unstructured_output() {
    let summary = "用户目标：修复压缩失败。\n当前状态：继续处理。";
    assert!(
        validate_summary_output(&summary_output(summary.into(), Some("stop")), false, false)
            .is_ok()
    );
}

#[test]
fn summary_validation_rejects_empty_output() {
    let error = validate_summary_output(&summary_output("  \n".into(), Some("stop")), false, false)
        .expect_err("empty output must not be accepted");
    assert_eq!(error, "empty output");
}

#[test]
fn summary_validation_rejects_length_without_required_headings() {
    let error = validate_summary_output(
        &summary_output("partial summary".into(), Some("length")),
        false,
        false,
    )
    .expect_err("length output without headings must not be accepted");
    assert!(error.contains("finish_reason=length"));
}

#[test]
fn summary_validation_accepts_length_with_required_headings() {
    assert!(validate_summary_output(
        &summary_output(prefix_full_headings(), Some("length")),
        false,
        false,
    )
    .is_ok());
    assert!(validate_summary_output(
        &summary_output(in_run_full_headings(), Some("length")),
        true,
        false,
    )
    .is_ok());
    assert!(validate_summary_output(
        &summary_output(compact_in_run_headings(), Some("length")),
        true,
        true,
    )
    .is_ok());
}

#[test]
fn summary_validation_rejects_length_when_a_heading_is_missing() {
    let missing_state = "## Progress\nDid work.\n## Next\nContinue.";
    let error = validate_summary_output(
        &summary_output(missing_state.into(), Some("length")),
        true,
        false,
    )
    .expect_err("full in-run template still requires State");
    assert!(error.contains("finish_reason=length"));
}

#[test]
fn remember_session_llm_roundtrip() {
    let mut settings = crate::models::ModelSettings {
        active_provider_id: "deepseek".into(),
        ..Default::default()
    };
    settings.model = "deepseek-v4-flash".into();
    remember_session_llm(
        "test-session-llm-roundtrip",
        &settings,
        "k",
        Some(AgentInstanceScope::new(
            "run-scope",
            "test-session-llm-roundtrip",
            "coder",
        )),
    );
    let snap = session_llm_for_conversation("test-session-llm-roundtrip").expect("remembered");
    assert_eq!(snap.settings.active_provider_id, "deepseek");
    assert_eq!(snap.settings.model, "deepseek-v4-flash");
    assert_eq!(snap.api_key, "k");
    assert_eq!(
        snap.agent_scope.as_ref().map(|s| s.run_id.as_str()),
        Some("run-scope")
    );
    remember_session_llm("test-session-llm-roundtrip", &settings, "k2", None);
    let snap = session_llm_for_conversation("test-session-llm-roundtrip").expect("kept scope");
    assert_eq!(snap.api_key, "k2");
    assert_eq!(
        snap.agent_scope.as_ref().map(|s| s.run_id.as_str()),
        Some("run-scope")
    );
}

#[test]
fn pending_apply_invalidates_stale_api_tokens_and_gate_skips() {
    let mut summary = new_summary_message("already compressed".into(), false);
    summary.id = "sum_applied".into();
    let mut current = u("current question");
    current.id = "cur_applied".into();
    let history = vec![summary, current];
    let budget = 10_000;
    let stale = plan_compression(&history, Some(200_000), budget, 1, false, false);
    assert!(
        !matches!(stale, CompressionPlan::Skip),
        "stale api tokens must still trip the gate: {stale:?}"
    );
    let tokens = prompt_tokens_after_pending_apply(true, Some(200_000));
    assert_eq!(tokens, None);
    assert!(matches!(
        plan_compression(&history, tokens, budget, 1, false, false),
        CompressionPlan::Skip
    ));
    assert_eq!(
        prompt_tokens_after_pending_apply(false, Some(200_000)),
        Some(200_000)
    );
}

#[test]
fn second_compress_allowed_when_local_estimate_still_over() {
    let mut history = Vec::new();
    for i in 0..8 {
        let mut m = u(&"old turn body ".repeat(4_000));
        m.id = format!("old_{i}");
        history.push(m);
    }
    let mut current = u("keep this question");
    current.id = "keep_q".into();
    history.push(current);
    let plan = plan_compression(&history, None, 2_000, 1, false, false);
    assert!(
        !matches!(plan, CompressionPlan::Skip),
        "real leftover prefix must still compress: {plan:?}"
    );
    match plan {
        CompressionPlan::Prefix { split } => {
            assert!(super::run::droppable_message_count(&history, 0, split) > 0);
        }
        CompressionPlan::InRun {
            drop_start,
            tail_start,
        } => {
            assert!(super::run::droppable_message_count(&history, drop_start, tail_start) > 0);
        }
        CompressionPlan::Skip => unreachable!(),
    }
}

#[tokio::test]
async fn empty_drop_window_does_not_emit_started_or_insert_summary() {
    let mut settings = crate::models::ModelSettings {
        context_compression_enabled: true,
        ..Default::default()
    };
    settings.context_budget_tokens = 1_000;
    settings.context_keep_recent_user_turns = 1;
    let provider = crate::provider::OpenAIProvider::new(settings.clone(), "sk-test".into());
    let (stream, mut rx) = crate::models::ChatStreamSender::pair("c_empty_drop", "");
    let mut summary = u(&format!("{SUMMARY_PREFIX_BUDGET}\nalready compressed"));
    summary.id = "only_sum".into();
    let mut current = u("current question");
    current.id = "only_cur".into();
    let mut history = vec![summary, current];
    let changed = super::run::compress_history_inner(
        &mut history,
        &settings,
        &provider,
        "c_empty_drop",
        &stream,
        tokio_util::sync::CancellationToken::new(),
        true,
        false,
        true,
        &CompressionUiContext::default(),
        Some(200_000),
        None,
        false,
    )
    .await;
    assert!(!changed);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].id, "only_sum");
    assert_eq!(history[1].id, "only_cur");
    drop(stream);
    let mut saw_started = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(
            ev,
            crate::models::StreamEvent::ContextCompressionStarted { .. }
        ) {
            saw_started = true;
        }
    }
    assert!(!saw_started);
}

fn pending_splice_fixture(conversation_id: &str) -> PendingCompressionSplice {
    PendingCompressionSplice {
        queue_key: conversation_id.to_string(),
        conversation_id: conversation_id.to_string(),
        ui: CompressionUiContext::default(),
        fingerprint_prefix_ids: vec!["old".into()],
        insert_before_message_id: "keep".into(),
        excluded_for_persist: Vec::new(),
        summary_msg: u("summary"),
        preview_for_disk: String::new(),
        dropped_count: 1,
        keep_users: 1,
        apply_reason: "budget".into(),
        summary_failed: false,
    }
}

/// 「没有待应用的压缩」是正常否定：`Ok(false)`，不能当成错误。
#[test]
fn try_apply_pending_compression_without_pending_splice_is_ok_false() {
    let state = crate::chat_service::AppState::new();

    let applied = try_apply_pending_compression(&state, "conv-no-pending-splice")
        .expect("no queued splice is a normal negative, not an error");
    assert!(!applied);

    // 空会话 id 同样没有可应用的 splice（不是「缺身份」）。
    let applied = try_apply_pending_compression(&state, "   ")
        .expect("empty conversation id has nothing to apply");
    assert!(!applied);
}

/// 「会话库查不出来」必须是 `Err`：不能被当成「没有待应用压缩」。
#[test]
fn try_apply_pending_compression_reports_unavailable_store_as_err() {
    let _data = crate::test_support::isolate_app_data_dir();
    let state = crate::chat_service::AppState::new();
    let conv = "conv-pending-store-unavailable";
    enqueue_pending_splice(pending_splice_fixture(conv));

    let unavailable = crate::conversation_store::TestStoreUnavailable::set();
    let error = try_apply_pending_compression(&state, conv)
        .expect_err("unavailable store must be Err, not Ok(false)");
    assert!(
        format!("{error:#}").contains("pending apply store unavailable"),
        "unexpected error: {error:#}"
    );
    drop(unavailable);

    // 失败的这次已经取走 splice：不会在后续空闲回合被重复应用。
    assert!(
        !try_apply_pending_compression(&state, conv).expect("no pending splice left"),
        "the failed apply must not leave the splice queued"
    );
}

/// 「身份查不出来」必须是 `Err`：不能退回匿名身份继续发事件。
#[test]
fn compression_session_user_reports_unavailable_identity_as_err() {
    let _unavailable = crate::conversation_store::TestStoreUnavailable::set();

    let error = super::precompress::compression_session_user("conv-identity-unavailable")
        .expect_err("unavailable session identity must be Err");
    assert!(
        format!("{error:#}").contains("session user unavailable"),
        "unexpected error: {error:#}"
    );
}
