//! Computer agent tier runtime: Primary / Intermediate / Advanced profiles.

use crate::agents::computer::vision::vision_state::VisionState;
use crate::agents::AgentRegistry;
use crate::models::{
    PIPELINE_THINKING_INTENSITY_LOCATE, PIPELINE_THINKING_INTENSITY_POSITION,
    PIPELINE_THINKING_INTENSITY_VERIFY,
};
use serde_json::Value;

pub const CONFIG_KEY_PIPELINE_MODEL_DECISION: &str = "computerPipelineModelDecision";
pub const CONFIG_KEY_PIPELINE_MODEL_POSITION: &str = "computerPipelineModelPosition";
pub const CONFIG_KEY_PIPELINE_MODEL_VERIFY: &str = "computerPipelineModelVerify";
pub const CONFIG_KEY_PIPELINE_MODEL_LOCATE: &str = "computerPipelineModelLocate";
pub const CONFIG_KEY_PIPELINE_PROVIDER_LOCATE: &str = "computerPipelineProviderLocate";
pub const CONFIG_KEY_PIPELINE_THINKING_BUDGET_LOCATE: &str = "computerPipelineThinkingBudgetLocate";
pub const CONFIG_KEY_PIPELINE_THINKING_BUDGET_POSITION: &str =
    "computerPipelineThinkingBudgetPosition";
pub const CONFIG_KEY_PIPELINE_THINKING_BUDGET_VERIFY: &str = "computerPipelineThinkingBudgetVerify";

// 平台模型配置全部由平台下发；本地不内置 pipeline 默认模型（未配置时为空）。
pub const DEFAULT_MODEL_PIPELINE_DECISION: &str = "";
pub const DEFAULT_MODEL_PIPELINE_POSITION: &str = "";
pub const DEFAULT_MODEL_PIPELINE_VERIFY: &str = "";
pub const DEFAULT_MODEL_PIPELINE_LOCATE: &str = "";
/// Default LLM provider id for computer tier / pipeline overrides (empty = none local).
pub const DEFAULT_COMPUTER_LLM_PROVIDER: &str = "";

const MAX_TIER_HISTORY: usize = 10;

/// Same-goal verify fails before **`[LOCKED GOAL]`** engages (`>` this value).
pub const GOAL_LOCK_THRESHOLD: u32 = 3;
/// Back-compat alias for [`GOAL_LOCK_THRESHOLD`].
pub const TASK_ERROR_THRESHOLD: u32 = GOAL_LOCK_THRESHOLD;

/// When the model-reported `repetition_count` reaches this value,
/// the conversation loop exits with a "cannot complete" message
/// requesting user guidance.
pub const GIVE_UP_THRESHOLD: u32 = 5;

/// Per-phase LLM model ids and thinking budgets for the modular pipeline.
#[derive(Debug, Clone)]
pub struct ComputerPipelineLlmConfig {
    pub model_decision: String,
    pub model_position: String,
    pub model_verify: String,
    /// Model for the `locate_element` grounding tool. Falls back to the agent's
    /// own model when empty.
    pub model_locate: String,
    pub provider_decision: String,
    pub provider_position: String,
    pub provider_verify: String,
    pub provider_locate: String,
    pub thinking_intensity_position: Option<String>,
    pub thinking_intensity_verify: Option<String>,
    /// `off` = thinking off (the P0 default for grounding).
    pub thinking_intensity_locate: Option<String>,
    /// Model for the locate verifier. Empty = follow `model_locate`.
    pub model_locate_verify: String,
    pub provider_locate_verify: String,
    /// `None` = follow the locate phase's intensity.
    pub thinking_intensity_locate_verify: Option<String>,
}

impl Default for ComputerPipelineLlmConfig {
    fn default() -> Self {
        Self {
            model_decision: DEFAULT_MODEL_PIPELINE_DECISION.into(),
            model_position: DEFAULT_MODEL_PIPELINE_POSITION.into(),
            model_verify: DEFAULT_MODEL_PIPELINE_VERIFY.into(),
            model_locate: DEFAULT_MODEL_PIPELINE_LOCATE.into(),
            provider_decision: DEFAULT_COMPUTER_LLM_PROVIDER.into(),
            provider_position: DEFAULT_COMPUTER_LLM_PROVIDER.into(),
            provider_verify: DEFAULT_COMPUTER_LLM_PROVIDER.into(),
            provider_locate: DEFAULT_COMPUTER_LLM_PROVIDER.into(),
            thinking_intensity_position: Some(PIPELINE_THINKING_INTENSITY_POSITION.into()),
            thinking_intensity_verify: Some(PIPELINE_THINKING_INTENSITY_VERIFY.into()),
            thinking_intensity_locate: Some(PIPELINE_THINKING_INTENSITY_LOCATE.into()),
            model_locate_verify: String::new(),
            provider_locate_verify: String::new(),
            thinking_intensity_locate_verify: None,
        }
    }
}

/// Advanced pipeline LLM phase for per-stage model overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineLlmPhase {
    Decision,
    Position,
    Verify,
    /// `locate_element` grounding. Thinking is always off here — P0 measured
    /// 18/20 with thinking on vs 20/20 with it off, plus 2 stalls.
    Locate,
}

impl PipelineLlmPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Position => "position",
            Self::Verify => "verify",
            Self::Locate => "locate",
        }
    }
}

impl ComputerPipelineLlmConfig {
    pub fn model_for_phase(&self, phase: PipelineLlmPhase) -> &str {
        match phase {
            PipelineLlmPhase::Decision => &self.model_decision,
            PipelineLlmPhase::Position => &self.model_position,
            PipelineLlmPhase::Verify => &self.model_verify,
            PipelineLlmPhase::Locate => &self.model_locate,
        }
    }

    pub fn provider_for_phase(&self, phase: PipelineLlmPhase) -> &str {
        match phase {
            PipelineLlmPhase::Decision => &self.provider_decision,
            PipelineLlmPhase::Position => &self.provider_position,
            PipelineLlmPhase::Verify => &self.provider_verify,
            PipelineLlmPhase::Locate => &self.provider_locate,
        }
    }

    /// The phase's thinking intensity, or `None` when it should inherit.
    ///
    /// Decision has no pipeline override of its own — it keeps whatever the
    /// shared session-model path applied from `agentModeLlm[agentId][mode]`.
    pub fn thinking_intensity_for_phase(&self, phase: PipelineLlmPhase) -> Option<String> {
        match phase {
            PipelineLlmPhase::Decision => None,
            PipelineLlmPhase::Position => self.thinking_intensity_position.clone(),
            // Verify runs on every action, so leaving thinking on costs a
            // reasoning pass per step for a yes/no judgement that does not need
            // it. The default is `off`; the old budget default of 256 was
            // `low`, and a stored `0` was silently ignored as 「unset」.
            PipelineLlmPhase::Verify => self.thinking_intensity_verify.clone(),
            PipelineLlmPhase::Locate => self.thinking_intensity_locate.clone(),
        }
    }
}

/// Read a config override that may be either a rung name or a legacy budget.
///
/// Config keys kept their old names (`computerPipelineThinkingBudgetVerify`) so
/// an existing deployment override keeps working; the value is now a rung, and a
/// bare number is translated through `intensity_from_budget`.
fn parse_intensity_value(raw: &str) -> Option<String> {
    let t = raw.trim();
    if let Ok(n) = t.parse::<u32>() {
        return Some(
            crate::thinking_strategy::intensity_from_budget(n)
                .as_str()
                .to_string(),
        );
    }
    crate::thinking_strategy::ThinkingIntensity::parse(t).map(|i| i.as_str().to_string())
}

/// Static computer-agent runtime config from the agent manifest + settings.
///
/// Model and thinking intensity are **not** here: the computer agent uses the same
/// `agentModeLlm[agentId][mode]` / `agentDefaultModels[agentId]` path as every
/// other agent, resolved by `chat_service::session_model`.
#[derive(Debug, Clone)]
pub struct ComputerModelConfig {
    pub pipeline_llm: ComputerPipelineLlmConfig,
}

impl Default for ComputerModelConfig {
    fn default() -> Self {
        Self {
            pipeline_llm: ComputerPipelineLlmConfig::default(),
        }
    }
}

impl ComputerModelConfig {
    pub fn from_agent_registry(agents: &AgentRegistry) -> Self {
        let mut cfg = Self::default();
        let Some(def) = agents.get("computer").map(|a| a.def()) else {
            return cfg;
        };
        for (k, v) in &def.config {
            match k.as_str() {
                CONFIG_KEY_PIPELINE_MODEL_DECISION if !v.trim().is_empty() => {
                    cfg.pipeline_llm.model_decision = v.trim().to_string();
                }
                CONFIG_KEY_PIPELINE_MODEL_POSITION if !v.trim().is_empty() => {
                    cfg.pipeline_llm.model_position = v.trim().to_string();
                }
                CONFIG_KEY_PIPELINE_MODEL_LOCATE if !v.trim().is_empty() => {
                    cfg.pipeline_llm.model_locate = v.trim().to_string();
                }
                CONFIG_KEY_PIPELINE_PROVIDER_LOCATE if !v.trim().is_empty() => {
                    cfg.pipeline_llm.provider_locate = v.trim().to_string();
                }
                CONFIG_KEY_PIPELINE_THINKING_BUDGET_LOCATE => {
                    if let Some(i) = parse_intensity_value(v) {
                        cfg.pipeline_llm.thinking_intensity_locate = Some(i);
                    }
                }
                CONFIG_KEY_PIPELINE_MODEL_VERIFY if !v.trim().is_empty() => {
                    cfg.pipeline_llm.model_verify = v.trim().to_string();
                }
                CONFIG_KEY_PIPELINE_THINKING_BUDGET_POSITION => {
                    if let Some(i) = parse_intensity_value(v) {
                        cfg.pipeline_llm.thinking_intensity_position = Some(i);
                    }
                }
                CONFIG_KEY_PIPELINE_THINKING_BUDGET_VERIFY => {
                    if let Some(i) = parse_intensity_value(v) {
                        cfg.pipeline_llm.thinking_intensity_verify = Some(i);
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// 按当前档位覆盖三个槽位（定位 / 定位验证 / 动作验证）。
    ///
    /// 在 `apply_platform_pipeline_llm` **之后**调用：先铺全局值，再用档位值盖。
    /// 空字段不覆盖 —— 用户只改一项时，其余仍走全局。
    pub fn apply_tier_overrides(
        &mut self,
        settings: &crate::models::ModelSettings,
        p: &crate::models::ComputerPipelineLlmSettings,
        mode: &str,
    ) {
        let Some(t) = p.by_tier.get(mode.trim()) else {
            return;
        };
        if let Some((model, provider)) = resolve_slot(
            settings,
            &t.locate_model_id,
            &t.locate_provider_id,
            &t.locate,
        ) {
            self.pipeline_llm.model_locate = model;
            self.pipeline_llm.provider_locate = provider;
        }
        if let Some((model, provider)) = resolve_slot(
            settings,
            &t.locate_verify_model_id,
            &t.locate_verify_provider_id,
            &t.locate_verify,
        ) {
            self.pipeline_llm.model_locate_verify = model;
            self.pipeline_llm.provider_locate_verify = provider;
        }
        if let Some((model, provider)) = resolve_slot(
            settings,
            &t.verify_model_id,
            &t.verify_provider_id,
            &t.verify,
        ) {
            self.pipeline_llm.model_verify = model;
            self.pipeline_llm.provider_verify = provider;
        }
        if t.locate_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_locate = t.locate_thinking_intensity.clone();
        }
        if t.locate_verify_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_locate_verify =
                t.locate_verify_thinking_intensity.clone();
        }
        if t.verify_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_verify = t.verify_thinking_intensity.clone();
        }
    }

    /// Override Advanced pipeline phase models from platform `computerPipelineLlm`.
    ///
    /// 每个阶段先看 `*ModelId`，没有 id 才用老的 `model` + `providerId`；两者都过
    /// [`crate::models::resolve_model_ref`]，解析不出来就当没配。
    pub fn apply_platform_pipeline_llm(
        &mut self,
        settings: &crate::models::ModelSettings,
        p: &crate::models::ComputerPipelineLlmSettings,
    ) {
        if let Some((model, provider)) =
            resolve_slot(settings, &p.decision_model_id, &p.decision_provider_id, &p.decision)
        {
            self.pipeline_llm.model_decision = model;
            self.pipeline_llm.provider_decision = provider;
        }
        if let Some((model, provider)) =
            resolve_slot(settings, &p.position_model_id, &p.position_provider_id, &p.position)
        {
            self.pipeline_llm.model_position = model;
            self.pipeline_llm.provider_position = provider;
        }
        if let Some((model, provider)) =
            resolve_slot(settings, &p.verify_model_id, &p.verify_provider_id, &p.verify)
        {
            self.pipeline_llm.model_verify = model;
            self.pipeline_llm.provider_verify = provider;
        }
        if p.position_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_position = p.position_thinking_intensity.clone();
        }
        if p.verify_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_verify = p.verify_thinking_intensity.clone();
        }
        // Locate: an empty model means "inherit the agent model", which is the
        // default — so we only override when the user actually picked one.
        if let Some((model, provider)) =
            resolve_slot(settings, &p.locate_model_id, &p.locate_provider_id, &p.locate)
        {
            self.pipeline_llm.model_locate = model;
            self.pipeline_llm.provider_locate = provider;
        }
        // `Some("off")` means 「explicitly off」 and must survive; only an absent
        // value falls through to the built-in default.
        if p.locate_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_locate = p.locate_thinking_intensity.clone();
        }
        // Locate verifier: empty model/provider follow the locate phase.
        if let Some((model, provider)) = resolve_slot(
            settings,
            &p.locate_verify_model_id,
            &p.locate_verify_provider_id,
            &p.locate_verify,
        ) {
            self.pipeline_llm.model_locate_verify = model;
            self.pipeline_llm.provider_locate_verify = provider;
        }
        if p.locate_verify_thinking_intensity.is_some() {
            self.pipeline_llm.thinking_intensity_locate_verify =
                p.locate_verify_thinking_intensity.clone();
        }
    }
}

/// 一个阶段槽位 → `(模型名, 服务商)`；未配置或解析不出来返回 `None`。
///
/// 只走 [`crate::models::resolve_model_ref`]：`*ModelId` 优先，老形状兜底。
fn resolve_slot(
    settings: &crate::models::ModelSettings,
    model_id: &Option<String>,
    provider_id: &str,
    model: &str,
) -> Option<(String, String)> {
    crate::models::resolve_model_ref(settings, model_id.as_deref(), provider_id, model)
        .map(|resolved| (resolved.model, resolved.provider_id))
}

#[derive(Debug, Clone)]
pub struct VerifyOutcome {
    pub step_result: String,
    pub cause: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedVerify {
    pub step_result: String,
    pub cause: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ActionRecord {
    pub tool_name: String,
    pub goal: String,
    pub action: Option<String>,
    pub coords: Option<(i32, i32)>,
    pub verify_result: Option<VerifyOutcome>,
    pub extra_args_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LockedGoal {
    pub fingerprint: String,
    pub label: String,
}

/// Per-conversation computer-agent runtime state (tool history + give-up state).
#[derive(Debug, Clone)]
pub struct ComputerRuntime {
    pub task_error_streak: u32,
    pub locked_goal: Option<LockedGoal>,
    histories: Vec<ActionRecord>,
    /// Goal of the last desktop tool executed (for lock counting).
    pub last_executed_goal: Option<String>,
    /// Fail streak for the current goal before lock engages.
    goal_fail_fingerprint: Option<String>,
    goal_fail_streak: u32,
    /// Set to true when repetition_count reaches GIVE_UP_THRESHOLD;
    /// the outer loop reads this to exit with a user-guidance request.
    pub should_give_up: bool,
    /// Archived failed-attempt summary after user guidance reset; shown in
    /// `[Recent desktop tool calls]` but excluded from repetition counting.
    give_up_reference: Option<String>,
}

impl Default for ComputerRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl ComputerRuntime {
    pub fn new() -> Self {
        Self {
            task_error_streak: 0,
            locked_goal: None,
            histories: Vec::new(),
            last_executed_goal: None,
            goal_fail_fingerprint: None,
            goal_fail_streak: 0,
            should_give_up: false,
            give_up_reference: None,
        }
    }

    pub fn give_up_reference(&self) -> Option<&str> {
        self.give_up_reference.as_deref()
    }

    pub fn history(&self) -> &[ActionRecord] {
        &self.histories
    }

    pub fn push_action(&mut self, record: ActionRecord) {
        self.auto_close_all_open_rows_before_push();
        let v = &mut self.histories;
        v.push(record);
        if v.len() > MAX_TIER_HISTORY {
            v.remove(0);
        }
    }

    /// Close every open row before a new desktop action (never verified — `skipped`).
    pub fn auto_close_all_open_rows_before_push(&mut self) {
        let n = auto_close_all_open_rows_slice(&mut self.histories);
        if n > 0 {
            log::warn!(
                "computer: auto-closed {n} open history row(s) as verify skipped before new desktop action"
            );
        }
    }

    /// Close stale open rows, keeping the newest open row for verify this turn.
    pub fn auto_close_stale_open_rows(&mut self) {
        let n = auto_close_stale_open_rows_slice(&mut self.histories);
        if n > 0 {
            log::warn!(
                "computer: auto-closed {n} stale open history row(s) as verify skipped (kept newest open)"
            );
        }
    }

    /// Backfill verify outcome into the newest open history row. Returns true when stored.
    pub fn backfill_newest_open_verify(&mut self, outcome: VerifyOutcome) -> bool {
        if outcome.step_result == "pending" {
            return false;
        }
        let v = &mut self.histories;
        let Some(idx) = v.iter().rposition(|r| r.verify_result.is_none()) else {
            log::warn!("computer: host verify ignored — no open verifying row to close");
            return false;
        };
        if v[idx].verify_result.is_some() {
            return false;
        }
        v[idx].verify_result = Some(outcome);
        true
    }

    /// Backfill one verify outcome into **every** open row in the batch.
    ///
    /// A turn may emit several desktop tools. One verify pass judges the batch by
    /// comparing the frame before it with the frame after it, so its conclusion
    /// covers all of them. Writing it only to the newest row left the earlier rows
    /// marked `skipped`, which reads as "not verified" — the opposite of what
    /// happened.
    pub fn backfill_batch_open_verify(&mut self, outcome: VerifyOutcome) -> usize {
        if outcome.step_result == "pending" {
            return 0;
        }
        let v = &mut self.histories;
        let mut filled = 0;
        for row in v.iter_mut() {
            if row.verify_result.is_none() {
                row.verify_result = Some(outcome.clone());
                filled += 1;
            }
        }
        if filled == 0 {
            log::warn!("computer: host verify ignored — no open verifying row to close");
        }
        filled
    }

    /// Back-compat alias — prefer [`backfill_newest_open_verify`].
    pub fn backfill_last_verify(&mut self, outcome: VerifyOutcome) {
        let _ = self.backfill_newest_open_verify(outcome);
    }

    /// Normalize `tool_args.goal` for fingerprinting.
    pub fn fingerprint_goal(goal: &str) -> String {
        let normalized = normalize_goal_text(goal);
        stable_hash_hex16(&normalized)
    }

    pub fn locked_goal_label(&self) -> Option<&str> {
        self.locked_goal.as_ref().map(|l| l.label.as_str())
    }

    pub fn locked_goal_dynamic_block(&self) -> Option<String> {
        let lock = self.locked_goal.as_ref()?;
        Some(format!(
            "[LOCKED GOAL]\nYou must complete this goal before starting any other goal:\n\"{}\"\nEvery desktop tool this turn must use the same goal string until Verify reports pass for that goal.",
            lock.label.replace('"', "\\\"")
        ))
    }

    fn effective_repetition_count(
        sidecar_repetition_count: Option<u32>,
        host_repetition_count: u32,
    ) -> u32 {
        match sidecar_repetition_count {
            // Sidecar reads prompt text and may count archived give-up rows; host history wins when higher.
            Some(sidecar) if sidecar > host_repetition_count => host_repetition_count,
            Some(sidecar) => sidecar.max(host_repetition_count),
            None => host_repetition_count,
        }
    }

    pub fn on_round_complete(
        &mut self,
        _config: &ComputerModelConfig,
        parsed: Option<&ParsedVerify>,
        last_tool_goal: Option<&str>,
        sidecar_repetition_count: Option<u32>,
        host_repetition_count: u32,
    ) {
        let Some(pv) = parsed else {
            return;
        };
        let step = pv.step_result.as_str();
        let is_fail = step == "fail";
        let is_pass = step == "pass";

        if is_fail {
            if let Some(goal) = last_tool_goal.map(str::trim).filter(|s| !s.is_empty()) {
                let fp = Self::fingerprint_goal(goal);
                if self
                    .locked_goal
                    .as_ref()
                    .is_some_and(|l| l.fingerprint == fp)
                {
                    self.task_error_streak = self.task_error_streak.saturating_add(1);
                } else if self.locked_goal.is_none() {
                    if self.goal_fail_fingerprint.as_deref() == Some(fp.as_str()) {
                        self.goal_fail_streak = self.goal_fail_streak.saturating_add(1);
                    } else {
                        self.goal_fail_fingerprint = Some(fp.clone());
                        self.goal_fail_streak = 1;
                    }
                    if self.goal_fail_streak > GOAL_LOCK_THRESHOLD {
                        log::info!("computer tier: lock goal \"{}\" (fp={fp})", goal);
                        self.locked_goal = Some(LockedGoal {
                            fingerprint: fp,
                            label: goal.to_string(),
                        });
                        self.task_error_streak = self.goal_fail_streak;
                    }
                }
            }
        } else if is_pass {
            self.should_give_up = false;
            let unlock = self.locked_goal.is_none()
                || goal_matches_lock(last_tool_goal, self.locked_goal.as_ref());
            if unlock {
                self.locked_goal = None;
                self.task_error_streak = 0;
                self.goal_fail_fingerprint = None;
                self.goal_fail_streak = 0;
                log::info!("computer: goal verify pass — cleared goal lock");
            }
        }

        if !is_pass {
            let effective_rep =
                Self::effective_repetition_count(sidecar_repetition_count, host_repetition_count);
            if effective_rep >= GIVE_UP_THRESHOLD {
                log::info!(
                    "computer tier: give up — effective repetition={effective_rep} >= {GIVE_UP_THRESHOLD} (sidecar={:?} host={host_repetition_count})",
                    sidecar_repetition_count,
                );
                self.should_give_up = true;
            }
        }
    }

    /// Full runtime reset when the user sends new guidance after give-up or a stuck loop.
    /// Clears streaks and tier history; archives prior failed ops into `give_up_reference`.
    pub fn reset_for_new_user_guidance(&mut self) {
        let reference = self.build_give_up_reference_block();
        self.histories.clear();
        self.task_error_streak = 0;
        self.locked_goal = None;
        self.goal_fail_fingerprint = None;
        self.goal_fail_streak = 0;
        self.should_give_up = false;
        self.last_executed_goal = None;
        self.give_up_reference = reference;
        log::info!(
            "computer: reset for new user guidance (give_up_reference={})",
            self.give_up_reference.is_some()
        );
    }

    fn build_give_up_reference_block(&self) -> Option<String> {
        let all_rows: Vec<&ActionRecord> = self.histories.iter().collect();
        if all_rows.is_empty() {
            return None;
        }

        let mut lines = Vec::new();
        if self.should_give_up {
            lines.push("Stop reason: repetition exhausted — user guidance requested.".to_string());
        }
        if let Some(lock) = &self.locked_goal {
            lines.push(format!(
                "Locked goal at reset: \"{}\"",
                escape_goal(&lock.label)
            ));
        }

        let fail_rows: Vec<_> = all_rows
            .iter()
            .filter(|r| {
                r.verify_result
                    .as_ref()
                    .is_some_and(|v| verify_counts_toward_repetition_count(v.step_result.as_str()))
            })
            .collect();

        if fail_rows.is_empty() {
            lines.push("Recent operations before reset (reference only):".to_string());
            for r in &all_rows {
                lines.push(format!("  - {}", format_history_line(r)));
            }
        } else {
            lines.push(
                "Failed operations (do not repeat — change tool or target element in Next):"
                    .to_string(),
            );
            for r in fail_rows {
                lines.push(format!("  - {}", format_history_line(r)));
            }
        }
        Some(lines.join("\n"))
    }

    /// Test helper: append a history row without auto-closing open rows.
    #[cfg(test)]
    pub fn test_push_open_row(&mut self, record: ActionRecord) {
        self.histories.push(record);
    }
}

pub fn goal_matches_lock(goal: Option<&str>, lock: Option<&LockedGoal>) -> bool {
    let Some(g) = goal.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(lock) = lock else {
        return false;
    };
    ComputerRuntime::fingerprint_goal(g) == lock.fingerprint
}

fn normalize_goal_text(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut prev_space = false;
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_space = false;
        } else if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        }
    }
    out.trim().to_string()
}

fn stable_hash_hex16(s: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn verify_counts_toward_repetition_count(step: &str) -> bool {
    step == "fail"
}

fn verify_outcome_skipped() -> VerifyOutcome {
    VerifyOutcome {
        step_result: "skipped".into(),
        cause: None,
    }
}

/// Mark every open row as skipped (before pushing a new desktop action).
fn auto_close_all_open_rows_slice(records: &mut [ActionRecord]) -> u32 {
    let mut n = 0u32;
    for r in records.iter_mut() {
        if r.verify_result.is_none() {
            r.verify_result = Some(verify_outcome_skipped());
            n = n.saturating_add(1);
        }
    }
    n
}

/// Mark older open rows as skipped; keep the newest open row for verify this turn.
fn auto_close_stale_open_rows_slice(records: &mut [ActionRecord]) -> u32 {
    let open_indices: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| r.verify_result.is_none())
        .map(|(i, _)| i)
        .collect();
    if open_indices.len() <= 1 {
        return 0;
    }
    let keep = *open_indices.last().unwrap();
    let mut n = 0u32;
    for (i, r) in records.iter_mut().enumerate() {
        if r.verify_result.is_none() && i != keep {
            r.verify_result = Some(verify_outcome_skipped());
            n = n.saturating_add(1);
        }
    }
    n
}

/// Count verify-fail rows for the same goal as the newest history row.
pub fn same_goal_repetition_count_in_history(records: &[ActionRecord]) -> u32 {
    let Some(last) = records.last() else {
        return 0;
    };
    let goal = last.goal.as_str();
    records
        .iter()
        .filter(|r| r.goal == goal)
        .filter(|r| {
            r.verify_result
                .as_ref()
                .is_some_and(|v| verify_counts_toward_repetition_count(v.step_result.as_str()))
        })
        .count() as u32
}

/// Back-compat alias for [`same_goal_repetition_count_in_history`].
pub fn same_goal_fail_count_in_history(records: &[ActionRecord]) -> u32 {
    same_goal_repetition_count_in_history(records)
}

/// Build the desktop tool history block for `[CUR_SCREEN]`.
pub fn format_history_block(
    records: &[ActionRecord],
    give_up_reference: Option<&str>,
) -> Option<String> {
    if records.is_empty() && give_up_reference.is_none() {
        return None;
    }
    let mut lines = vec![
        "[Recent desktop tool calls — ordered oldest to newest; repetition uses goal; coordinates are logical screen pixels; overlay indices are not comparable across turns.]".to_string(),
        "Verify suffix: only the newest row may show verify: verifying; verify: skipped = never verified; verify: verified - * = closed — do not re-verify or re-report.".to_string(),
    ];
    if let Some(ref_block) = give_up_reference {
        lines.push(
            "[Prior attempt — give up reference; host-maintained after user guidance; do NOT re-verify or re-report these rows. Use in Next to avoid repeating failed tool+target combinations.]".to_string(),
        );
        for line in ref_block.lines() {
            if !line.trim().is_empty() {
                lines.push(format!("  {line}"));
            }
        }
    }
    if records.is_empty() {
        if give_up_reference.is_some() {
            lines.push(
                "[Current session — no desktop tool calls yet after user guidance.]".to_string(),
            );
        }
    } else {
        if give_up_reference.is_some() {
            lines.push(
                "[Current session — fresh after user guidance; verify only rows below.]"
                    .to_string(),
            );
        }
        for (i, r) in records.iter().enumerate() {
            lines.push(format!("  {}: {}", i + 1, format_history_line(r)));
        }
    }
    Some(lines.join("\n"))
}

fn format_history_line(r: &ActionRecord) -> String {
    let mut base = format!("{} goal=\"{}\"", r.tool_name, escape_goal(&r.goal));
    if let Some(ref a) = r.action {
        if !a.is_empty() {
            base.push_str(&format!(" action=\"{}\"", escape_goal(a)));
        }
    }
    if let Some((x, y)) = r.coords {
        base.push_str(&format!(" at ({x}, {y})"));
    } else if let Some(ref hint) = r.extra_args_hint {
        if !hint.is_empty() {
            base.push_str(&format!(" {hint}"));
        }
    }
    base.push_str(" | ");
    base.push_str(&format_verify_suffix(r.verify_result.as_ref()));
    base
}

fn escape_goal(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn format_verify_suffix(v: Option<&VerifyOutcome>) -> String {
    let Some(v) = v else {
        return "verify: verifying".into();
    };
    match v.step_result.as_str() {
        "skipped" => "verify: skipped".into(),
        "pass" => "verify: verified - pass".into(),
        "n/a" => "verify: verified - n/a".into(),
        "fail" => {
            if let Some(ref c) = v.cause {
                if !c.is_empty() {
                    // Keep `fail` in the text: `verified - at_edge` reads like a
                    // success, and the planner skips past it.
                    return format!("verify: verified - fail ({c})");
                }
            }
            "verify: verified - fail".into()
        }
        other => format!("verify: verified - {other}"),
    }
}

/// Extract `Step result:` and optional `Cause:` from thoughts text.
pub fn parse_verify_from_thoughts(thoughts: &str) -> Option<ParsedVerify> {
    let step = extract_field_line(thoughts, "Step result:")?;
    let step_result = step
        .split_whitespace()
        .next()
        .unwrap_or("n/a")
        .trim_matches(|c: char| c == '.' || c == ';')
        .to_string();
    if step_result.is_empty() {
        return None;
    }
    let cause = extract_field_line(thoughts, "Cause:")
        .map(|s| {
            s.trim()
                .trim_matches(|c: char| c == '.' || c == ';')
                .to_string()
        })
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("—") && !s.eq_ignore_ascii_case("-"));
    Some(ParsedVerify { step_result, cause })
}

fn extract_field_line(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(key) {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Build a [`ActionRecord`] from tool invocation (session-normalized coords).
pub fn normalize_tool_record(
    tool_name: &str,
    args: &Value,
    vision: &VisionState,
) -> Option<ActionRecord> {
    // `action` 是现在唯一的「这次调用要做什么」字段；`goal` 是旧名字，旧会话的
    // 历史行里还带着它。两个都读，缺了才丢弃记录 —— 只认 `goal` 会让新 schema
    // 下的每一次鼠标操作都从 `[Recent desktop tool calls]` 里消失。
    let goal = args
        .get("goal")
        .and_then(|v| v.as_str())
        .or_else(|| args.get("action").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim();
    if goal.is_empty() {
        log::warn!("computer tier history: skip record — no goal/action on {tool_name}");
        return None;
    }
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let coords = extract_normalized_coords(args, vision);
    let extra_args_hint = if coords.is_none() {
        Some(compact_non_coord_args(args))
    } else {
        None
    };
    Some(ActionRecord {
        tool_name: tool_name.to_string(),
        goal: goal.to_string(),
        action,
        coords,
        verify_result: None,
        extra_args_hint,
    })
}

fn extract_normalized_coords(args: &Value, vision: &VisionState) -> Option<(i32, i32)> {
    if let (Some(x), Some(y)) = (
        args.get("x").and_then(|v| v.as_f64()),
        args.get("y").and_then(|v| v.as_f64()),
    ) {
        return normalized_pair(vision, x as f32, y as f32);
    }
    None
}

fn normalized_pair(_vision: &VisionState, x: f32, y: f32) -> Option<(i32, i32)> {
    Some((x.round() as i32, y.round() as i32))
}

fn compact_non_coord_args(args: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(keys) = args.get("keys").and_then(|v| v.as_str()) {
        parts.push(format!("keys=\"{keys}\""));
    }
    if let Some(sec) = args.get("seconds").and_then(|v| v.as_f64()) {
        parts.push(format!("seconds={sec}"));
    }
    if let Some(text) = args.get("text").and_then(|v| v.as_str()) {
        let t = if text.chars().count() > 40 {
            format!("{}…", text.chars().take(40).collect::<String>())
        } else {
            text.to_string()
        };
        parts.push(format!("text=\"{t}\""));
    }
    if parts.is_empty() {
        if let Some(obj) = args.as_object() {
            let keys: Vec<_> = obj
                .keys()
                .filter(|k| *k != "goal" && *k != "action" && *k != "method" && *k != "human_like")
                .take(4)
                .collect();
            if !keys.is_empty() {
                return format!(
                    "({})",
                    keys.iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                );
            }
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_normalizes_case_and_space() {
        let a = ComputerRuntime::fingerprint_goal("Open  Settings");
        let b = ComputerRuntime::fingerprint_goal("open settings");
        assert_eq!(a, b);
    }

    #[test]
    fn record_falls_back_to_action_when_goal_is_absent() {
        // 鼠标工具的 schema 现在只有 `action`（`goal` 已并入它）。历史行仍要
        // 记下来 —— 只认 `goal` 会让每一次点击都从 `[Recent desktop tool calls]`
        // 里消失，模型下一轮就看不到自己刚做过什么。
        let vision = VisionState::default();
        let rec = normalize_tool_record(
            "mouse_click_at",
            &serde_json::json!({
                "target_desc": "按键 9",
                "bbox": [270, 660, 295, 700],
                "action": "点击底部键盘的数字 9"
            }),
            &vision,
        )
        .expect("action alone must still produce a record");
        assert_eq!(rec.goal, "点击底部键盘的数字 9");
    }

    #[test]
    fn record_prefers_goal_when_both_are_present() {
        // 旧会话/旧 schema 的调用两个字段都在，`goal` 仍是权威值。
        let vision = VisionState::default();
        let rec = normalize_tool_record(
            "mouse_click_at",
            &serde_json::json!({
                "bbox": [1, 2, 3, 4],
                "goal": "打开设置",
                "action": "click"
            }),
            &vision,
        )
        .expect("goal present");
        assert_eq!(rec.goal, "打开设置");
    }

    #[test]
    fn parse_verify_extracts_step_and_cause() {
        let t = "Verify:\nStep result: fail\nCause: precision_miss\n";
        let p = parse_verify_from_thoughts(t).unwrap();
        assert_eq!(p.step_result, "fail");
        assert_eq!(p.cause.as_deref(), Some("precision_miss"));
    }

    #[test]
    fn format_history_includes_goal_and_coords() {
        let r = ActionRecord {
            tool_name: "mouse_click_at".into(),
            goal: "Open Settings".into(),
            action: Some("click".into()),
            coords: Some((412, 680)),
            verify_result: Some(VerifyOutcome {
                step_result: "fail".into(),
                cause: Some("precision_miss".into()),
            }),
            extra_args_hint: None,
        };
        let line = format_history_line(&r);
        assert!(line.contains("goal=\"Open Settings\""));
        assert!(line.contains("at (412, 680)"));
        assert!(line.contains("verify: verified - fail (precision_miss)"));
    }

    #[test]
    fn tier_stays_after_four_fails() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        for _ in 0..4 {
            rt.on_round_complete(
                &config,
                Some(&ParsedVerify {
                    step_result: "fail".into(),
                    cause: Some("precision_miss".into()),
                }),
                Some("open settings"),
                None,
                0,
            );
        }
    }

    #[test]
    fn primary_history_shows_fail_cause_in_verify_suffix() {
        let r = ActionRecord {
            tool_name: "mouse_click_at".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: Some(VerifyOutcome {
                step_result: "fail".into(),
                cause: Some("precision_miss".into()),
            }),
            extra_args_hint: None,
        };
        let line = format_history_line(&r);
        assert!(line.contains("verify: verified - fail (precision_miss)"));
    }

    #[test]
    fn same_goal_repetition_count_sums_only_fail_rows() {
        let mk = |goal: &str, step: &str| ActionRecord {
            tool_name: "mouse_click_index".into(),
            goal: goal.into(),
            action: Some("click".into()),
            coords: None,
            verify_result: Some(VerifyOutcome {
                step_result: step.into(),
                cause: None,
            }),
            extra_args_hint: None,
        };
        let records = vec![
            mk("open settings", "pass"),
            mk("open settings", "fail"),
            mk("open settings", "n/a"),
        ];
        assert_eq!(same_goal_repetition_count_in_history(&records), 1);
        let switched = vec![
            mk("open settings", "fail"),
            mk("open settings", "n/a"),
            mk("other", "fail"),
        ];
        assert_eq!(same_goal_repetition_count_in_history(&switched), 1);
    }

    #[test]
    fn open_row_shows_verifying_suffix() {
        let r = ActionRecord {
            tool_name: "mouse_click_index".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        };
        let line = format_history_line(&r);
        assert!(line.contains("verify: verifying"));
    }

    #[test]
    fn skipped_row_shows_skipped_not_verified() {
        let r = ActionRecord {
            tool_name: "mouse_click_index".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: Some(VerifyOutcome {
                step_result: "skipped".into(),
                cause: None,
            }),
            extra_args_hint: None,
        };
        let line = format_history_line(&r);
        assert!(line.contains("verify: skipped"));
        assert!(!line.contains("verified"));
    }

    #[test]
    fn push_action_closes_open_rows_as_skipped() {
        let mut rt = ComputerRuntime::new();
        rt.push_action(ActionRecord {
            tool_name: "a".into(),
            goal: "g1".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        rt.push_action(ActionRecord {
            tool_name: "b".into(),
            goal: "g2".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        let records = rt.history();
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0].verify_result.as_ref().unwrap().step_result,
            "skipped"
        );
        assert!(records[1].verify_result.is_none());
    }

    #[test]
    fn backfill_newest_open_targets_newest_not_oldest() {
        let mut rt = ComputerRuntime::new();
        rt.test_push_open_row(ActionRecord {
            tool_name: "a".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        rt.test_push_open_row(ActionRecord {
            tool_name: "b".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        let applied = rt.backfill_newest_open_verify(VerifyOutcome {
            step_result: "pass".into(),
            cause: None,
        });
        assert!(applied);
        let records = rt.history();
        assert!(records[0].verify_result.is_none());
        assert_eq!(
            records[1].verify_result.as_ref().unwrap().step_result,
            "pass"
        );
    }

    #[test]
    fn backfill_pending_does_not_close_row() {
        let mut rt = ComputerRuntime::new();
        rt.push_action(ActionRecord {
            tool_name: "a".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        let applied = rt.backfill_newest_open_verify(VerifyOutcome {
            step_result: "pending".into(),
            cause: None,
        });
        assert!(!applied);
        assert!(rt.history()[0].verify_result.is_none());
    }

    #[test]
    fn backfill_skipped_closes_row() {
        // The three Verify-skip paths — grounding failed, the Verify LLM errored,
        // and host verify disabled — all write `skipped`. If this stopped closing
        // the row, it would render `verify: verifying` forever, which is the
        // state the prompt used to forbid new desktop tools under: the agent
        // could not retry the very step that failed.
        let mut rt = ComputerRuntime::new();
        rt.push_action(ActionRecord {
            tool_name: "a".into(),
            goal: "g".into(),
            action: None,
            coords: None,
            verify_result: None,
            extra_args_hint: None,
        });
        let closed = rt.backfill_batch_open_verify(VerifyOutcome {
            step_result: "skipped".into(),
            cause: Some("verify unavailable: 500".into()),
        });
        assert_eq!(closed, 1, "skipped must close the open row");
        assert_eq!(
            rt.history()[0]
                .verify_result
                .as_ref()
                .map(|v| v.step_result.as_str()),
            Some("skipped")
        );
    }

    #[test]
    fn skipped_does_not_count_toward_repetition() {
        let records = vec![
            ActionRecord {
                tool_name: "t".into(),
                goal: "same".into(),
                action: None,
                coords: None,
                verify_result: Some(VerifyOutcome {
                    step_result: "skipped".into(),
                    cause: None,
                }),
                extra_args_hint: None,
            },
            ActionRecord {
                tool_name: "t".into(),
                goal: "same".into(),
                action: None,
                coords: None,
                verify_result: Some(VerifyOutcome {
                    step_result: "fail".into(),
                    cause: None,
                }),
                extra_args_hint: None,
            },
        ];
        assert_eq!(same_goal_repetition_count_in_history(&records), 1);
    }

    #[test]
    fn stale_auto_close_keeps_newest_open() {
        let mut records = vec![
            ActionRecord {
                tool_name: "a".into(),
                goal: "g".into(),
                action: None,
                coords: None,
                verify_result: None,
                extra_args_hint: None,
            },
            ActionRecord {
                tool_name: "b".into(),
                goal: "g".into(),
                action: None,
                coords: None,
                verify_result: None,
                extra_args_hint: None,
            },
        ];
        let n = auto_close_stale_open_rows_slice(&mut records);
        assert_eq!(n, 1);
        assert_eq!(
            records[0].verify_result.as_ref().unwrap().step_result,
            "skipped"
        );
        assert!(records[1].verify_result.is_none());
    }

    #[test]
    fn history_block_keeps_verify_only_in_history_rows() {
        let records = vec![ActionRecord {
            tool_name: "mouse_click_index".into(),
            goal: "Open Settings".into(),
            action: Some("click settings icon".into()),
            coords: Some((400, 300)),
            verify_result: Some(VerifyOutcome {
                step_result: "fail".into(),
                cause: Some("unexpected_change".into()),
            }),
            extra_args_hint: None,
        }];
        let block = format_history_block(&records, None).unwrap();
        // Unknown causes keep the `fail (...)` shape so the suffix still reads
        // as a failure rather than a success.
        assert!(block.contains("verify: verified - fail (unexpected_change)"));
        assert!(!block.contains("Last verify result (previous round):"));
    }

    #[test]
    fn on_round_complete_sets_give_up_when_effective_repetition_reaches_threshold() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        rt.on_round_complete(
            &config,
            Some(&ParsedVerify {
                step_result: "fail".into(),
                cause: None,
            }),
            Some("same goal"),
            Some(5),
            5,
        );
        assert!(rt.should_give_up);
    }

    #[test]
    fn on_round_complete_ignores_inflated_sidecar_repetition_count() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        rt.on_round_complete(
            &config,
            Some(&ParsedVerify {
                step_result: "fail".into(),
                cause: None,
            }),
            Some("same goal"),
            Some(5),
            1,
        );
        assert!(
            !rt.should_give_up,
            "sidecar must not exceed host history for give-up"
        );
    }

    #[test]
    fn on_round_complete_give_up_uses_host_count_when_sidecar_missing() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        rt.on_round_complete(
            &config,
            Some(&ParsedVerify {
                step_result: "fail".into(),
                cause: None,
            }),
            Some("same goal"),
            None,
            5,
        );
        assert!(rt.should_give_up);
    }

    #[test]
    fn on_round_complete_clears_give_up_on_verify_pass() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        rt.should_give_up = true;
        rt.on_round_complete(
            &config,
            Some(&ParsedVerify {
                step_result: "pass".into(),
                cause: None,
            }),
            Some("same goal"),
            Some(5),
            5,
        );
        assert!(!rt.should_give_up);
    }

    #[test]
    fn reset_for_new_user_guidance_clears_streaks_and_archives_reference() {
        let mut rt = ComputerRuntime::new();
        rt.task_error_streak = 2;
        rt.goal_fail_streak = 2;
        rt.goal_fail_fingerprint = Some("fp".into());
        rt.should_give_up = true;
        rt.locked_goal = Some(LockedGoal {
            fingerprint: "fp".into(),
            label: "Open app".into(),
        });
        rt.push_action(ActionRecord {
            tool_name: "mouse_click_index".into(),
            goal: "Open app".into(),
            action: Some("click wrong icon".into()),
            coords: None,
            verify_result: Some(VerifyOutcome {
                step_result: "fail".into(),
                cause: Some("wrong_operation".into()),
            }),
            extra_args_hint: None,
        });
        rt.reset_for_new_user_guidance();
        assert!(!rt.should_give_up);
        assert_eq!(rt.task_error_streak, 0);
        assert_eq!(rt.goal_fail_streak, 0);
        assert!(rt.locked_goal.is_none());
        assert!(rt.history().is_empty());
        let reference = rt.give_up_reference().expect("reference");
        assert!(reference.contains("wrong_operation"));
        assert!(reference.contains("Stop reason"));
    }

    #[test]
    fn history_block_includes_give_up_reference_without_live_rows() {
        let reference = "Failed operations (do not repeat):\n  - mouse_click_index goal=\"g\" | verify: verified - wrong_operation";
        let block = format_history_block(&[], Some(reference)).unwrap();
        assert!(block.contains("[Prior attempt — give up reference"));
        assert!(block.contains("wrong_operation"));
        assert!(block.contains("[Current session — no desktop tool calls yet"));
    }

    #[test]
    fn reset_for_new_user_guidance_fresh_repetition_count() {
        let config = ComputerModelConfig::default();
        let mut rt = ComputerRuntime::new();
        for _ in 0..5 {
            rt.push_action(ActionRecord {
                tool_name: "mouse_click_index".into(),
                goal: "same goal".into(),
                action: Some("click".into()),
                coords: None,
                verify_result: Some(VerifyOutcome {
                    step_result: "fail".into(),
                    cause: Some("wrong_operation".into()),
                }),
                extra_args_hint: None,
            });
        }
        assert_eq!(same_goal_repetition_count_in_history(rt.history()), 5);
        rt.should_give_up = true;
        rt.reset_for_new_user_guidance();
        assert_eq!(same_goal_repetition_count_in_history(rt.history()), 0);
        rt.on_round_complete(
            &config,
            Some(&ParsedVerify {
                step_result: "fail".into(),
                cause: Some("wrong_operation".into()),
            }),
            Some("same goal"),
            Some(5),
            0,
        );
        assert!(
            !rt.should_give_up,
            "sidecar rep=5 must not re-trigger give-up after guidance reset"
        );
    }

    #[test]
    fn pipeline_llm_default_models() {
        let cfg = ComputerModelConfig::default();
        assert_eq!(
            cfg.pipeline_llm.model_decision,
            DEFAULT_MODEL_PIPELINE_DECISION
        );
        assert_eq!(
            cfg.pipeline_llm.model_position,
            DEFAULT_MODEL_PIPELINE_POSITION
        );
        assert_eq!(cfg.pipeline_llm.model_verify, DEFAULT_MODEL_PIPELINE_VERIFY);
        assert_eq!(
            cfg.pipeline_llm.thinking_intensity_position.as_deref(),
            Some(PIPELINE_THINKING_INTENSITY_POSITION)
        );
        assert_eq!(
            cfg.pipeline_llm.thinking_intensity_verify.as_deref(),
            Some(PIPELINE_THINKING_INTENSITY_VERIFY)
        );
        assert_eq!(
            cfg.pipeline_llm.thinking_intensity_locate.as_deref(),
            Some(PIPELINE_THINKING_INTENSITY_LOCATE)
        );
    }

    #[test]
    fn pipeline_llm_thinking_for_phase() {
        let cfg = ComputerModelConfig::default();
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Position)
                .as_deref(),
            Some(PIPELINE_THINKING_INTENSITY_POSITION)
        );
        // Verify only answers yes/no on an image it is already looking at, so the
        // default is off — the old budget default of 256 was 「low」 and cost a
        // reasoning pass on every action.
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Verify)
                .as_deref(),
            Some("off")
        );
        // Decision has no pipeline override; it keeps the session-model value.
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Decision),
            None
        );
    }

    #[test]
    fn explicit_off_is_not_the_same_as_inherit() {
        // The bug this locks: `0` used to mean 「off」 for locate and 「unset」 for
        // verify, so picking 「off」 on verify kept the default budget. `Some("off")`
        // and `None` must stay distinguishable end to end.
        let mut cfg = ComputerModelConfig::default();
        cfg.pipeline_llm.thinking_intensity_verify = Some("off".into());
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Verify)
                .as_deref(),
            Some("off")
        );
        cfg.pipeline_llm.thinking_intensity_verify = None;
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Verify),
            None
        );
    }

    #[test]
    fn non_off_intensity_is_honoured() {
        let mut cfg = ComputerModelConfig::default();
        cfg.pipeline_llm.thinking_intensity_verify = Some("low".into());
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Verify)
                .as_deref(),
            Some("low")
        );
        cfg.pipeline_llm.thinking_intensity_locate = Some("high".into());
        assert_eq!(
            cfg.pipeline_llm
                .thinking_intensity_for_phase(PipelineLlmPhase::Locate)
                .as_deref(),
            Some("high")
        );
    }

    #[test]
    fn config_override_accepts_rung_names_and_legacy_numbers() {
        // Deployment overrides kept their `...ThinkingBudget...` key names; the
        // value may now be a rung, and a bare number still maps through
        // `intensity_from_budget`.
        assert_eq!(parse_intensity_value("off").as_deref(), Some("off"));
        assert_eq!(parse_intensity_value("high").as_deref(), Some("high"));
        assert_eq!(parse_intensity_value("0").as_deref(), Some("off"));
        assert_eq!(parse_intensity_value("256").as_deref(), Some("low"));
        assert_eq!(parse_intensity_value("8192").as_deref(), Some("max"));
        assert_eq!(parse_intensity_value("nonsense"), None);
    }

    #[test]
    fn locked_goal_label_returns_goal_text_not_footer() {
        let mut rt = ComputerRuntime::new();
        rt.locked_goal = Some(LockedGoal {
            fingerprint: "abc".into(),
            label: "Open WeChat".into(),
        });
        assert_eq!(rt.locked_goal_label(), Some("Open WeChat"));
        let block = rt.locked_goal_dynamic_block().unwrap();
        assert!(block.contains("Open WeChat"));
        assert_ne!(rt.locked_goal_label(), block.lines().nth(3));
    }
}
