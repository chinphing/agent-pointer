//! Tunable delays and desktop tool classification for the computer agent.

use log::debug;
use serde_json::Value;

/// Milliseconds to wait after a **successful** desktop input tool call (`mouse`, `hotkey`,
/// `input`, `modified_click`) before the chat loop continues — i.e. before the next
/// model round where **screenshot / verify (`[CUR_SCREEN]`)** runs. Gives the OS and target UI time
/// to repaint. Used when **`wait`** is **omitted** from `tool_args` (see
/// [`post_desktop_action_delay_ms_from_tool_args`]).
pub const POST_DESKTOP_ACTION_DELAY_MS: u64 = 1000;

/// Allowed **`wait`** seconds in `tool_args` for post-action screenshot delay (inclusive).
pub const POST_DESKTOP_ACTION_WAIT_SEC_MIN: f64 = 1.0;
pub const POST_DESKTOP_ACTION_WAIT_SEC_MAX: f64 = 5.0;

/// Milliseconds after a successful **`mouse`** / **`hotkey`** / **`input`** / **`modified_click`**
/// before the next **`[CUR_SCREEN]`** capture. Reads optional **`wait`** from `tool_args` (seconds,
/// **1.0–5.0** clamped); if missing, invalid, non-positive, or not an object, returns
/// [`POST_DESKTOP_ACTION_DELAY_MS`].
pub fn post_desktop_action_delay_ms_from_tool_args(args: &Value) -> u64 {
    explicit_wait_delay_ms_from_tool_args(args).unwrap_or(POST_DESKTOP_ACTION_DELAY_MS)
}

/// Milliseconds the model asked for via `tool_args.wait` (seconds, **1.0–5.0** clamped), or
/// `None` when it did not ask.
///
/// `Some` means "this exact step needs this much time before the next one" — the caller must
/// sleep right here. `None` falls back to the round-level [`POST_DESKTOP_ACTION_DELAY_MS`].
pub fn explicit_wait_delay_ms_from_tool_args(args: &Value) -> Option<u64> {
    let Value::Object(map) = args else {
        return None;
    };
    let raw = map.get("wait")?;
    let sec = match raw {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        _ => {
            debug!("post_action wait: ignored non-number wait value");
            return None;
        }
    };
    if !sec.is_finite() || sec <= 0.0 {
        debug!("post_action wait: non-positive or non-finite, ignored");
        return None;
    }
    let clamped = sec.clamp(
        POST_DESKTOP_ACTION_WAIT_SEC_MIN,
        POST_DESKTOP_ACTION_WAIT_SEC_MAX,
    );
    if (clamped - sec).abs() > f64::EPSILON {
        debug!(
            "post_action wait: clamped wait {}s to {}s before screenshot",
            sec, clamped
        );
    }
    Some(((clamped * 1000.0).round() as u64).max(1))
}

/// After [`super::actions::ActionExecutor`] moves the cursor to an absolute target, wait before
/// click/scroll/drag so the OS and target app can update hit-testing (hover, focus, animations).
pub const SETTLE_AFTER_ABSOLUTE_MOVE_MS: u64 = 100;

/// After any synthetic mouse button gesture (left / right / double click), brief pause before the
/// tool returns so the target app can process the event. Used by all [`super::actions::ActionExecutor`]
/// click entry points (`click_at`, `click_here`, `double_click_*`, `right_click_*`, batch clicks).
pub const POST_MOUSE_BUTTON_SETTLE_MS: u64 = 50;

/// Milliseconds between **sub-steps inside one composite desktop action** in [`super::actions::ActionExecutor`]
/// (e.g. after focus click, before `type_text`; after select-all, before typing; after move+settle,
/// before scroll). Tunable in one place; independent of [`POST_DESKTOP_ACTION_DELAY_MS`].
pub const COMPOSITE_ACTION_STEP_GAP_MS: u64 = 50;

/// Milliseconds between the two physical clicks of a synthetic double-click.
/// Applied by the concrete input backend so the host app can recognize it
/// as one double-click gesture reliably across platforms.
pub const DOUBLE_CLICK_INTERVAL_MS: u64 = 60;

/// Notches carried by **one** synthetic wheel event.
///
/// Apple's contract for `CGEventCreateScrollWheelEvent` is ±10 ("typically in a
/// range from -10 to +10; large values may have unexpected results, depending on
/// the application"). Measured on a live app: a single event of -15, -190 or
/// -950 all moved exactly one row — the magnitude is ignored past the contract.
/// 10 is therefore the largest value that still means something, and it is the
/// step this tool splits a request into.
pub const SCROLL_NOTCH_STEP: i32 = 10;

/// Milliseconds between two wheel events of one scroll call.
///
/// The target app processes at most one wheel event per rendered frame; events
/// that arrive inside the same frame are merged and lost. Measured at 60 Hz:
/// 8 events with no gap moved 2 rows, the same 10 events with a 16 ms gap moved
/// 10 rows. 20 ms leaves headroom over a 60 Hz frame (16.7 ms).
pub const SCROLL_EVENT_GAP_MS: u64 = 20;

/// Default waypoint count for cursor path planning (aligned with Python `MouseMove` ~10 points).
pub const MOUSE_MOVE_DEFAULT_POINT_COUNT: usize = 10;

/// Cursor move duration scales with the straight-line distance between the start
/// and the target: [`MOUSE_MOVE_DURATION_SECS_PER_SPAN`] per [`MOUSE_MOVE_DURATION_SPAN_PX`],
/// clamped to [`MOUSE_MOVE_DURATION_MIN_SECS`]..=[`MOUSE_MOVE_DURATION_MAX_SECS`].
pub const MOUSE_MOVE_DURATION_SPAN_PX: f64 = 1000.0;
pub const MOUSE_MOVE_DURATION_SECS_PER_SPAN: f64 = 2.0;
pub const MOUSE_MOVE_DURATION_MIN_SECS: f64 = 0.1;
pub const MOUSE_MOVE_DURATION_MAX_SECS: f64 = 2.0;

/// Total move duration (seconds) for a straight-line distance of `distance_px`.
pub fn mouse_move_duration_secs(distance_px: f64) -> f64 {
    let distance_px = if distance_px.is_finite() && distance_px > 0.0 {
        distance_px
    } else {
        0.0
    };
    let secs = distance_px / MOUSE_MOVE_DURATION_SPAN_PX * MOUSE_MOVE_DURATION_SECS_PER_SPAN;
    secs.clamp(MOUSE_MOVE_DURATION_MIN_SECS, MOUSE_MOVE_DURATION_MAX_SECS)
}

/// Tools recorded under `[CUR_SCREEN]` as recent desktop rows (goal/action repetition hints). Includes `wait`
/// so the model sees explicit pauses even though `wait` does not move the pointer. Includes `clipboard` for
/// copy/paste verification chains even though it does not move the pointer.
pub const DESKTOP_VISION_LOG_TOOL_IDS: &[&str] = &[
    "mouse",
    "hotkey",
    "keyboard",
    "input",
    "modified_click",
    "wait",
    "clipboard",
    "list_apps",
    "launch_app",
    "use_screen",
];

/// Tools that actually drive or schedule desktop interaction; **`wait` excluded** — it already blocks and
/// does not need an extra post-call delay.
pub const DESKTOP_POST_DELAY_TOOL_IDS: &[&str] = &[
    "mouse",
    "hotkey",
    "keyboard",
    "input",
    "modified_click",
    "launch_app",
    "use_screen",
];

/// Map flat registry ids (e.g. `mouse_click_index`) to session-bound desktop tool families.
pub fn desktop_tool_family_id(tool_id: &str) -> Option<&'static str> {
    let id = tool_id.trim();
    for &fam in DESKTOP_VISION_LOG_TOOL_IDS {
        if id == fam {
            return Some(fam);
        }
    }
    if id.starts_with("mouse_") || id == "move_to" {
        return Some("mouse");
    }
    if id.starts_with("key_") || id.starts_with("keyboard_") {
        return Some("keyboard");
    }
    if id.starts_with("input_") {
        return Some("input");
    }
    if id.starts_with("modified_click_") {
        return Some("modified_click");
    }
    if id.starts_with("clipboard_") {
        return Some("clipboard");
    }
    None
}

#[inline]
pub fn is_desktop_vision_log_tool(tool_id: &str) -> bool {
    desktop_tool_family_id(tool_id).is_some()
}

#[inline]
pub fn is_desktop_post_delay_tool(tool_id: &str) -> bool {
    desktop_tool_family_id(tool_id).is_some_and(|fam| DESKTOP_POST_DELAY_TOOL_IDS.contains(&fam))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn post_delay_default_when_wait_missing() {
        assert_eq!(
            post_desktop_action_delay_ms_from_tool_args(&json!({"goal": "x"})),
            POST_DESKTOP_ACTION_DELAY_MS
        );
    }

    #[test]
    fn flat_computer_tool_ids_map_to_families() {
        assert_eq!(desktop_tool_family_id("mouse_click_at"), Some("mouse"));
        assert_eq!(desktop_tool_family_id("input_at"), Some("input"));
        assert_eq!(
            desktop_tool_family_id("modified_click_select_at"),
            Some("modified_click")
        );
        assert_eq!(desktop_tool_family_id("clipboard_read"), Some("clipboard"));
        assert!(is_desktop_vision_log_tool("mouse_click_at"));
        assert!(is_desktop_post_delay_tool("mouse_click_index"));
        assert!(is_desktop_vision_log_tool("clipboard_read"));
        assert!(!is_desktop_post_delay_tool("clipboard_read"));
        assert!(is_desktop_vision_log_tool("wait"));
        assert!(!is_desktop_post_delay_tool("wait"));
    }

    #[test]
    fn keyboard_tools_join_the_keyboard_family() {
        for id in ["key_press", "key_down", "key_up", "keyboard_type"] {
            assert_eq!(desktop_tool_family_id(id), Some("keyboard"), "{id}");
            // Serial + post-action delay: a held key must not interleave with
            // the next screenshot round.
            assert!(is_desktop_vision_log_tool(id), "{id}");
            assert!(is_desktop_post_delay_tool(id), "{id}");
        }
        // `hotkey` stays its own family and must not be swallowed by `key_`.
        assert_eq!(desktop_tool_family_id("hotkey"), Some("hotkey"));
    }

    #[test]
    fn post_delay_clamps_wait_seconds() {
        assert_eq!(
            post_desktop_action_delay_ms_from_tool_args(&json!({"wait": 2.5})),
            2500
        );
        assert_eq!(
            post_desktop_action_delay_ms_from_tool_args(&json!({"wait": 0.2})),
            1000
        );
        assert_eq!(
            post_desktop_action_delay_ms_from_tool_args(&json!({"wait": 9})),
            5000
        );
        assert_eq!(
            post_desktop_action_delay_ms_from_tool_args(&json!({"wait": 0})),
            POST_DESKTOP_ACTION_DELAY_MS
        );
    }

    #[test]
    fn explicit_wait_is_distinguishable_from_the_default() {
        // No `wait` → `None`, so the caller folds in the round-level default instead of
        // sleeping here. This is what keeps one settle per pass.
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!({"action": "x"})),
            None
        );
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!({"wait": 0})),
            None
        );
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!({"wait": "abc"})),
            None
        );
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!(["not", "an", "object"])),
            None
        );
        // Explicit `wait` → a per-step gap the caller must sleep immediately.
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!({"wait": 2})),
            Some(2000)
        );
        assert_eq!(
            explicit_wait_delay_ms_from_tool_args(&json!({"wait": "1.5"})),
            Some(1500)
        );
    }
}
