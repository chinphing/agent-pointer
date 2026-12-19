pub use super::mouse_move::MouseMoveProfile;
use super::mouse_move::human_like_drag_release_pause_secs;
use super::timing::{
    COMPOSITE_ACTION_STEP_GAP_MS, POST_MOUSE_BUTTON_SETTLE_MS, SCROLL_EVENT_GAP_MS,
    SCROLL_NOTCH_STEP, SETTLE_AFTER_ABSOLUTE_MOVE_MS,
};
use anyhow::{anyhow, Result};
use std::sync::Mutex;
use std::time::Duration;

/// After an absolute `move_to`, wait briefly so the OS / target app can update hit-testing (hover,
/// window activation, text-field focus, etc.) before the next click or scroll.
#[inline]
fn settle_after_absolute_move() {
    std::thread::sleep(Duration::from_millis(SETTLE_AFTER_ABSOLUTE_MOVE_MS));
}

/// After left / right / double click so the target app can process the button event.
#[inline]
fn settle_after_mouse_button() {
    std::thread::sleep(Duration::from_millis(POST_MOUSE_BUTTON_SETTLE_MS));
}

/// Between composite sub-steps (focus → type, select-all → type, position → scroll); see [`COMPOSITE_ACTION_STEP_GAP_MS`].
#[inline]
fn composite_step_gap() {
    std::thread::sleep(Duration::from_millis(COMPOSITE_ACTION_STEP_GAP_MS));
}

/// Mouse button for low-level press/release.
///
/// Mirrors OSWorld's `button` parameter (`left` / `middle` / `right`); the
/// three-value set is required by the `MOUSE_DOWN` / `MOUSE_UP` / `CLICK`
/// actions (design §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    /// Parse an OSWorld-style button name (`left` / `middle` / `right`).
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "middle" => Some(Self::Middle),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    /// OSWorld / pyautogui button name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }
}

/// Key or mouse button press vs release (maps to enigo Press/Release).
#[derive(Debug, Clone, Copy)]
pub enum KeyPhase {
    Press,
    Release,
}

/// Result of an action execution.
#[derive(Debug, Clone)]
pub struct ActionResult {
    /// Whether the action succeeded.
    pub success: bool,
    /// Optional message describing the result.
    pub message: String,
}

impl ActionResult {
    /// Create a successful action result.
    pub fn success(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
        }
    }

    /// Create a failed action result.
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
        }
    }
}

/// Cross-platform action backend abstraction.
///
/// This trait defines the low-level operations that can be performed
/// on the host system. Implementations can use different underlying
/// libraries (e.g., enigo, core-graphics, etc.).
pub trait ActionBackend: Send + Sync {
    /// Perform a single click at the current cursor position.
    fn click(&self) -> Result<ActionResult>;

    /// Perform a double-click at the current cursor position.
    fn double_click(&self) -> Result<ActionResult>;

    /// Perform a right-click at the current cursor position.
    fn right_click(&self) -> Result<ActionResult>;

    /// Move the cursor to the specified screen coordinates (default profile: fast).
    fn move_to(&self, x: i32, y: i32) -> Result<ActionResult> {
        self.move_to_with_profile(x, y, MouseMoveProfile::default())
    }

    /// Move the cursor using a movement profile (path + timing + jitter).
    fn move_to_with_profile(
        &self,
        x: i32,
        y: i32,
        profile: MouseMoveProfile,
    ) -> Result<ActionResult>;

    /// Scroll the mouse wheel.
    ///
    /// # Arguments
    /// * `lines` - Number of lines to scroll (positive = up, negative = down).
    fn scroll(&self, lines: i32) -> Result<ActionResult>;

    /// Scroll the mouse wheel horizontally.
    ///
    /// # Arguments
    /// * `lines` - Number of lines to scroll (positive = right, negative = left).
    ///
    /// Backends that cannot express horizontal scrolling keep the default
    /// error rather than silently dropping the axis.
    fn scroll_horizontal(&self, lines: i32) -> Result<ActionResult> {
        Err(anyhow!(
            "horizontal scroll is not supported by this backend (requested {lines} lines)"
        ))
    }

    /// Type the given text.
    ///
    /// # Arguments
    /// * `text` - The text to type.
    fn type_text(&self, text: &str) -> Result<ActionResult>;

    /// Type text by clipboard write + paste (bypasses IME).
    /// Default impl falls back to type_text.
    fn type_text_via_clipboard(&self, text: &str) -> Result<ActionResult> {
        self.type_text(text)
    }

    /// Execute a hotkey combination.
    ///
    /// # Arguments
    /// * `keys` - A slice of key names (e.g., &["command", "c"]).
    fn hotkey(&self, keys: &[&str]) -> Result<ActionResult>;

    /// Get the current cursor position.
    ///
    /// # Returns
    /// A tuple of (x, y) screen coordinates in pixels.
    fn get_position(&self) -> Result<(i32, i32)>;

    /// Press or release a named key (same names as [`hotkey`](ActionBackend::hotkey)).
    fn key_phase(&self, name: &str, phase: KeyPhase) -> Result<ActionResult>;

    /// Press or release a mouse button at the **current** cursor position.
    fn mouse_phase(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult>;
}

/// High-level action executor that holds a backend.
///
/// This struct provides convenience methods for common action patterns
/// and handles the two positioning systems (index-based and coordinate-based).
pub struct ActionExecutor {
    backend: Box<dyn ActionBackend>,
    /// 两条滚动事件之间的间隔。默认 [`SCROLL_EVENT_GAP_MS`]；测试置 0，
    /// 免得一次滚到上限（1000 notches = 100 条事件）真睡 2 秒。
    scroll_gap_ms: u64,
    /// 当前仍然按着的按键 / 鼠标键。`KEY_DOWN` / `MOUSE_DOWN` 是状态量，
    /// 只有这里记过的输入才需要 [`Self::release_stranded_input`] 去释放。
    ///
    /// 不记状态、每次取消都无条件放掉 4 个修饰键 + 3 个鼠标键曾经把回合挂死：
    /// 每次释放都是一次 macOS 主线程同步 hop（enigo 的 Text Input Source 只能在
    /// 主线程调），而没有主 runloop 的进程（standalone server / headless）永远
    /// 不会执行那个 block，于是 `dispatch_sync` 永久阻塞，run 停在 `running`。
    held: Mutex<HeldInput>,
}

/// Pressed-but-not-yet-released input (see [`ActionExecutor::held`]).
#[derive(Debug, Default)]
struct HeldInput {
    keys: Vec<String>,
    buttons: Vec<MouseButton>,
}

impl std::fmt::Debug for ActionExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionExecutor").finish_non_exhaustive()
    }
}

impl ActionExecutor {
    /// Create a new ActionExecutor with the given backend.
    pub fn new(backend: Box<dyn ActionBackend>) -> Self {
        Self {
            backend,
            scroll_gap_ms: SCROLL_EVENT_GAP_MS,
            held: Mutex::new(HeldInput::default()),
        }
    }

    /// 覆盖滚动事件间隔。只给测试用：真实间隔是实测出来的，
    /// 改它会让「一条事件滚一行」这个前提失效。
    #[cfg(test)]
    pub(crate) fn with_scroll_gap_ms(mut self, ms: u64) -> Self {
        self.scroll_gap_ms = ms;
        self
    }

    /// `key_phase` that also tracks whether the key is now held down.
    fn key_phase_tracked(&self, name: &str, phase: KeyPhase) -> Result<ActionResult> {
        let out = self.backend.key_phase(name, phase)?;
        self.note_key_state(name, phase);
        Ok(out)
    }

    /// `mouse_phase` that also tracks whether the button is now held down.
    fn mouse_phase_tracked(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult> {
        let out = self.backend.mouse_phase(button, phase)?;
        self.note_button_state(button, phase);
        Ok(out)
    }

    fn note_key_state(&self, name: &str, phase: KeyPhase) {
        let key = name.trim().to_ascii_lowercase();
        if let Ok(mut held) = self.held.lock() {
            match phase {
                KeyPhase::Press => {
                    if !held.keys.iter().any(|k| k == &key) {
                        held.keys.push(key);
                    }
                }
                KeyPhase::Release => held.keys.retain(|k| k != &key),
            }
        }
    }

    fn note_button_state(&self, button: MouseButton, phase: KeyPhase) {
        if let Ok(mut held) = self.held.lock() {
            match phase {
                KeyPhase::Press => {
                    if !held.buttons.contains(&button) {
                        held.buttons.push(button);
                    }
                }
                KeyPhase::Release => held.buttons.retain(|b| *b != button),
            }
        }
    }

    /// Release the keys / mouse buttons this executor actually pressed and never
    /// released.
    ///
    /// `MOUSE_DOWN` / `KEY_DOWN` are stateful: an unpaired press leaves the host
    /// holding a button or modifier. OSWorld calls the equivalent
    /// `release_stranded_input()`; without it the next click silently becomes
    /// "Ctrl+click" and the user's keyboard stays stuck.
    ///
    /// Only what is tracked as held gets released. A turn that never touched the
    /// keyboard / mouse must not synthesise input events at all: on macOS every
    /// such event is a blocking main-thread hop, and a process without a main
    /// runloop (standalone server, headless host) would block there forever.
    ///
    /// Individual failures are ignored — a platform that cannot address the
    /// middle button must still get its modifiers released.
    pub fn release_stranded_input(&self) -> Result<()> {
        let (keys, buttons) = match self.held.lock() {
            Ok(mut held) => (
                std::mem::take(&mut held.keys),
                std::mem::take(&mut held.buttons),
            ),
            Err(_) => (Vec::new(), Vec::new()),
        };
        for key in keys {
            let _ = self.backend.key_phase(&key, KeyPhase::Release);
        }
        for button in buttons {
            let _ = self.backend.mouse_phase(button, KeyPhase::Release);
        }
        Ok(())
    }

    /// Left-click at the **current** cursor without moving (Pointer `click_current`).
    pub fn click_here(&self) -> Result<ActionResult> {
        self.backend.click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("Clicked"))
    }

    /// Double-click at the current cursor.
    pub fn double_click_here(&self) -> Result<ActionResult> {
        self.backend.double_click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("Double-clicked"))
    }

    /// Right-click at the current cursor.
    pub fn right_click_here(&self) -> Result<ActionResult> {
        self.backend.right_click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("Right-clicked"))
    }

    /// Drag with left button from pixel (x1,y1) to (x2,y2).
    pub fn drag_left_from_to(
        &self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        human_like: bool,
        pre_jitter: bool,
    ) -> Result<ActionResult> {
        if x1 == x2 && y1 == y2 {
            return Err(anyhow!("drag start and end must differ"));
        }
        let ratio = effective_fluctuation_ratio();
        let to_start = if human_like {
            MouseMoveProfile::drag_to_start_with_ratio(ratio)
        } else {
            MouseMoveProfile::standard()
        };
        self.backend.move_to_with_profile(x1, y1, to_start)?;
        settle_after_absolute_move();
        std::thread::sleep(Duration::from_millis(50));
        self.mouse_phase_tracked(MouseButton::Left, KeyPhase::Press)?;
        std::thread::sleep(Duration::from_millis(50));
        let mut segment =
            MouseMoveProfile::drag_segment_with_ratio(human_like, pre_jitter, ratio);
        if human_like {
            segment.exec.drag_release_pause_secs = human_like_drag_release_pause_secs();
        }
        self.backend.move_to_with_profile(x2, y2, segment)?;
        std::thread::sleep(Duration::from_millis(50));
        self.mouse_phase_tracked(MouseButton::Left, KeyPhase::Release)?;
        settle_after_mouse_button();
        Ok(ActionResult::success("drag completed"))
    }

    /// Drag with left button from the **current** pointer to (x, y) (`DRAG_TO`).
    ///
    /// OSWorld's `dragTo` presses at the current position; the pointer is not
    /// re-targeted to a separate start point.
    pub fn drag_left_from_current_to(
        &self,
        x: i32,
        y: i32,
        human_like: bool,
        pre_jitter: bool,
    ) -> Result<ActionResult> {
        let (x0, y0) = self.backend.get_position()?;
        self.drag_left_from_to(x0, y0, x, y, human_like, pre_jitter)
    }

    /// Drag with left button through multiple already-resolved screen-pixel waypoints.
    pub fn drag_left_through_points(
        &self,
        points: &[(i32, i32)],
        human_like: bool,
        pre_jitter: bool,
    ) -> Result<ActionResult> {
        if points.len() < 2 {
            return Err(anyhow!("drag requires at least two points"));
        }
        let (x1, y1) = points[0];
        let ratio = effective_fluctuation_ratio();
        let to_start = if human_like {
            MouseMoveProfile::drag_to_start_with_ratio(ratio)
        } else {
            MouseMoveProfile::standard()
        };
        self.backend.move_to_with_profile(x1, y1, to_start)?;
        settle_after_absolute_move();
        std::thread::sleep(Duration::from_millis(50));
        self.mouse_phase_tracked(MouseButton::Left, KeyPhase::Press)?;
        std::thread::sleep(Duration::from_millis(50));
        let last = points.len() - 1;
        for (idx, &(x, y)) in points.iter().enumerate().skip(1) {
            let mut segment =
                MouseMoveProfile::drag_segment_with_ratio(human_like, pre_jitter, ratio);
            if human_like && idx == last {
                segment.exec.drag_release_pause_secs = human_like_drag_release_pause_secs();
            }
            self.backend.move_to_with_profile(x, y, segment)?;
        }
        std::thread::sleep(Duration::from_millis(50));
        self.mouse_phase_tracked(MouseButton::Left, KeyPhase::Release)?;
        settle_after_mouse_button();
        Ok(ActionResult::success("drag completed"))
    }

    /// Hold primary multi-select modifier (Cmd on macOS, Ctrl elsewhere), click each pixel, release.
    pub fn click_add_to_selection_batch(
        &self,
        positions: &[(i32, i32)],
        human_like: bool,
    ) -> Result<ActionResult> {
        if positions.is_empty() {
            return Ok(ActionResult::success("no positions"));
        }
        let profile = move_profile_for_human_like(human_like);
        let meta = if cfg!(target_os = "macos") {
            "command"
        } else {
            "ctrl"
        };
        self.key_phase_tracked(meta, KeyPhase::Press)?;
        std::thread::sleep(Duration::from_millis(50));
        for &(x, y) in positions {
            self.backend.move_to_with_profile(x, y, profile)?;
            settle_after_absolute_move();
            self.backend.click()?;
            settle_after_mouse_button();
            std::thread::sleep(Duration::from_millis(80));
        }
        self.key_phase_tracked(meta, KeyPhase::Release)?;
        settle_after_mouse_button();
        Ok(ActionResult::success("multi-select clicks"))
    }

    /// Click first, then Shift+click second (range selection).
    pub fn click_range_shift(
        &self,
        first: (i32, i32),
        last: (i32, i32),
        human_like: bool,
    ) -> Result<ActionResult> {
        self.click_at(first.0, first.1, human_like)?;
        self.key_phase_tracked("shift", KeyPhase::Press)?;
        std::thread::sleep(Duration::from_millis(50));
        self.click_at(last.0, last.1, human_like)?;
        self.key_phase_tracked("shift", KeyPhase::Release)?;
        settle_after_mouse_button();
        Ok(ActionResult::success("shift range click"))
    }

    /// Click at the given screen coordinates (already resolved to pixels).
    ///
    /// Used by the **coordinate-based** positioning path.
    ///
    /// # Arguments
    /// * `x` - Screen X coordinate in pixels.
    /// * `y` - Screen Y coordinate in pixels.
    pub fn click_at(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))?;
        settle_after_absolute_move();
        self.backend.click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("click"))
    }

    /// Click at an annotated element index.
    ///
    /// Caller passes resolved screen coordinates.
    /// Used by the **index-based** positioning path.
    ///
    /// # Arguments
    /// * `x` - Screen X coordinate in pixels (resolved from index).
    /// * `y` - Screen Y coordinate in pixels (resolved from index).
    pub fn click_index(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.click_at(x, y, human_like)
    }

    /// Double-click at the given screen coordinates.
    ///
    /// Used by the **coordinate-based** positioning path.
    pub fn double_click_at(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))?;
        settle_after_absolute_move();
        self.backend.double_click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("double-click"))
    }

    /// Double-click at an annotated element index.
    ///
    /// Used by the **index-based** positioning path.
    pub fn double_click_index(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.double_click_at(x, y, human_like)
    }

    /// Right-click at the given screen coordinates.
    ///
    /// Used by the **coordinate-based** positioning path.
    pub fn right_click_at(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))?;
        settle_after_absolute_move();
        self.backend.right_click()?;
        settle_after_mouse_button();
        Ok(ActionResult::success("right-click"))
    }

    /// Right-click at an annotated element index.
    ///
    /// Used by the **index-based** positioning path.
    pub fn right_click_index(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.right_click_at(x, y, human_like)
    }

    /// Click `button` at `(x, y)` with `clicks` press/release pairs (`CLICK`).
    ///
    /// Counts the backend cannot express are rejected instead of collapsed to
    /// one click: the caller must know the gesture did not happen as asked.
    pub fn click_button_at(
        &self,
        button: MouseButton,
        x: i32,
        y: i32,
        clicks: u32,
        human_like: bool,
    ) -> Result<ActionResult> {
        match (button, clicks) {
            (MouseButton::Left, 1) => self.click_at(x, y, human_like),
            (MouseButton::Left, 2) => self.double_click_at(x, y, human_like),
            (MouseButton::Right, 1) => self.right_click_at(x, y, human_like),
            (MouseButton::Middle, 1) => {
                self.backend
                    .move_to_with_profile(x, y, move_profile_for_human_like(human_like))?;
                settle_after_absolute_move();
                self.mouse_phase_tracked(MouseButton::Middle, KeyPhase::Press)?;
                self.mouse_phase_tracked(MouseButton::Middle, KeyPhase::Release)?;
                settle_after_mouse_button();
                Ok(ActionResult::success("middle-click"))
            }
            (button, clicks) => Err(anyhow!(
                "{} click with {clicks} clicks is not supported",
                button.as_str()
            )),
        }
    }

    /// Click `button` at the **current** pointer with `clicks` press/release pairs.
    pub fn click_button_here(&self, button: MouseButton, clicks: u32) -> Result<ActionResult> {
        match (button, clicks) {
            (MouseButton::Left, 1) => self.click_here(),
            (MouseButton::Left, 2) => self.double_click_here(),
            (MouseButton::Right, 1) => self.right_click_here(),
            (MouseButton::Middle, 1) => {
                self.mouse_phase_tracked(MouseButton::Middle, KeyPhase::Press)?;
                self.mouse_phase_tracked(MouseButton::Middle, KeyPhase::Release)?;
                settle_after_mouse_button();
                Ok(ActionResult::success("middle-click"))
            }
            (button, clicks) => Err(anyhow!(
                "{} click with {clicks} clicks is not supported",
                button.as_str()
            )),
        }
    }

    /// Move the cursor to the given screen coordinates without clicking.
    ///
    /// Used by the **coordinate-based** positioning path.
    pub fn hover_at(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))
    }

    /// Move the cursor to an annotated element index.
    ///
    /// Used by the **index-based** positioning path.
    pub fn hover_index(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.hover_at(x, y, human_like)
    }

    /// Move the cursor by a relative offset.
    ///
    /// # Arguments
    /// * `dx` - Delta X in pixels.
    /// * `dy` - Delta Y in pixels.
    pub fn move_offset(&self, dx: i32, dy: i32, human_like: bool) -> Result<ActionResult> {
        let (current_x, current_y) = self.backend.get_position()?;
        self.backend.move_to_with_profile(
            current_x + dx,
            current_y + dy,
            move_profile_for_human_like(human_like),
        )
    }

    /// Scroll at the current cursor position.
    ///
    /// # Arguments
    /// * `lines` - Number of lines to scroll.
    pub fn scroll_at_current(&self, lines: i32) -> Result<ActionResult> {
        self.backend.scroll(lines)
    }

    /// Scroll at the current cursor position by **wheel notches** (`SCROLL`).
    ///
    /// Positive `dy` scrolls up, positive `dx` scrolls right — the same sign
    /// convention as `pyautogui.vscroll` / `hscroll`.
    ///
    /// **距离由事件条数决定，不由单条数值决定。** macOS 的滚轮事件契约是 ±10
    /// （`CGEventCreateScrollWheelEvent` 文档：「typically in a range from -10 to
    /// +10，large values may have unexpected results」）。实测：一条 -15 / -190 /
    /// -950 的事件都只滚 1 行 —— 超出契约后数值被应用忽略。所以这里把请求切成
    /// 若干条 [`SCROLL_NOTCH_STEP`]（10）的事件，每条之间隔
    /// [`SCROLL_EVENT_GAP_MS`]（20ms）：应用一个渲染帧只处理一条滚动事件，同帧
    /// 内其余事件会被合并丢掉（实测无间隔发 8 条只滚 2 行，隔 16ms 发 10 条精确
    /// 滚 10 行）。切分之后距离与 notch 数成正比。
    pub fn scroll_at_current_notches(&self, dx: i32, dy: i32) -> Result<ActionResult> {
        let mut events = 0usize;
        for (value, vertical) in [(dy, true), (dx, false)] {
            if value == 0 {
                continue;
            }
            let sign = value.signum();
            let mut remaining = value.abs();
            while remaining > 0 {
                let chunk = remaining.min(SCROLL_NOTCH_STEP);
                let n = sign * chunk;
                if vertical {
                    self.backend.scroll(n)?;
                } else {
                    self.backend.scroll_horizontal(n)?;
                }
                remaining -= chunk;
                events += 1;
                // No gap after the last event: the caller's own post-action delay
                // already covers the repaint.
                if remaining > 0 {
                    std::thread::sleep(Duration::from_millis(self.scroll_gap_ms));
                }
            }
        }
        Ok(ActionResult::success(format!(
            "scrolled ({dx}, {dy}) notches in {events} wheel event(s)"
        )))
    }

    /// Scroll horizontally at the current cursor position (wheel lines).
    pub fn scroll_horizontal_at_current(&self, lines: i32) -> Result<ActionResult> {
        self.backend.scroll_horizontal(lines)
    }

    /// Type text at the current cursor position.
    ///
    /// # Arguments
    /// * `text` - The text to type.
    pub fn type_text(&self, text: &str) -> Result<ActionResult> {
        self.backend.type_text(text)
    }

    /// Execute a hotkey combination.
    ///
    /// The backend presses and releases the keys itself; if it fails half-way the
    /// modifiers stay down. Track them so a later
    /// [`Self::release_stranded_input`] (cancel / error teardown) still clears
    /// them — the same safety net the old unconditional release provided.
    pub fn hotkey(&self, keys: &[&str]) -> Result<ActionResult> {
        for key in keys {
            self.note_key_state(key, KeyPhase::Press);
        }
        let out = self.backend.hotkey(keys);
        if out.is_ok() {
            for key in keys {
                self.note_key_state(key, KeyPhase::Release);
            }
        }
        out
    }

    /// Get the current cursor position.
    pub fn get_position(&self) -> Result<(i32, i32)> {
        self.backend.get_position()
    }

    /// Type text at a specific location.
    ///
    /// Sequence: move → click → type.
    pub fn type_text_at(&self, x: i32, y: i32, text: &str) -> Result<ActionResult> {
        self.type_text_at_with_options(x, y, text, false, false, false)
    }

    /// Select-all hotkey for the current OS (Cmd+A / Ctrl+A).
    pub fn hotkey_select_all(&self) -> Result<ActionResult> {
        if cfg!(target_os = "macos") {
            self.hotkey(&["command", "a"])
        } else {
            self.hotkey(&["ctrl", "a"])
        }
    }

    /// Type at (x,y): optional select-all before typing, optional Enter after (Pointer composite).
    ///
    /// Text always goes through the clipboard — `type_text` (character-by-
    /// character) is intercepted by an active IME.
    pub fn type_text_at_with_options(
        &self,
        x: i32,
        y: i32,
        text: &str,
        clear_first: bool,
        auto_enter: bool,
        human_like: bool,
    ) -> Result<ActionResult> {
        self.click_at(x, y, human_like)?;
        composite_step_gap();
        if clear_first {
            self.hotkey_select_all()?;
            composite_step_gap();
        }
        self.backend.type_text_via_clipboard(text)?;
        if auto_enter {
            self.hotkey(&["return"])?;
        }
        Ok(ActionResult::success("typed"))
    }

    /// Type into focused field (no click): optional select-all, optional Enter.
    ///
    /// Text always goes through the clipboard, same reason as
    /// [`Self::type_text_at_with_options`].
    pub fn type_text_focused_with_options(
        &self,
        text: &str,
        clear_first: bool,
        auto_enter: bool,
    ) -> Result<ActionResult> {
        if clear_first {
            self.hotkey_select_all()?;
            composite_step_gap();
        }
        self.backend.type_text_via_clipboard(text)?;
        if auto_enter {
            self.hotkey(&["return"])?;
        }
        Ok(ActionResult::success("typed focused"))
    }

    /// Scroll at a specific location.
    ///
    /// Sequence: move → scroll.
    pub fn scroll_at(&self, x: i32, y: i32, lines: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))?;
        settle_after_absolute_move();
        composite_step_gap();
        self.backend.scroll(lines)
    }

    /// Move to a specific location without clicking.
    pub fn move_to(&self, x: i32, y: i32, human_like: bool) -> Result<ActionResult> {
        self.backend
            .move_to_with_profile(x, y, move_profile_for_human_like(human_like))
    }

    /// Press or release a mouse button at the **current** cursor position.
    ///
    /// Pass-through for the `MOUSE_DOWN` / `MOUSE_UP` control actions; the
    /// existing `click_*` helpers keep their own composite behaviour.
    pub fn mouse_phase(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult> {
        let out = self.mouse_phase_tracked(button, phase)?;
        settle_after_mouse_button();
        Ok(out)
    }

    /// Press or release a named key.
    pub fn key_phase(&self, name: &str, phase: KeyPhase) -> Result<ActionResult> {
        self.key_phase_tracked(name, phase)
    }

    /// Press then release a named key (`PRESS`).
    pub fn press_key(&self, name: &str) -> Result<ActionResult> {
        self.key_phase_tracked(name, KeyPhase::Press)?;
        composite_step_gap();
        self.key_phase_tracked(name, KeyPhase::Release)
    }
}

#[inline]
fn effective_fluctuation_ratio() -> f64 {
    let percent = crate::platform_config::effective_settings_global()
        .computer_mouse_fluctuation_percent;
    crate::models::clamp_computer_mouse_fluctuation_percent(percent) / 100.0
}

#[inline]
fn move_profile_for_human_like(human_like: bool) -> MouseMoveProfile {
    if human_like {
        MouseMoveProfile::human_like_with_ratio(effective_fluctuation_ratio())
    } else {
        MouseMoveProfile::standard()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A mock backend for testing.
    #[derive(Debug, Default)]
    struct MockBackend {
        actions: Arc<Mutex<Vec<String>>>,
        position: Arc<Mutex<(i32, i32)>>,
    }

    impl MockBackend {
        fn record(&self, action: impl Into<String>) {
            self.actions.lock().unwrap().push(action.into());
        }
    }

    impl ActionBackend for MockBackend {
        fn click(&self) -> Result<ActionResult> {
            self.record("click");
            Ok(ActionResult::success("clicked"))
        }

        fn double_click(&self) -> Result<ActionResult> {
            self.record("double_click");
            Ok(ActionResult::success("double clicked"))
        }

        fn right_click(&self) -> Result<ActionResult> {
            self.record("right_click");
            Ok(ActionResult::success("right clicked"))
        }

        fn move_to_with_profile(
            &self,
            x: i32,
            y: i32,
            profile: MouseMoveProfile,
        ) -> Result<ActionResult> {
            self.record(format!(
                "move_to_with_profile({},{},{:?},drag_release_pause={:.3})",
                x, y, profile.path.strategy, profile.exec.drag_release_pause_secs
            ));
            *self.position.lock().unwrap() = (x, y);
            Ok(ActionResult::success("moved"))
        }

        fn scroll(&self, lines: i32) -> Result<ActionResult> {
            self.record(format!("scroll({})", lines));
            Ok(ActionResult::success("scrolled"))
        }

        fn scroll_horizontal(&self, lines: i32) -> Result<ActionResult> {
            self.record(format!("scroll_horizontal({})", lines));
            Ok(ActionResult::success("scrolled horizontally"))
        }

        fn type_text(&self, text: &str) -> Result<ActionResult> {
            self.record(format!("type_text({})", text));
            Ok(ActionResult::success("typed"))
        }

        fn type_text_via_clipboard(&self, text: &str) -> Result<ActionResult> {
            self.record(format!("type_text_via_clipboard({})", text));
            Ok(ActionResult::success("pasted via clipboard"))
        }

        fn hotkey(&self, keys: &[&str]) -> Result<ActionResult> {
            self.record(format!("hotkey({})", keys.join("+")));
            Ok(ActionResult::success("hotkey pressed"))
        }

        fn get_position(&self) -> Result<(i32, i32)> {
            Ok(*self.position.lock().unwrap())
        }

        fn key_phase(&self, name: &str, phase: KeyPhase) -> Result<ActionResult> {
            self.record(format!("key_phase({name},{phase:?})"));
            Ok(ActionResult::success("key"))
        }

        fn mouse_phase(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult> {
            self.record(format!("mouse_phase({button:?},{phase:?})"));
            Ok(ActionResult::success("mouse phase"))
        }
    }

    #[test]
    fn release_stranded_input_releases_only_what_is_held() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));

        executor.key_phase("shift", KeyPhase::Press).unwrap();
        executor.mouse_phase(MouseButton::Right, KeyPhase::Press).unwrap();
        calls.lock().unwrap().clear();

        executor.release_stranded_input().unwrap();

        let calls = calls.lock().unwrap();
        let joined = calls.join(" | ");
        assert!(joined.contains("key_phase(shift,Release)"), "{joined}");
        assert!(joined.contains("mouse_phase(Right,Release)"), "{joined}");
        assert!(!joined.contains("control"), "{joined}");
        assert!(!joined.contains("Left"), "{joined}");
    }

    /// 没按过任何键时释放必须一次平台调用都不发。
    ///
    /// macOS 上每次释放都是一次同步主线程 hop；没有主 runloop 的进程
    /// （standalone server / headless）会永久阻塞在那里，把整回合卡在 `running`。
    #[test]
    fn release_stranded_input_is_a_noop_when_nothing_was_pressed() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));

        executor.release_stranded_input().unwrap();
        executor.release_stranded_input().unwrap();

        assert!(
            calls.lock().unwrap().is_empty(),
            "no synthetic input expected: {:?}",
            calls.lock().unwrap()
        );
    }

    /// 按下后没释放（`drag` 中途失败之类）的键仍要被兜底释放，且只释放一次。
    #[test]
    fn release_stranded_input_clears_held_state_after_release() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));

        executor.mouse_phase(MouseButton::Left, KeyPhase::Press).unwrap();
        calls.lock().unwrap().clear();

        executor.release_stranded_input().unwrap();
        executor.release_stranded_input().unwrap();

        let calls = calls.lock().unwrap();
        let joined = calls.join(" | ");
        assert!(joined.contains("mouse_phase(Left,Release)"), "{joined}");
        assert_eq!(
            joined.matches("mouse_phase(Left,Release)").count(),
            1,
            "{joined}"
        );
    }

    /// A backend that cannot release one of the keys must not stop the rest.
    struct FailingModifierBackend {
        actions: Arc<Mutex<Vec<String>>>,
    }

    impl ActionBackend for FailingModifierBackend {
        fn click(&self) -> Result<ActionResult> {
            Ok(ActionResult::success("click"))
        }
        fn double_click(&self) -> Result<ActionResult> {
            Ok(ActionResult::success("double"))
        }
        fn right_click(&self) -> Result<ActionResult> {
            Ok(ActionResult::success("right"))
        }
        fn move_to_with_profile(
            &self,
            _x: i32,
            _y: i32,
            _p: MouseMoveProfile,
        ) -> Result<ActionResult> {
            Ok(ActionResult::success("move"))
        }
        fn scroll(&self, _lines: i32) -> Result<ActionResult> {
            Ok(ActionResult::success("scroll"))
        }
        fn scroll_horizontal(&self, _lines: i32) -> Result<ActionResult> {
            Ok(ActionResult::success("hscroll"))
        }
        fn type_text(&self, _text: &str) -> Result<ActionResult> {
            Ok(ActionResult::success("type"))
        }
        fn type_text_via_clipboard(&self, _text: &str) -> Result<ActionResult> {
            Ok(ActionResult::success("paste"))
        }
        fn hotkey(&self, _keys: &[&str]) -> Result<ActionResult> {
            Ok(ActionResult::success("hotkey"))
        }
        fn get_position(&self) -> Result<(i32, i32)> {
            Ok((0, 0))
        }
        fn key_phase(&self, name: &str, phase: KeyPhase) -> Result<ActionResult> {
            self.actions
                .lock()
                .unwrap()
                .push(format!("key_phase({name},{phase:?})"));
            if name == "alt" {
                anyhow::bail!("alt is not addressable here");
            }
            Ok(ActionResult::success("key"))
        }
        fn mouse_phase(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult> {
            self.actions
                .lock()
                .unwrap()
                .push(format!("mouse_phase({button:?},{phase:?})"));
            Ok(ActionResult::success("mouse phase"))
        }
    }

    #[test]
    fn release_stranded_input_ignores_individual_failures() {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let backend = FailingModifierBackend {
            actions: actions.clone(),
        };
        let executor = ActionExecutor::new(Box::new(backend));

        // Hold a set of inputs, then release: `alt` fails inside the backend, but
        // the call must still succeed and the remaining held inputs must still be
        // released.
        for key in ["control", "alt", "shift", "meta"] {
            let _ = executor.key_phase(key, KeyPhase::Press);
        }
        executor
            .mouse_phase(MouseButton::Right, KeyPhase::Press)
            .unwrap();
        actions.lock().unwrap().clear();

        executor.release_stranded_input().unwrap();

        let joined = actions.lock().unwrap().join(" | ");
        assert!(joined.contains("key_phase(control,Release)"), "{joined}");
        assert!(joined.contains("key_phase(shift,Release)"), "{joined}");
        assert!(joined.contains("key_phase(meta,Release)"), "{joined}");
        assert!(joined.contains("mouse_phase(Right,Release)"), "{joined}");
    }

    #[test]
    fn test_click_at() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        let result = executor.click_at(100, 200, false).unwrap();
        assert!(result.success);
    }

    #[test]
    fn test_click_index() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        let result = executor.click_index(100, 200, false).unwrap();
        assert!(result.success);
    }

    #[test]
    fn test_move_offset() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        executor.move_offset(10, 20, false).unwrap();
        let (x, y) = executor.get_position().unwrap();
        assert_eq!(x, 10);
        assert_eq!(y, 20);
    }

    #[test]
    fn test_type_text_at() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        let result = executor.type_text_at(100, 200, "hello").unwrap();
        assert!(result.success);
    }

    #[test]
    fn mouse_button_parses_osworld_names() {
        assert_eq!(MouseButton::parse("left"), Some(MouseButton::Left));
        assert_eq!(MouseButton::parse(" MIDDLE "), Some(MouseButton::Middle));
        assert_eq!(MouseButton::parse("right"), Some(MouseButton::Right));
        assert_eq!(MouseButton::parse("scroll"), None);
        assert_eq!(MouseButton::Middle.as_str(), "middle");
    }

    #[test]
    fn scroll_notches_are_split_into_contract_sized_events() {
        // 一条事件的数值上限是 Apple 契约的 ±10，距离靠条数：30 → 3 条事件。
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        let out = executor.scroll_at_current_notches(0, -30).unwrap();
        assert!(out.message.contains("-30"), "{}", out.message);
        assert!(out.message.contains("3 wheel event"), "{}", out.message);
    }

    #[test]
    fn scroll_zero_notches_is_a_noop_not_an_error() {
        // The arg layer rejects `dx == 0 && dy == 0`; by the time we reach the
        // executor an all-zero call is simply nothing to do.
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        assert!(executor.scroll_at_current_notches(0, 0).is_ok());
    }

    #[test]
    fn click_button_at_covers_all_three_buttons() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        executor
            .click_button_at(MouseButton::Left, 10, 20, 1, false)
            .unwrap();
        executor
            .click_button_at(MouseButton::Left, 10, 20, 2, false)
            .unwrap();
        executor
            .click_button_at(MouseButton::Right, 10, 20, 1, false)
            .unwrap();
        executor
            .click_button_at(MouseButton::Middle, 10, 20, 1, false)
            .unwrap();
        // Unsupported counts are rejected, never collapsed to one click.
        assert!(executor
            .click_button_at(MouseButton::Middle, 10, 20, 2, false)
            .is_err());
        assert!(executor
            .click_button_at(MouseButton::Left, 10, 20, 3, false)
            .is_err());
    }

    #[test]
    fn click_button_here_covers_all_three_buttons() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        executor.click_button_here(MouseButton::Left, 1).unwrap();
        executor.click_button_here(MouseButton::Left, 2).unwrap();
        executor.click_button_here(MouseButton::Right, 1).unwrap();
        executor.click_button_here(MouseButton::Middle, 1).unwrap();
        assert!(executor.click_button_here(MouseButton::Right, 2).is_err());
    }

    #[test]
    fn scroll_at_current_notches_drives_both_axes() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        executor.scroll_at_current_notches(20, -30).unwrap();
        executor.scroll_at_current_notches(0, 0).unwrap();
    }

    #[test]
    fn drag_from_current_uses_the_live_pointer_as_start() {
        let backend = Box::new(MockBackend::default());
        let executor = ActionExecutor::new(backend);
        executor.move_to(5, 6, false).unwrap();
        executor
            .drag_left_from_current_to(50, 60, false, true)
            .unwrap();
        assert_eq!(executor.get_position().unwrap(), (50, 60));
        // Same start and end is still an error: nothing to drag.
        assert!(executor
            .drag_left_from_current_to(50, 60, false, true)
            .is_err());
    }

    fn drag_release_pause_of(record: &str) -> f64 {
        record
            .rsplit("drag_release_pause=")
            .next()
            .unwrap()
            .trim_end_matches(')')
            .parse::<f64>()
            .unwrap()
    }

    #[test]
    fn human_like_click_has_no_drag_release_pause() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));
        executor.click_at(10, 20, true).unwrap();
        let calls = calls.lock().unwrap();
        let moves: Vec<&String> = calls
            .iter()
            .filter(|s| s.starts_with("move_to_with_profile"))
            .collect();
        assert_eq!(moves.len(), 1, "{calls:?}");
        assert_eq!(drag_release_pause_of(moves[0]), 0.0, "{calls:?}");
    }

    #[test]
    fn human_like_drag_release_pause_only_before_release() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));
        executor.drag_left_from_to(10, 10, 100, 100, true, false).unwrap();
        let calls = calls.lock().unwrap();
        let moves: Vec<&String> = calls
            .iter()
            .filter(|s| s.starts_with("move_to_with_profile"))
            .collect();
        assert_eq!(moves.len(), 2, "{calls:?}");
        assert_eq!(drag_release_pause_of(moves[0]), 0.0, "移到起点不应停顿：{calls:?}");
        assert!(
            (1.0..=2.0).contains(&drag_release_pause_of(moves[1])),
            "拖拽最后一段松开前应有 1–2s drag release pause：{calls:?}"
        );
        let release = calls
            .iter()
            .position(|s| s == "mouse_phase(Left,Release)")
            .unwrap();
        let last_move = calls
            .iter()
            .rposition(|s| s.starts_with("move_to_with_profile"))
            .unwrap();
        assert!(last_move < release, "drag release pause 应在松开左键前：{calls:?}");
    }

    #[test]
    fn human_like_multi_point_drag_release_pause_only_on_last_segment() {
        let backend = MockBackend::default();
        let calls = backend.actions.clone();
        let executor = ActionExecutor::new(Box::new(backend));
        executor
            .drag_left_through_points(&[(10, 10), (50, 50), (100, 100)], true, false)
            .unwrap();
        let calls = calls.lock().unwrap();
        let moves: Vec<&String> = calls
            .iter()
            .filter(|s| s.starts_with("move_to_with_profile"))
            .collect();
        assert_eq!(moves.len(), 3, "{calls:?}");
        assert_eq!(drag_release_pause_of(moves[0]), 0.0, "{calls:?}");
        assert_eq!(drag_release_pause_of(moves[1]), 0.0, "{calls:?}");
        assert!(
            (1.0..=2.0).contains(&drag_release_pause_of(moves[2])),
            "只有最后一段加 drag release pause：{calls:?}"
        );
    }
}
