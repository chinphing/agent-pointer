use crate::models::ChatMessage;

use super::context::TranscriptPersist;
use super::sub_message::{self};
use crate::tools::ToolDisplay;

/// Strip wire-only image payloads from all messages after a chat round.
/// Each screenshot can be 500 KB–2 MB in base64; without this, history Vec
/// grows unbounded across turns in long-running sessions.
pub(crate) fn strip_images_from_history(history: &mut [ChatMessage]) {
    for m in history.iter_mut() {
        m.images_base64 = None;
        m.image_slot_labels = None;
        // Same class of bloat as screen inject base64 — never keep across turns.
        m.tool_raw_output = None;
    }
}

pub(crate) fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

pub(crate) fn truncate_str(s: &str, n: usize) -> String {
    crate::text_util::truncate_chars(s, n)
}

pub(crate) fn tool_display_stream_fields(
    display: &ToolDisplay,
) -> (Option<String>, Option<String>) {
    let summary = if display.summary.is_empty() {
        None
    } else {
        Some(display.summary.clone())
    };
    (Some(display.label.clone()), summary)
}

pub(crate) fn patch_assistant_tool_call_display(
    history: &mut [ChatMessage],
    message_id: &str,
    tool_call_id: &str,
    display: &ToolDisplay,
) {
    let Some(tc) = find_assistant_tool_call_mut(history, message_id, tool_call_id) else {
        return;
    };
    tc.display_label = Some(display.label.clone());
    tc.display_summary = if display.summary.is_empty() {
        None
    } else {
        Some(display.summary.clone())
    };
}

pub(crate) fn patch_assistant_tool_call_outcome(
    history: &mut [ChatMessage],
    message_id: &str,
    tool_call_id: &str,
    status: &str,
    result: Option<&str>,
    error: Option<&str>,
    duration_ms: Option<u64>,
    display_label: Option<&str>,
    display_summary: Option<&str>,
) -> bool {
    let Some(tc) = find_assistant_tool_call_mut(history, message_id, tool_call_id) else {
        return false;
    };
    tc.status = status.to_string();
    tc.result = result.map(str::to_string);
    tc.error = error.map(str::to_string);
    tc.duration_ms = duration_ms;
    if let Some(label) = display_label {
        tc.display_label = Some(label.to_string());
    }
    if let Some(summary) = display_summary {
        tc.display_summary = Some(summary.to_string());
    }
    true
}

fn find_assistant_tool_call_mut<'a>(
    history: &'a mut [ChatMessage],
    message_id: &str,
    tool_call_id: &str,
) -> Option<&'a mut crate::models::ToolCall> {
    let msg = history.iter_mut().find(|m| m.id == message_id)?;
    let tcs = msg.tool_calls.as_mut()?;
    tcs.iter_mut().find(|t| t.id == tool_call_id)
}

/// 从 MCP 工具结果字符串拆出（纯文本, `images_base64`, `image_slot_labels`）。
/// 标记只用于内部传递图片，绝不进入 UI / DB 的 content。
pub(crate) fn split_mcp_tool_images(
    content: &str,
) -> (String, Option<Vec<String>>, Option<Vec<String>>) {
    let (clean, images) = crate::plugins::mcp::split_mcp_images(content);
    if images.is_empty() {
        return (clean, None, None);
    }
    let data: Vec<String> = images.iter().map(|(_, d)| d.clone()).collect();
    let labels: Vec<String> = images
        .iter()
        .enumerate()
        .map(|(i, (mime, _))| format!("[MCP image {} ({mime})]", i + 1))
        .collect();
    (clean, Some(data), Some(labels))
}

/// 把 MCP 图片挂到对应 tool row（按 `tool_call_id` 定位）。
pub(crate) fn apply_tool_row_images(
    history: &mut [ChatMessage],
    tool_call_id: &str,
    images_base64: Option<Vec<String>>,
    image_slot_labels: Option<Vec<String>>,
) {
    let Some(imgs) = images_base64 else {
        return;
    };
    if let Some(row) = history
        .iter_mut()
        .find(|m| m.tool_call_id.as_deref() == Some(tool_call_id))
    {
        row.images_base64 = Some(imgs);
        row.image_slot_labels = image_slot_labels;
    }
}

pub(crate) fn push_tool_result(
    history: &mut Vec<ChatMessage>,
    conversation_id: &str,
    hint_message_id: &str,
    tool_call_id: &str,
    content: &str,
    persist: &TranscriptPersist,
) {
    let (clean, images, labels) = split_mcp_tool_images(content);
    match persist {
        TranscriptPersist::Main => {
            crate::conversation_transcript::record_tool_result(
                conversation_id,
                history,
                hint_message_id,
                tool_call_id,
                &clean,
            );
            // 后续 flush 会连同 images_base64 一起持久化。
            apply_tool_row_images(history, tool_call_id, images, labels);
        }
        TranscriptPersist::SubLinked(linkage) => {
            let images = images.map(|imgs| (imgs, labels));
            sub_message::push_sub_tool_result(
                history,
                conversation_id,
                hint_message_id,
                tool_call_id,
                &clean,
                linkage,
                images,
            );
        }
    }
}

/// Debug-only tool dump. Does **not** attach to `ChatMessage.tool_raw_output`:
/// that field must stay off the wire/UI/DB path (large skill/terminal dumps made
/// conversation load pathologically slow when carried across assistant rounds).
pub(crate) fn append_assistant_tool_raw_output(
    _history: &mut [ChatMessage],
    message_id: &str,
    tool_name: &str,
    tool_call_id: &str,
    tool_args: &serde_json::Value,
    raw_output: &str,
) {
    if !crate::logging::internal_runtime_log_enabled() {
        return;
    }
    let output = raw_output.trim();
    if output.is_empty() {
        return;
    }
    let args_text = compact_tool_log_text(tool_args.to_string().trim(), 1200);
    let output_text = compact_tool_log_text(output, 12000);
    log::debug!(
        "tool_raw_output message_id={message_id}\n[tool:{tool_name} id:{tool_call_id}]\n[args]\n{args_text}\n[output]\n{output_text}"
    );
}

fn compact_tool_log_text(s: &str, max_chars: usize) -> String {
    if s.is_empty() {
        return "(empty)".to_string();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}…(+{} chars)", count - max_chars)
}

/// When the tool run did not succeed, short text for `[Recent desktop tool calls]` (`FAILED: …`).
pub(crate) fn desktop_tool_failure_note(
    ok: bool,
    err_note: &Option<String>,
    tool_output: &str,
) -> Option<String> {
    if ok {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(e) = err_note
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        parts.push(e.to_string());
    }
    let out = truncate_str(tool_output, 200);
    if !out.trim().is_empty() {
        parts.push(out);
    }
    if parts.is_empty() {
        Some("failed".into())
    } else {
        Some(parts.join(" | "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_service::context::TranscriptPersist;
    use crate::models::{Role, ToolCall};

    fn assistant_calling(call_id: &str) -> ChatMessage {
        let mut a = ChatMessage::user_text("calling");
        a.role = Role::Assistant;
        a.tool_calls = Some(vec![ToolCall {
            id: call_id.into(),
            name: "mcp__srv__shot".into(),
            arguments: "{}".into(),
            status: "success".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            display_summary: None,
            resolved_arguments: None,
        }]);
        a
    }

    #[test]
    fn split_mcp_tool_images_returns_none_without_marker() {
        let (clean, imgs, labels) = split_mcp_tool_images("plain");
        assert_eq!(clean, "plain");
        assert!(imgs.is_none());
        assert!(labels.is_none());
    }

    #[test]
    fn push_tool_result_strips_mcp_image_marker_and_attaches_images() {
        let mut history = vec![assistant_calling("call_p0_6")];
        let hint = history[0].id.clone();
        let images = vec![("image/png".to_string(), "QUJD".to_string())];
        let encoded = crate::plugins::mcp::encode_mcp_images("shot ok", &images);
        push_tool_result(
            &mut history,
            "conv-test-p0-6",
            &hint,
            "call_p0_6",
            &encoded,
            &TranscriptPersist::Main,
        );
        let row = history
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("call_p0_6"))
            .expect("tool row");
        assert_eq!(row.content, "shot ok");
        assert!(
            !row.content.contains(crate::plugins::mcp::MCP_IMAGES_MARKER),
            "content 不应包含图片标记: {}",
            row.content
        );
        assert_eq!(
            row.images_base64.as_deref(),
            Some(&["QUJD".to_string()][..])
        );
        assert_eq!(
            row.image_slot_labels.as_deref(),
            Some(&["[MCP image 1 (image/png)]".to_string()][..])
        );
    }

    #[test]
    fn push_tool_result_plain_content_leaves_images_unset() {
        let mut history = vec![assistant_calling("call_plain_p0_6")];
        let hint = history[0].id.clone();
        push_tool_result(
            &mut history,
            "conv-test-p0-6",
            &hint,
            "call_plain_p0_6",
            "plain",
            &TranscriptPersist::Main,
        );
        let row = history
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("call_plain_p0_6"))
            .expect("tool row");
        assert_eq!(row.content, "plain");
        assert!(row.images_base64.is_none());
        assert!(row.image_slot_labels.is_none());
    }
}
