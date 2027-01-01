//! Per-family wire message formats for Position and Verify LLM phases.
//!
//! Shared JPEG/text helpers live here; each [`OperationFamily`] maps to a format variant.
//! Add a new variant when a tool group needs a different user-message layout.

use crate::agents::computer::screen;
use crate::agents::computer::vision::screen_overlay::{
    SLOT_SCREEN_AFTER_ACTION, SLOT_SCREEN_BEFORE_ACTION, SLOT_SCREEN_CURRENT,
};
use crate::agents::computer::ScreenCaptureResult;
use serde_json::{json, Value};

use super::operation::OperationFamily;

pub const TAG_POSITION: &str = "[POSITION_CONTEXT]";
pub const TAG_VERIFY: &str = "[VERIFY_CONTEXT]";

/// Inputs for position-phase wire assembly.
pub struct PositionWireInput<'a> {
    pub family: OperationFamily,
    pub cap: &'a ScreenCaptureResult,
    pub operation_text: &'a str,
    pub bbox_text: Option<&'a str>,
}

/// Inputs for verify-phase wire assembly.
pub struct VerifyWireInput<'a> {
    pub family: OperationFamily,
    pub before: &'a ScreenCaptureResult,
    pub after: &'a ScreenCaptureResult,
    pub operation_text: &'a str,
    pub tool_result: Option<&'a str>,
    /// Pointer position **now**, in global screen coordinates. The before frame is
    /// redrawn with it so the click point is visible on the frame where the
    /// target is still intact — the after frame may have replaced or hidden it.
    pub current_pointer: Option<(i32, i32)>,
}

/// Build position-phase wire messages (system prompt is handled separately).
pub fn build_position_wire_messages(input: &PositionWireInput<'_>) -> Vec<Value> {
    let format = PositionWireFormat::for_family(input.family);
    format.build(input)
}

/// Build verify-phase wire messages (system prompt is handled separately).
pub fn build_verify_wire_messages(input: &VerifyWireInput<'_>) -> Vec<Value> {
    let format = VerifyWireFormat::for_family(input.family);
    format.build(input)
}

// ── Position formats ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum PositionWireFormat {
    /// `[Current screen]` + optional bbox text. One image: the annotation
    /// service that produced the second, numbered copy was removed.
    SingleScreen,
}

impl PositionWireFormat {
    fn for_family(family: OperationFamily) -> Self {
        match family {
            OperationFamily::PointerClick
            | OperationFamily::PointerHover
            | OperationFamily::Scroll
            | OperationFamily::Drag
            | OperationFamily::Input
            | OperationFamily::ModifiedClick => Self::SingleScreen,
            _ => Self::SingleScreen,
        }
    }

    fn build(self, input: &PositionWireInput<'_>) -> Vec<Value> {
        match self {
            Self::SingleScreen => build_position_single_screen(input),
        }
    }
}

const POSITION_INSTRUCTION: &str = "\
Locate the target in [Current screen] and read its bounds off that image.\n\
Run spatial proof in reasoning_content only; then call exactly one submit_position_* tool (structured args).\n\
Leave message content empty.\n";

fn build_position_single_screen(input: &PositionWireInput<'_>) -> Vec<Value> {
    let mut user_text =
        tagged_operation_block(TAG_POSITION, input.operation_text, POSITION_INSTRUCTION);
    if let Some(bbox) = input.bbox_text.filter(|s| !s.trim().is_empty()) {
        user_text.push_str("\n\n");
        user_text.push_str(bbox);
    }
    wire_user_multimodal(vec![
        wire_text_part(&user_text),
        wire_text_part(&format!("{SLOT_SCREEN_CURRENT}\n")),
        wire_jpeg_part(&input.cap.screenshot_jpeg),
    ])
}

// ── Verify formats ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum VerifyWireFormat {
    /// Before/after marked screenshots (default for visual desktop actions).
    BeforeAfterScreenshots,
    /// Tool reply + before/after screenshots — cross-check UI context with clipboard text.
    ClipboardWithScreenshots,
}

impl VerifyWireFormat {
    fn for_family(family: OperationFamily) -> Self {
        match family {
            OperationFamily::Clipboard => Self::ClipboardWithScreenshots,
            _ => Self::BeforeAfterScreenshots,
        }
    }

    fn build(self, input: &VerifyWireInput<'_>) -> Vec<Value> {
        match self {
            Self::BeforeAfterScreenshots => build_verify_before_after_screenshots(input),
            Self::ClipboardWithScreenshots => build_verify_clipboard_with_screenshots(input),
        }
    }
}

const VERIFY_SCREENSHOT_INSTRUCTION: &str = "\
Judge whether the last operation succeeded using evidence described in the Scenario section.\n\
Only the before frame carries a synthetic pointer overlay: it is redrawn with the pointer at\n\
its current position, so the click point sits on a frame where the target is still intact.\n\
The after frame is the plain capture — nothing is drawn over the UI.\n\
Run judgment in reasoning_content only; then call `submit_verify`.\n\
Leave message content empty.\n";

/// Used when the pointer position is unavailable: the before frame is the plain
/// capture, so the prompt must not promise a crosshair on it.
const VERIFY_SCREENSHOT_INSTRUCTION_NO_POINTER: &str = "\
Judge whether the last operation succeeded using evidence described in the Scenario section.\n\
The pointer position was unavailable this round, so neither frame carries a synthetic pointer\n\
overlay — both are plain captures. Read [Screen before action] as the screen right before the\n\
operation, and [Screen after action] as the screen right after it.\n\
Run judgment in reasoning_content only; then call `submit_verify`.\n\
Leave message content empty.\n";

/// Used when no before frame could be produced at all (the raw capture failed to
/// decode) — the before slot is dropped rather than filled with a frame whose
/// crosshair sits at the wrong spot.
const VERIFY_SCREENSHOT_INSTRUCTION_NO_BEFORE: &str = "\
Judge whether the last operation succeeded using evidence described in the Scenario section.\n\
No [Screen before action] frame was sent this round, so there is nothing to compare against.\n\
Judge from the after frame alone: what it shows for the operation, and whether the expected\n\
effect is there. Do not assume what the before frame looked like.\n\
Run judgment in reasoning_content only; then call `submit_verify`.\n\
Leave message content empty.\n";

const VERIFY_CLIPBOARD_INSTRUCTION: &str = "\
Judge whether the clipboard content in [Tool result] matches the expected goal.\n\
Use [Screen before action] and [Screen after action] as supporting context — e.g. visible\n\
copied field, toast, selection — but treat clipboard bytes as authoritative from [Tool result].\n\
Fail when tool-result text contradicts the goal even if the UI looks plausible.\n\
Run judgment in reasoning_content only; then call `submit_verify`.\n\
Leave message content empty.\n";

fn build_verify_before_after_screenshots(input: &VerifyWireInput<'_>) -> Vec<Value> {
    let redrawn = input.current_pointer.and_then(|pt| {
        crate::agents::computer::vision::screen_overlay::redraw_with_current_pointer(
            &input.before.raw_unmarked_jpeg,
            &input.before.monitor,
            pt,
        )
        .ok()
    });
    // The before frame has to be truthful. Three cases, best first:
    //   1. the pointer is known → the raw capture redrawn with the current pointer;
    //   2. the pointer cannot be read at all → the raw capture itself, plain (no
    //      crosshair, but a real frame — better than no frame to compare against);
    //   3. the raw capture cannot be redrawn/decoded → drop the slot.
    // Never `before.screenshot_jpeg`: its crosshair was drawn at capture time and
    // is not where the action landed (a drag moved away from it).
    let raw_before = input.before.raw_unmarked_jpeg.as_slice();
    let (before_jpeg, instruction): (Option<&[u8]>, &str) = match redrawn.as_deref() {
        Some(marked) => (Some(marked), VERIFY_SCREENSHOT_INSTRUCTION),
        None if input.current_pointer.is_none() && !raw_before.is_empty() => {
            (Some(raw_before), VERIFY_SCREENSHOT_INSTRUCTION_NO_POINTER)
        }
        None => (None, VERIFY_SCREENSHOT_INSTRUCTION_NO_BEFORE),
    };
    match before_jpeg {
        Some(before) => log::info!(
            "pipeline vision: verify slots before={} ({} bytes, label {}) \
             after=raw unmarked ({} bytes, label {})",
            if redrawn.is_some() {
                "T0 redrawn with current pointer"
            } else {
                "T0 raw unmarked (pointer unreadable)"
            },
            before.len(),
            SLOT_SCREEN_BEFORE_ACTION,
            input.after.raw_unmarked_jpeg.len(),
            SLOT_SCREEN_AFTER_ACTION,
        ),
        None => log::warn!(
            "pipeline vision: verify slots before=OMITTED (pointer={:?}, raw_bytes={}) \
             after=raw unmarked ({} bytes, label {})",
            input.current_pointer,
            raw_before.len(),
            input.after.raw_unmarked_jpeg.len(),
            SLOT_SCREEN_AFTER_ACTION,
        ),
    }
    let user_text = tagged_operation_block(TAG_VERIFY, input.operation_text, instruction);
    let mut parts = vec![wire_text_part(&user_text)];
    if let Some(before) = before_jpeg {
        parts.push(wire_text_part(&format!("{SLOT_SCREEN_BEFORE_ACTION}\n")));
        parts.push(wire_jpeg_part(before));
    }
    parts.push(wire_text_part(&format!("{SLOT_SCREEN_AFTER_ACTION}\n")));
    parts.push(wire_jpeg_part(&input.after.raw_unmarked_jpeg));
    wire_user_multimodal(parts)
}

fn build_verify_clipboard_with_screenshots(input: &VerifyWireInput<'_>) -> Vec<Value> {
    let before_jpeg = input.before.screenshot_jpeg.as_slice();
    let tool_block = input
        .tool_result
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(tool result not available)");
    log::info!(
        "pipeline vision: verify clipboard slots before=T0 screenshot_jpeg ({} bytes) \
         after=raw unmarked ({} bytes) tool_result_chars={}",
        before_jpeg.len(),
        input.after.raw_unmarked_jpeg.len(),
        tool_block.len(),
    );
    let user_text = format!(
        "{}\n\n[Tool result]\n{tool_block}\n\n{VERIFY_CLIPBOARD_INSTRUCTION}",
        tagged_operation_block(TAG_VERIFY, input.operation_text, ""),
        tool_block = tool_block,
    );
    wire_user_multimodal(vec![
        wire_text_part(&user_text),
        wire_text_part(&format!("{SLOT_SCREEN_BEFORE_ACTION}\n")),
        wire_jpeg_part(before_jpeg),
        wire_text_part(&format!("{SLOT_SCREEN_AFTER_ACTION}\n")),
        wire_jpeg_part(&input.after.raw_unmarked_jpeg),
    ])
}

// ── Shared wire helpers ──────────────────────────────────────────────────────

fn tagged_operation_block(tag: &str, operation_text: &str, instruction: &str) -> String {
    let op = operation_text.trim();
    let instr = instruction.trim();
    if instr.is_empty() {
        format!("{tag}\n{op}\n")
    } else {
        format!("{tag}\n{op}\n\n{instr}")
    }
}

fn wire_text_part(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn wire_jpeg_part(jpeg: &[u8]) -> Value {
    json!({
        "type": "image_url",
        "image_url": {
            "url": format!("data:image/jpeg;base64,{}", screen::encode_image_to_base64(jpeg))
        }
    })
}

fn wire_user_multimodal(content: Vec<Value>) -> Vec<Value> {
    vec![json!({
        "role": "user",
        "content": content,
    })]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::computer::vision::screen::MonitorInfo;

    fn empty_cap() -> ScreenCaptureResult {
        ScreenCaptureResult {
            raw_unmarked_jpeg: Vec::new(),
            screenshot_jpeg: vec![1, 2, 3],
            monitor: MonitorInfo::new(0, 0, 1920, 1080),
            monitor_id: "0,0".into(),
            capture_px: (1920, 1080),
        }
    }

    #[test]
    fn position_default_format_includes_one_screenshot() {
        let cap = empty_cap();
        let wire = build_position_wire_messages(&PositionWireInput {
            family: OperationFamily::PointerClick,
            cap: &cap,
            operation_text: r#"tool=click goal="Save" action="Click Save""#,
            bbox_text: Some("Overlay reference bboxes: R=1 ..."),
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        // user text + slot label + one JPEG. The second (annotated) copy is gone:
        // it became byte-identical once the annotation service was removed.
        assert_eq!(content.len(), 3);
        assert!(content[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(TAG_POSITION));
        assert!(content[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("Overlay reference"));
    }

    #[test]
    fn verify_clipboard_includes_tool_result_and_screenshots() {
        let cap = empty_cap();
        let wire = build_verify_wire_messages(&VerifyWireInput {
            family: OperationFamily::Clipboard,
            before: &cap,
            after: &cap,
            operation_text: r#"tool=clipboard_read goal="Read API key" action="""#,
            tool_result: Some("Goal: Read API key. Clipboard text:\n\nsk-test123"),
            current_pointer: None,
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        assert_eq!(content.len(), 5);
        let text = content[0].get("text").unwrap().as_str().unwrap();
        assert!(text.contains("[Tool result]"));
        assert!(text.contains("sk-test123"));
        assert!(text.contains("clipboard bytes as authoritative"));
        assert!(content[1]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(SLOT_SCREEN_BEFORE_ACTION));
        assert!(content[3]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(SLOT_SCREEN_AFTER_ACTION));
    }

    fn raw_blue_jpeg() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(64, 64, image::Rgba([40, 80, 120, 255]));
        screen::rgba_to_jpeg_bytes(img, screen::SCREENSHOT_JPEG_QUALITY).unwrap()
    }

    fn jpeg_data_url(bytes: &[u8]) -> String {
        format!(
            "data:image/jpeg;base64,{}",
            screen::encode_image_to_base64(bytes)
        )
    }

    /// 重画成功：before 是在 raw 上画了当前指针的图，after 是未标记原图。
    #[test]
    fn verify_pointer_click_redraws_before_and_sends_after_unmarked() {
        let mut before = empty_cap();
        before.raw_unmarked_jpeg = raw_blue_jpeg();
        let mut after = empty_cap();
        after.raw_unmarked_jpeg = b"raw-after".to_vec();
        after.screenshot_jpeg = b"marked-after".to_vec();
        let wire = build_verify_wire_messages(&VerifyWireInput {
            family: OperationFamily::PointerClick,
            before: &before,
            after: &after,
            operation_text: r#"tool=mouse_click_index goal="Save" action="""#,
            tool_result: None,
            current_pointer: Some((10, 10)),
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        assert_eq!(content.len(), 5);
        assert!(content[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("Only the before frame carries a synthetic pointer overlay"));
        assert!(content[1]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(SLOT_SCREEN_BEFORE_ACTION));
        let before_url = content[2]["image_url"]["url"].as_str().unwrap();
        assert_ne!(
            before_url,
            jpeg_data_url(&before.raw_unmarked_jpeg),
            "before 必须是 raw 上重画过指针的图"
        );
        assert!(content[3]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(SLOT_SCREEN_AFTER_ACTION));
        assert_eq!(
            content[4]["image_url"]["url"].as_str().unwrap(),
            jpeg_data_url(b"raw-after"),
            "after 必须是未标记原图"
        );
    }

    /// 读不到指针：发 raw 未标记的 before —— 没有十字，但内容是真实的 T0 帧。
    #[test]
    fn verify_sends_plain_before_when_pointer_is_unreadable() {
        let mut before = empty_cap();
        before.raw_unmarked_jpeg = raw_blue_jpeg();
        let mut after = empty_cap();
        after.raw_unmarked_jpeg = b"raw-after".to_vec();
        let wire = build_verify_wire_messages(&VerifyWireInput {
            family: OperationFamily::PointerClick,
            before: &before,
            after: &after,
            operation_text: r#"tool=mouse_click_index goal="Save" action="""#,
            tool_result: None,
            current_pointer: None,
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        assert_eq!(content.len(), 5);
        let text = content[0].get("text").unwrap().as_str().unwrap();
        assert!(text.contains("The pointer position was unavailable this round"));
        assert!(text.contains("both are plain captures"));
        assert!(!text.contains("Only the before frame carries"));
        assert_eq!(
            content[2]["image_url"]["url"].as_str().unwrap(),
            jpeg_data_url(&before.raw_unmarked_jpeg),
            "before 必须是 raw 原图，不画十字"
        );
    }

    /// 连 raw 都发不出来时直接不发 before 槽位——绝不回退到带旧指针的截图。
    #[test]
    fn verify_omits_before_frame_when_it_cannot_be_redrawn() {
        let cap = empty_cap();
        // 指针有，但 raw 解不出来（empty_cap 的 raw 是空字节）
        let mut before = empty_cap();
        before.screenshot_jpeg = b"stale-marked-before".to_vec();
        let wire = build_verify_wire_messages(&VerifyWireInput {
            family: OperationFamily::PointerClick,
            before: &before,
            after: &cap,
            operation_text: r#"tool=mouse_click_index goal="Save" action="""#,
            tool_result: None,
            current_pointer: Some((10, 10)),
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        assert_eq!(content.len(), 3, "只剩 user_text + after 标签 + after 图");
        let text = content[0].get("text").unwrap().as_str().unwrap();
        assert!(text.contains("No [Screen before action] frame was sent"));
        assert!(content[1]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap()
            .contains(SLOT_SCREEN_AFTER_ACTION));
        assert!(content[2]["image_url"]["url"].is_string());
        let dumped = serde_json::to_string(&content).unwrap();
        assert!(
            !dumped.contains(&screen::encode_image_to_base64(b"stale-marked-before")),
            "不能回退到带旧指针的截图"
        );

        // 指针读不到、raw 也没有 → 同样不发 before
        let wire = build_verify_wire_messages(&VerifyWireInput {
            family: OperationFamily::PointerClick,
            before: &cap,
            after: &cap,
            operation_text: r#"tool=mouse_click_index goal="Save" action="""#,
            tool_result: None,
            current_pointer: None,
        });
        let content = wire[0].get("content").unwrap().as_array().unwrap();
        assert_eq!(content.len(), 3);
    }
}
