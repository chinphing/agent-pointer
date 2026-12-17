//! Shared types for the Advanced modular pipeline (decision → position → execute → verify).

use crate::agent_instance_scope::AgentInstanceScope;
use crate::agents::computer::ScreenCaptureResult;
use crate::llm_token_stats::ConversationLlmStats;
use serde::{Deserialize, Serialize};

/// Token usage sink for non-streaming pipeline LLM calls (Position / Verify).
pub struct PipelineLlmUsageRecorder<'a> {
    pub stats: &'a mut ConversationLlmStats,
    pub scope: &'a AgentInstanceScope,
    pub source: &'static str,
}

/// Outcome label from the verify module (maps to tier history `verify_result`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionResult {
    Pass,
    Fail,
    Pending,
    Na,
}

impl ActionResult {
    pub fn as_history_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Pending => "pending",
            Self::Na => "n/a",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pass" => Some(Self::Pass),
            "fail" => Some(Self::Fail),
            "pending" => Some(Self::Pending),
            "n/a" | "na" => Some(Self::Na),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCause {
    WrongOperation,
    PrecisionMiss,
    /// Scroll was attempted but the viewport could not move: the content is
    /// already at the edge in that direction. A failure of the content, not of
    /// the action — but still a `fail`, so repetition counting keeps working.
    AtEdge,
}

impl FailureCause {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WrongOperation => "wrong_operation",
            Self::PrecisionMiss => "precision_miss",
            Self::AtEdge => "at_edge",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wrong_operation" => Some(Self::WrongOperation),
            "precision_miss" => Some(Self::PrecisionMiss),
            "at_edge" => Some(Self::AtEdge),
            _ => None,
        }
    }
}

/// Verify module JSON output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyModuleOutput {
    pub action_result: String,
    #[serde(default)]
    pub failure_cause: Option<String>,
    #[serde(default)]
    pub step_summary: Option<String>,
    #[serde(default)]
    pub loading_detected: bool,
    /// Scroll family only: fraction of the target area that moved (0.05 = 5%).
    #[serde(default)]
    pub scroll_moved: Option<f32>,
    /// Scroll family only: `target-heights` | `target-widths` | `screen` | `screen-widths`.
    #[serde(default)]
    pub scroll_unit: Option<String>,
    /// Scroll family only: the before anchor is gone from the after frame — the
    /// jump exceeded a full panel, so the distance cannot be measured.
    #[serde(default)]
    pub scroll_past_panel: Option<bool>,
}

/// Which axis a scroll moved along — picks the notch count to scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAxis {
    Vertical,
    Horizontal,
}

/// How far a scroll actually moved, as reported by the Verify LLM.
///
/// The host owns the arithmetic that turns this into a suggested notch count;
/// the LLM only answers 「content moved how far」, which is the semantic call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollMeasurement {
    /// Fraction of the target area that moved (0.05 = 5%).
    /// Meaningless when `past_panel` is set.
    pub fraction: f32,
    pub axis: ScrollAxis,
    /// 越过一整屏：锚点消失，位移不可测。只减半刻度，不按比例换算。
    pub past_panel: bool,
}

impl ScrollMeasurement {
    /// Parse the Verify LLM's structured fields. Unknown units → `None`: a
    /// guess here would feed the model a made-up notch count.
    pub fn from_module_fields(
        moved: Option<f32>,
        unit: Option<&str>,
        past_panel: Option<bool>,
    ) -> Option<Self> {
        let past_panel = past_panel.unwrap_or(false);
        // 越屏时模型不给数字 —— 轴仍要从 `unit` 取，用来决定缩放哪一根刻度。
        let fraction = if past_panel {
            moved.filter(|f| f.is_finite() && *f >= 0.0).unwrap_or(0.0)
        } else {
            let f = moved?;
            if !f.is_finite() || f < 0.0 {
                return None;
            }
            f
        };
        let axis = match unit?.trim().to_ascii_lowercase().as_str() {
            "target-heights" | "screen" => ScrollAxis::Vertical,
            "target-widths" | "screen-widths" => ScrollAxis::Horizontal,
            _ => return None,
        };
        Some(Self {
            fraction,
            axis,
            past_panel,
        })
    }
}

/// Conclusion stored for the next decision round.
#[derive(Debug, Clone)]
pub struct VerifyConclusion {
    pub action_result: ActionResult,
    pub failure_cause: Option<FailureCause>,
    pub step_summary: Option<String>,
    /// Set only for the scroll family; drives the host-side notch suggestion.
    pub scroll: Option<ScrollMeasurement>,
}

impl VerifyConclusion {
    pub fn from_module_output(out: &VerifyModuleOutput) -> anyhow::Result<Self> {
        let action_result = ActionResult::parse(&out.action_result)
            .ok_or_else(|| anyhow::anyhow!("invalid action_result: {}", out.action_result))?;
        let failure_cause = match action_result {
            ActionResult::Fail => {
                let cause = out
                    .failure_cause
                    .as_deref()
                    .and_then(FailureCause::parse)
                    .ok_or_else(|| anyhow::anyhow!("failure_cause required on fail"))?;
                Some(cause)
            }
            _ => {
                // LLM may include failure_cause even on non-fail; ignore gracefully.
                None
            }
        };
        if matches!(action_result, ActionResult::Pass | ActionResult::Fail)
            && out
                .step_summary
                .as_ref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .is_none()
            {
                return Err(anyhow::anyhow!(
                    "step_summary required on {}",
                    action_result.as_history_str()
                ));
            }
        Ok(Self {
            action_result,
            failure_cause,
            step_summary: out.step_summary.clone(),
            scroll: ScrollMeasurement::from_module_fields(
                out.scroll_moved,
                out.scroll_unit.as_deref(),
                out.scroll_past_panel,
            ),
        })
    }

    pub fn format_for_decision_context(&self) -> String {
        match &self.action_result {
            ActionResult::Pass => format!(
                "pass{}",
                self.step_summary
                    .as_ref()
                    .map(|s| format!(" — {s}"))
                    .unwrap_or_default()
            ),
            ActionResult::Fail => format!(
                "fail ({})",
                self.failure_cause
                    .as_ref()
                    .map(FailureCause::as_str)
                    .unwrap_or("unknown")
            ),
            ActionResult::Pending => "pending".to_string(),
            ActionResult::Na => "n/a".to_string(),
        }
    }

    /// User-visible verify line on the tool card (after host post-execute).
    ///
    /// On failure the summary is appended too: the cause alone says which bucket
    /// the failure fell into, while the summary says what was actually on screen
    /// and why it was read that way. Without it the planner knows *that* it
    /// failed but not *what it was looking at*.
    pub fn verify_line_for_tool_card(&self) -> String {
        match &self.action_result {
            ActionResult::Pass => format!(
                "Verify: pass{}",
                self.step_summary
                    .as_ref()
                    .map(|s| format!(" — {s}"))
                    .unwrap_or_default()
            ),
            ActionResult::Fail => {
                let cause = self
                    .failure_cause
                    .as_ref()
                    .map(FailureCause::as_str)
                    .unwrap_or("unknown");
                match self
                    .step_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(s) => format!("Verify: fail ({cause}) — {s}"),
                    None => format!("Verify: fail ({cause})"),
                }
            }
            ActionResult::Pending => "Verify: pending".to_string(),
            ActionResult::Na => "Verify: n/a".to_string(),
        }
    }
}

/// Where the cached frame came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PipelineCaptureOrigin {
    /// The frame currently shown to the model this round. Written by
    /// `[CUR_SCREEN]` after a fresh capture and after consuming an action-after
    /// frame; never reused by the next round on its own.
    #[default]
    RoundFrame,
    /// A post-action frame captured after a desktop action (verify / host
    /// verify). Only the next round's `[CUR_SCREEN]` may reuse it, once.
    ActionAfter,
}

/// Per-conversation pipeline cache (current-round frame + last verify).
#[derive(Debug, Clone, Default)]
pub struct AdvancedPipelineSession {
    pub cached_capture: Option<ScreenCaptureResult>,
    /// What `cached_capture` represents. Only `ActionAfter` is eligible for
    /// one-shot reuse by the next round's `[CUR_SCREEN]`.
    pub cached_capture_origin: PipelineCaptureOrigin,
    /// When an `ActionAfter` frame was stored. Lets `[CUR_SCREEN]` reuse the
    /// post-action frame from the previous round instead of shooting the same
    /// screen twice, while refusing a frame that has gone stale.
    pub cached_capture_at: Option<std::time::Instant>,
    pub last_verify: Option<VerifyConclusion>,
    pub last_operation_summary: Option<String>,
    /// Sequential round number for this pipeline session (file naming / tracing).
    pub pipeline_round_seq: u32,
    /// Sequential sample number inside the current round.
    ///
    /// One increment per collected episode — a screen dump, a `locate_element`
    /// call, an action verify. Only used to name samples
    /// (`{conv8}_{round}_{msg}_{stage}`); nothing in the pipeline reads it.
    /// Resets on `next_pipeline_round_seq` so every round starts at 1.
    pub msg_seq: u32,
}

/// Which virtual position submit tool the Position LLM called.
/// Execution routing follows this — not field-shape inference alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PositionSubmitRoute {
    #[default]
    Unknown,
    /// `submit_position_at` (x, y)
    At,
    /// `submit_position_xy`
    Xy,
    /// `submit_position_positions`
    Positions,
}

/// Position module JSON output (operation-family-specific fields merged by host).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PositionModuleOutput {
    #[serde(default)]
    pub submit_route: Option<PositionSubmitRoute>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub x1: Option<i32>,
    #[serde(default)]
    pub y1: Option<i32>,
    #[serde(default)]
    pub x2: Option<i32>,
    #[serde(default)]
    pub y2: Option<i32>,
    /// Session coordinate list (drag, modified_click).
    #[serde(default)]
    pub positions: Option<Vec<PositionPoint>>,
}

/// One session-normalized point in a `positions` array.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionPoint {
    pub x: i32,
    pub y: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_conclusion_from_pass_requires_step_summary() {
        let out = VerifyModuleOutput {
            action_result: "pass".into(),
            failure_cause: None,
            step_summary: Some("Toward goal: clicked send".into()),
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        let c = VerifyConclusion::from_module_output(&out).unwrap();
        assert_eq!(c.action_result, ActionResult::Pass);
    }

    #[test]
    fn verify_conclusion_from_fail_requires_cause() {
        let out = VerifyModuleOutput {
            action_result: "fail".into(),
            failure_cause: Some("precision_miss".into()),
            step_summary: Some("click landed on the row above".into()),
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        let c = VerifyConclusion::from_module_output(&out).unwrap();
        assert_eq!(c.failure_cause.map(|x| x.as_str()), Some("precision_miss"));

        // Cause is still mandatory on fail.
        let missing_cause = VerifyModuleOutput {
            action_result: "fail".into(),
            failure_cause: None,
            step_summary: Some("nothing changed".into()),
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        assert!(VerifyConclusion::from_module_output(&missing_cause).is_err());
    }

    #[test]
    fn verify_line_for_tool_card_na() {
        let c = VerifyConclusion {
            action_result: ActionResult::Na,
            failure_cause: None,
            step_summary: None,
            scroll: None,
        };
        assert_eq!(c.verify_line_for_tool_card(), "Verify: n/a");
    }

    #[test]
    fn at_edge_parses_and_shows_cause_plus_observation() {
        // `at_edge` is a fail, so repetition counting keeps working. The suffix
        // must name the cause *and* carry the observation — the planner cannot
        // act on "it failed" alone.
        let out = VerifyModuleOutput {
            action_result: "fail".into(),
            failure_cause: Some("at_edge".into()),
            step_summary: Some("moved 0; footer 已显示全部 visible and static".into()),
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        let c = VerifyConclusion::from_module_output(&out).unwrap();
        assert_eq!(
            c.failure_cause.as_ref().map(|x| x.as_str()),
            Some("at_edge")
        );
        assert_eq!(
            c.verify_line_for_tool_card(),
            "Verify: fail (at_edge) — moved 0; footer 已显示全部 visible and static"
        );
    }

    #[test]
    fn fail_without_a_summary_is_rejected() {
        // The observation is the part the planner acts on, so a fail that only
        // names a cause is not accepted.
        let out = VerifyModuleOutput {
            action_result: "fail".into(),
            failure_cause: Some("wrong_operation".into()),
            step_summary: None,
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        let err = VerifyConclusion::from_module_output(&out).unwrap_err();
        assert!(err.to_string().contains("step_summary"), "{err}");

        // Whitespace-only counts as missing too.
        let blank = VerifyModuleOutput {
            action_result: "fail".into(),
            failure_cause: Some("wrong_operation".into()),
            step_summary: Some("   ".into()),
            loading_detected: false,
            scroll_moved: None,
            scroll_unit: None,
            scroll_past_panel: None,
        };
        assert!(VerifyConclusion::from_module_output(&blank).is_err());
    }

    #[test]
    fn at_edge_rows_count_toward_repetition() {
        // The whole point of modelling the edge as a cause rather than a pass
        // variant: the give-up counter still sees it, so a planner that keeps
        // scrolling a finished list gets stopped.
        use crate::agents::computer::runtime::{
            same_goal_repetition_count_in_history, ActionRecord, VerifyOutcome,
        };
        let row = |step: &str| ActionRecord {
            tool_name: "mouse_scroll_current".into(),
            goal: "scroll to the bottom".into(),
            action: None,
            coords: None,
            extra_args_hint: None,
            verify_result: Some(VerifyOutcome {
                step_result: step.into(),
                cause: if step == "fail" {
                    Some("at_edge".into())
                } else {
                    None
                },
            }),
        };
        assert_eq!(same_goal_repetition_count_in_history(&[row("fail")]), 1);
        assert_eq!(same_goal_repetition_count_in_history(&[row("pass")]), 0);
    }
}
