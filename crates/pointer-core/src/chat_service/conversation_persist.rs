//! Best-effort conversation DB writes from the chat loop (P0 / P2).

use crate::conversation_store;
use crate::models::{ChatMessage, ConversationMeta};

fn store() -> Option<std::sync::Arc<conversation_store::ConversationStore>> {
    match conversation_store::global_store() {
        Ok(s) => Some(s),
        Err(e) => {
            log::warn!("conversation_persist: store unavailable: {e:#}");
            None
        }
    }
}

pub fn append_missing(conversation_id: &str, history: &[ChatMessage]) {
    if let Err(e) = crate::conversation_session::append_missing(conversation_id, history) {
        log::warn!(
            "conversation_persist: append_missing failed conversation_id={conversation_id}: {e:#}"
        );
    }
}

pub fn upsert_message(conversation_id: &str, msg: &ChatMessage) {
    crate::conversation_transcript::upsert_message(conversation_id, msg);
}

/// Patch only `payload.agentTrace` on the lead row (no full ChatMessage clone).
pub fn patch_anchor_agent_trace(conversation_id: &str, message_id: &str, agent_trace_json: &str) {
    let Some(store) = store() else {
        return;
    };
    if let Err(e) = store.patch_message_agent_trace(conversation_id, message_id, agent_trace_json) {
        log::warn!(
            "conversation_persist: patch agent_trace failed conversation_id={conversation_id} message_id={message_id}: {e:#}"
        );
    }
}

pub fn upsert_meta(meta: &ConversationMeta) {
    let Some(store) = store() else {
        return;
    };
    if let Err(e) = store.upsert_meta(meta) {
        log::warn!(
            "conversation_persist: upsert_meta failed conversation_id={}: {e:#}",
            meta.id
        );
    }
}

/// Persist an auto-created workspace path on the conversation row.
///
/// No longer called by the default-workspace path: the default workspace is
/// derived from the identity (`user_data_paths::default_session_workspace`) on
/// every run, so it does not need to be stored. Kept for callers that must pin
/// a scratch path explicitly.
pub fn patch_ephemeral_workspace(conversation_id: &str, workspace_root: &str) {
    let trimmed = workspace_root.trim();
    if trimmed.is_empty() {
        return;
    }
    let Some(store) = store() else {
        return;
    };
    // Read only this conversation's meta row (O(log n) via PK). The previous
    // implementation called store.load_all(), which deserialized every
    // conversation and every message on every chat send — catastrophic at scale.
    let Ok(Some(conv)) = store.load_meta(conversation_id) else {
        log::warn!(
            "conversation_persist: patch_ephemeral_workspace missing conversation_id={conversation_id}"
        );
        return;
    };
    if conv.workspace_root.trim() == trimmed {
        return;
    }
    let mut meta = conv;
    meta.workspace_root = trimmed.to_string();
    meta.workspace_user_set = false;
    meta.workspace_inherit_disabled = true;
    meta.updated_at = chrono::Utc::now().timestamp_millis();
    upsert_meta(&meta);
}

pub fn patch_tool_rounds(
    conversation_id: &str,
    tool_rounds_used: u32,
    updated_at_ms: i64,
) {
    let Some(store) = store() else {
        return;
    };
    // Read only this conversation's meta row (O(log n) via PK); never load_all.
    let Ok(Some(conv)) = store.load_meta(conversation_id) else {
        log::warn!(
            "conversation_persist: patch_tool_rounds missing conversation_id={conversation_id}"
        );
        return;
    };
    let mut meta = conv;
    meta.tool_rounds_used = tool_rounds_used;
    meta.updated_at = updated_at_ms;
    upsert_meta(&meta);
}
