//! Unified trigger request schema and run handle.
//!
//! Every trigger source (Tauri IPC, HTTP Runs API, webhook, cron, IM channel,
//! internal event) normalizes into a [`TriggerRequest`] before reaching
//! [`crate::dispatcher::RunDispatcher::dispatch`]. This mirrors the openclaw
//! `agent` RPC params (idempotency key, lane, trigger kind) and the hermes
//! `MessageEvent` normalization pattern.

use serde::{Deserialize, Serialize};

use crate::models::ChatMessage;
use crate::web_request_auth::WebSessionAuth;

/// Origin of a run. Used for observability logs, hook filtering, and the
/// `runs` table `trigger_source` column. Keep variants in sync with the
/// `TriggerSource` serialization (snake_case).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSource {
    /// Tauri IPC `send_chat` (desktop client).
    Ipc,
    /// HTTP `POST /api/runs` (web client / external REST caller).
    HttpRuns,
    /// Generic inbound webhook (`POST /api/webhooks/:source`).
    Webhook,
    /// Scheduled cron job.
    Cron,
    /// IM channel inbound message (Feishu / DingTalk / WeCom / Weixin).
    Im,
    /// Internal background trigger (curator / memory review / boot checklist).
    Internal,
}

impl TriggerSource {
    /// Runs that execute without an interactive browser request
    /// (webhook, cron, IM, internal idle push / dispatch_internal).
    pub fn is_headless_automation(self) -> bool {
        matches!(self, Self::Webhook | Self::Cron | Self::Im | Self::Internal)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            TriggerSource::Ipc => "ipc",
            TriggerSource::HttpRuns => "http_runs",
            TriggerSource::Webhook => "webhook",
            TriggerSource::Cron => "cron",
            TriggerSource::Im => "im",
            TriggerSource::Internal => "internal",
        }
    }
}

impl std::fmt::Display for TriggerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Source-specific metadata stored alongside the run. Free-form JSON so each
/// trigger source can attach its own fields (cron expr, webhook source id,
/// inbound message id, ...).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerMeta {
    /// Cron job id (when `source == Cron`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Webhook source slug (when `source == Webhook`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_source: Option<String>,
    /// IM inbound dedup id (when `source == Im`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound_id: Option<String>,
    /// Internal trigger label (when `source == Internal`), e.g. `memory_review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_label: Option<String>,
    /// Catch-all for future sources / extra context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

impl TriggerMeta {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Where the final assistant reply should be delivered after the run. IM
/// channels set this so the dispatcher can call the channel outbound adapter
/// from a single `on_run_finished` site (Phase 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(Default)]
pub enum DeliverTarget {
    /// No external delivery; caller reads events from the bus / runs API.
    #[default]
    None,
    /// IM channel reply target (channel + account + conversation key).
    Im {
        channel: String,
        account: String,
        conversation_key: String,
    },
    /// HTTP callback URL (future: webhook result delivery).
    #[allow(dead_code)]
    Webhook { url: String },
}


/// Normalize a hermes-style deliver string. Empty / `"local"` → no IM push.
pub fn normalize_deliver_spec(deliver: Option<&str>) -> Option<&str> {
    deliver
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local"))
}

/// Write `deliver` into `trigger_meta.extra` (merged) and return the in-flight
/// [`DeliverTarget`] marker used by `run_chat` (`im_auto_deliver`).
pub fn apply_deliver_string(meta: &mut TriggerMeta, deliver: Option<&str>) -> DeliverTarget {
    let Some(d) = normalize_deliver_spec(deliver) else {
        return DeliverTarget::None;
    };
    let mut extra = meta.extra.take().unwrap_or_else(|| serde_json::json!({}));
    match extra.as_object_mut() {
        Some(obj) => {
            obj.insert(
                "deliver".to_string(),
                serde_json::Value::String(d.to_string()),
            );
        }
        None => {
            extra = serde_json::json!({ "deliver": d });
        }
    }
    meta.extra = Some(extra);
    resolve_deliver_marker(Some(d))
}

/// In-flight marker only: channel = first segment of the deliver spec.
/// The hook re-parses `trigger_meta.extra.deliver` for the real targets.
pub fn resolve_deliver_marker(deliver: Option<&str>) -> DeliverTarget {
    let Some(d) = normalize_deliver_spec(deliver) else {
        return DeliverTarget::None;
    };
    let channel = d
        .split(',')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if channel.is_empty() {
        return DeliverTarget::None;
    }
    DeliverTarget::Im {
        channel,
        account: "default".to_string(),
        conversation_key: String::new(),
    }
}

/// Unified run request. All trigger sources construct one of these.
///
/// `messages` follows the existing `run_chat` contract: the caller supplies
/// the full in-memory history for the turn (including the new user message as
/// the last entry). The dispatcher does not pull pending user messages from a
/// queue; that responsibility stays with the trigger source.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerRequest {
    /// Caller-provided run id. When `None`, the dispatcher generates a uuid v4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Idempotency key. When set and an existing run has the same key, the
    /// dispatcher returns the existing run handle instead of starting a new
    /// run (borrowed from openclaw `idempotencyKey`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Conversation id. When `None`, the dispatcher derives one from the
    /// trigger source + a stable key (e.g. IM session key). Phase 1 callers
    /// always supply one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub trigger_source: TriggerSource,
    #[serde(default)]
    pub trigger_meta: TriggerMeta,
    /// Lane key for queue serialization. Defaults to the conversation id so
    /// turns in the same conversation run strictly in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub messages: Vec<ChatMessage>,
    #[serde(default, rename = "agentSkillState")]
    pub agent_skill_state: crate::models::AgentSkillState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_agent_id: Option<String>,
    /// Per-conversation performance tier override; unset = global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance_mode: Option<String>,
    #[serde(default)]
    pub tool_rounds_used_single_start: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_inherit_disabled: Option<bool>,
    #[serde(default)]
    pub deliver: DeliverTarget,
    /// Per-browser OAuth session for pointer-server HTTP runs (not serialized).
    #[serde(skip, default)]
    pub web_session_auth: Option<WebSessionAuth>,
    /// 本次请求访问进来的域名（内网/外网区分用，not serialized）。
    /// 没有 HTTP 上下文的触发源（cron / webhook / IM）保持 `None`。
    #[serde(skip, default)]
    pub access_host: Option<String>,
    /// 回合级召唤 override（cron 任务配置）：`Some` 时是本回合专家 / 技能引用的
    /// 唯一事实源，不读 / 不消费 / 不写会话 `session_summons`；回合结束由 guard
    /// 还原会话 overlay 并释放不再使用的专家运行时（见 `apply_session_summons`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_summons: Option<crate::chat_service::app_state::SessionSummons>,
}

/// Immediate response from [`crate::dispatcher::RunDispatcher::dispatch`].
/// Follows the openclaw ack shape: a run is accepted (or reused via
/// idempotency) and the caller subscribes to the event bus for progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunHandle {
    pub run_id: String,
    pub status: RunAcceptStatus,
    /// Set when `idempotency_key` matched an existing run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_run_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunAcceptStatus {
    /// Run was newly accepted and queued.
    Accepted,
    /// Run was already in progress with the same idempotency key.
    Reused,
}

/// Terminal outcome for [`crate::dispatcher::RunDispatcher::wait`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunOutcome {
    Finished {
        run_id: String,
        conversation_id: String,
    },
    Failed {
        run_id: String,
        conversation_id: String,
        error: String,
    },
    Cancelled {
        run_id: String,
        conversation_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::TriggerSource;

    #[test]
    fn headless_automation_includes_internal_like_cron() {
        assert!(TriggerSource::Cron.is_headless_automation());
        assert!(TriggerSource::Webhook.is_headless_automation());
        assert!(TriggerSource::Im.is_headless_automation());
        assert!(TriggerSource::Internal.is_headless_automation());
        assert!(!TriggerSource::Ipc.is_headless_automation());
        assert!(!TriggerSource::HttpRuns.is_headless_automation());
    }
}
