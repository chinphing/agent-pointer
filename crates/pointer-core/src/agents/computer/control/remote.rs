//! `RemoteControl`: compiles [`ComputerControl`] calls into OSWorld pyautogui
//! statements and hands them to an injected transport.
//!
//! Script generation is **pure** and unit-tested; the transport is a trait so
//! the HTTP client can be added without touching the action mapping.
//!
//! # Status: reserved for OSWorld evaluation — not wired up
//!
//! This module is **prepared, not connected**. It exists so the action mapping
//! can be checked against OSWorld without a VM, but nothing in the product
//! selects it yet:
//!
//! - the only `RemoteTransport` implementation in the tree is the test double
//!   `RecordingTransport` (below); there is no HTTP client;
//! - `RemoteControl::new` has no production call site;
//! - `control_for_conversation` returns either `SandboxControl` or
//!   `LocalControl` — it never returns `RemoteControl`.
//!
//! Do not assume remote control is available, and do not treat remote-only
//! symptoms as production bugs, until a transport is actually wired in.
//!
//! # Deviations from OSWorld `execute_action` (verify before evaluation)
//!
//! | action | OSWorld | here | why |
//! |---|---|---|---|
//! | `MOVE_TO` | `moveTo(x, y, duration=, tween=easeInQuad)` | `moveTo(x, y)` | the VM needs no human-like easing; no artificial delay |
//! | `WAIT` | no-op | no script | OSWorld treats it as a terminal signal; pacing lives in the tool layer |
//! | `TYPING` | `typewrite(t)` | `typewrite(t)` for ASCII, `pyperclip.copy` + `ctrl+v` otherwise | `typewrite` silently drops non-ASCII; the VM's own clipboard is reachable, the host one is not |
//!
//! Everything else is emitted one-for-one.

use anyhow::Result;

use super::ComputerControl;
use crate::agents::computer::input::actions::MouseButton;

/// Executes generated scripts and answers observation calls on the remote host.
///
/// **No production implementation.** The only implementor in the tree is the
/// test double `RecordingTransport`; the HTTP client for an OSWorld VM was
/// never written. This trait only describes the shape such a client would have.
pub trait RemoteTransport: Send + Sync {
    /// Run one pyautogui script on the VM.
    fn execute(&self, script: &str) -> Result<()>;
    /// Current screen as JPEG bytes.
    fn screenshot(&self) -> Result<Vec<u8>>;
    /// Screen size in pixels.
    fn screen_size(&self) -> Result<(u32, u32)>;
    /// Pointer position in screen pixels.
    fn cursor_position(&self) -> Result<(i32, i32)>;
}

/// Remote implementation of [`ComputerControl`].
///
/// Reserved for OSWorld evaluation: reachable only by constructing it directly,
/// as the tests in this module do. No production code path builds one — see the
/// module docs above.
pub struct RemoteControl {
    transport: Box<dyn RemoteTransport>,
}

impl RemoteControl {
    pub fn new(transport: Box<dyn RemoteTransport>) -> Self {
        Self { transport }
    }

    fn run(&self, script: String) -> Result<()> {
        if script.is_empty() {
            return Ok(());
        }
        self.transport.execute(&script)
    }
}

fn button_name(button: MouseButton) -> &'static str {
    button.as_str()
}

/// Python string literal for `text`, escaping the characters that would
/// otherwise break the generated script.
pub fn python_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// `MOVE_TO`.
pub fn move_to_script(x: i32, y: i32) -> String {
    format!("pyautogui.moveTo({x}, {y})")
}

/// `CLICK`. `x`/`y` are omitted when the click targets the current pointer.
pub fn click_script(button: MouseButton, x: Option<i32>, y: Option<i32>, clicks: u32) -> String {
    let mut args = format!("button='{}'", button_name(button));
    if let (Some(x), Some(y)) = (x, y) {
        args.push_str(&format!(", x={x}, y={y}"));
    }
    if clicks > 1 {
        args.push_str(&format!(", clicks={clicks}"));
    }
    format!("pyautogui.click({args})")
}

/// `DRAG_TO` — always from the current pointer, left button.
pub fn drag_to_script(x: i32, y: i32) -> String {
    format!("pyautogui.dragTo({x}, {y}, duration=1.0, button='left', mouseDownUp=True)")
}

/// `SCROLL` — one statement per non-zero axis.
pub fn scroll_script(dx: i32, dy: i32) -> String {
    let mut parts: Vec<String> = Vec::new();
    if dx != 0 {
        parts.push(format!("pyautogui.hscroll({dx})"));
    }
    if dy != 0 {
        parts.push(format!("pyautogui.vscroll({dy})"));
    }
    parts.join("\n")
}

/// 非 ASCII 文本走 VM 内部剪贴板时，缺 `pyperclip` 的显式报错文案。
///
/// 降级回 `typewrite` 等于继续丢字（它只认键盘映射里存在的键），所以这里宁可失败。
const PYPERCLIP_MISSING: &str =
    "远程 VM 缺少 pyperclip，非 ASCII 文本无法输入（在 VM 内 pip install pyperclip）";

/// `TYPING`.
///
/// `pyautogui.typewrite` 只认键盘映射里存在的键：中文、emoji 会被**静默丢弃**
/// （实测 "腾讯财报0700" 只进去 "0700"，退出码还是 0）。远程档位没有宿主 ↔ VM
/// 剪贴板通道，但 VM 自己有一块剪贴板——非 ASCII 改走 `pyperclip.copy` + `ctrl+v`，
/// 粘完把 VM 原本的剪贴板写回去。
pub fn typing_script(text: &str) -> String {
    if text.is_ascii() {
        return format!("pyautogui.typewrite({})", python_str(text));
    }
    let lines: Vec<String> = vec![
        "import pyautogui as _pg".into(),
        "try:".into(),
        "    import pyperclip as _pc".into(),
        "except Exception:".into(),
        format!("    raise RuntimeError({})", python_str(PYPERCLIP_MISSING)),
        // 先存原剪贴板；读不到（空剪贴板 / 后端异常）就不做恢复。
        "try:".into(),
        "    _prev = _pc.paste()".into(),
        "except Exception:".into(),
        "    _prev = None".into(),
        format!("_pc.copy({})", python_str(text)),
        "_pg.hotkey('ctrl', 'v')".into(),
        "if _prev is not None:".into(),
        "    import time as _t".into(),
        // 给目标应用一点时间读完剪贴板，否则粘出来的是恢复后的旧内容。
        "    _t.sleep(0.08)".into(),
        "    try:".into(),
        "        _pc.copy(_prev)".into(),
        "    except Exception:".into(),
        "        pass".into(),
    ];
    lines.join("\n")
}

/// `HOTKEY`.
pub fn hotkey_script(keys: &[String]) -> String {
    let args: Vec<String> = keys.iter().map(|k| python_str(k)).collect();
    format!("pyautogui.hotkey({})", args.join(", "))
}

impl ComputerControl for RemoteControl {
    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.run(move_to_script(x, y))
    }

    fn click(
        &self,
        button: MouseButton,
        x: Option<i32>,
        y: Option<i32>,
        clicks: u32,
    ) -> Result<()> {
        if clicks == 0 {
            anyhow::bail!("clicks must be at least 1");
        }
        self.run(click_script(button, x, y, clicks))
    }

    fn mouse_down(&self, button: MouseButton) -> Result<()> {
        self.run(format!(
            "pyautogui.mouseDown(button='{}')",
            button_name(button)
        ))
    }

    fn mouse_up(&self, button: MouseButton) -> Result<()> {
        self.run(format!(
            "pyautogui.mouseUp(button='{}')",
            button_name(button)
        ))
    }

    fn right_click(&self, x: i32, y: i32) -> Result<()> {
        self.run(format!("pyautogui.rightClick(x={x}, y={y})"))
    }

    fn double_click(&self, x: i32, y: i32) -> Result<()> {
        self.run(format!("pyautogui.doubleClick(x={x}, y={y})"))
    }

    fn drag_to(&self, x: i32, y: i32, _pre_jitter: bool) -> Result<()> {
        self.run(drag_to_script(x, y))
    }

    fn scroll(&self, dx: i32, dy: i32) -> Result<()> {
        self.run(scroll_script(dx, dy))
    }

    fn typing(&self, text: &str) -> Result<()> {
        self.run(typing_script(text))
    }

    fn press(&self, key: &str) -> Result<()> {
        self.run(format!("pyautogui.press({})", python_str(key)))
    }

    fn key_down(&self, key: &str) -> Result<()> {
        self.run(format!("pyautogui.keyDown({})", python_str(key)))
    }

    fn key_up(&self, key: &str) -> Result<()> {
        self.run(format!("pyautogui.keyUp({})", python_str(key)))
    }

    fn release_stranded_input(&self) -> Result<()> {
        let script = [
            "import pyautogui as _pg",
            "for _k in ('ctrl', 'alt', 'shift', 'cmd'):",
            "    try:",
            "        _pg.keyUp(_k)",
            "    except Exception:",
            "        pass",
            "for _b in ('left', 'middle', 'right'):",
            "    try:",
            "        _pg.mouseUp(button=_b)",
            "    except Exception:",
            "        pass",
        ]
        .join("\n");
        self.run(script)
    }

    fn hotkey(&self, keys: &[String]) -> Result<()> {
        if keys.is_empty() {
            anyhow::bail!("hotkey needs at least one key");
        }
        self.run(hotkey_script(keys))
    }

    /// `WAIT` is a terminal signal in OSWorld; pacing belongs to the tool layer.
    fn wait(&self, _ms: u64) -> Result<()> {
        Ok(())
    }

    fn screenshot(&self) -> Result<Vec<u8>> {
        self.transport.screenshot()
    }

    fn screen_size(&self) -> Result<(u32, u32)> {
        self.transport.screen_size()
    }

    fn cursor_position(&self) -> Result<(i32, i32)> {
        self.transport.cursor_position()
    }

    /// 远程沙箱只有一块虚拟屏，编号固定 `0`。
    fn monitors(&self) -> Result<Vec<crate::models::ComputerMonitor>> {
        let (width, height) = self.transport.screen_size()?;
        Ok(vec![crate::models::ComputerMonitor {
            id: "0".to_string(),
            left: 0,
            top: 0,
            width: width.max(1) as i32,
            height: height.max(1) as i32,
            is_primary: true,
            work_area: None,
        }])
    }

    /// 远程 VM 的剪贴板没有读回通道：`RemoteTransport` 只能执行脚本、取截图。
    ///
    /// 明确报「不支持」，**不**回落到宿主剪贴板——那会把用户 Mac 上复制的内容
    /// 当成 VM 里的剪贴板交给模型。
    fn set_clipboard_text(&self, _text: &str) -> Result<()> {
        anyhow::bail!("远程桌面后端不支持写剪贴板（没有回读通道）；请在 VM 内用键盘输入")
    }

    fn get_clipboard_text(&self) -> Result<Option<String>> {
        anyhow::bail!("远程桌面后端不支持读剪贴板（没有回读通道）")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingTransport {
        scripts: Arc<Mutex<Vec<String>>>,
    }

    impl RemoteTransport for RecordingTransport {
        fn execute(&self, script: &str) -> Result<()> {
            self.scripts.lock().unwrap().push(script.to_string());
            Ok(())
        }
        fn screenshot(&self) -> Result<Vec<u8>> {
            Ok(vec![1, 2, 3])
        }
        fn screen_size(&self) -> Result<(u32, u32)> {
            Ok((1920, 1080))
        }
        fn cursor_position(&self) -> Result<(i32, i32)> {
            Ok((7, 9))
        }
    }

    fn control() -> (RemoteControl, Arc<Mutex<Vec<String>>>) {
        let t = RecordingTransport::default();
        let scripts = t.scripts.clone();
        (RemoteControl::new(Box::new(t)), scripts)
    }

    fn only_script(scripts: &Arc<Mutex<Vec<String>>>) -> String {
        let s = scripts.lock().unwrap();
        assert_eq!(s.len(), 1, "expected one script, got {s:?}");
        s[0].clone()
    }

    #[test]
    fn move_to_matches_osworld_shape() {
        let (c, s) = control();
        c.move_to(10, 20).unwrap();
        assert_eq!(only_script(&s), "pyautogui.moveTo(10, 20)");
    }

    /// 远程 VM 只有一块屏；编号固定，尺寸来自 transport。
    #[test]
    fn monitors_report_the_single_vm_display() {
        let (c, _) = control();
        let monitors = c.monitors().unwrap();
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].id, "0");
        assert_eq!((monitors[0].width, monitors[0].height), (1920, 1080));
        assert!(monitors[0].is_primary);
    }

    /// 没有回读通道的剪贴板必须报「不支持」，不能悄悄落到宿主剪贴板。
    #[test]
    fn clipboard_is_unsupported_not_hosted() {
        let (c, s) = control();
        let set_err = c.set_clipboard_text("x").unwrap_err().to_string();
        let get_err = c.get_clipboard_text().unwrap_err().to_string();
        assert!(
            set_err.contains("不支持"),
            "写剪贴板的错误要说清「不支持」: {set_err}"
        );
        assert!(
            get_err.contains("不支持"),
            "读剪贴板的错误要说清「不支持」: {get_err}"
        );
        assert!(s.lock().unwrap().is_empty(), "剪贴板不该发脚本到 VM");
    }

    /// 宿主剪贴板的读写探针：`pbcopy` / `pbpaste` 是独立进程，不碰本进程的
    /// AppKit。`cargo test` 的用例跑在派生线程上，走 `platform::clipboard`
    /// 会等主队列 5 秒然后超时（用例线程永远不排空主队列）。
    ///
    /// `Drop` 里还原用户原本的剪贴板内容，用例中途 panic 也不把哨兵值留在机器上。
    #[cfg(target_os = "macos")]
    struct HostClipboard(Option<String>);

    #[cfg(target_os = "macos")]
    impl HostClipboard {
        fn save() -> Self {
            let saved = std::process::Command::new("pbpaste")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
            Self(saved)
        }

        fn write(text: &str) {
            use std::io::Write as _;
            let mut child = std::process::Command::new("pbcopy")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("spawn pbcopy");
            child
                .stdin
                .as_mut()
                .expect("pbcopy stdin")
                .write_all(text.as_bytes())
                .expect("write sentinel to pbcopy");
            assert!(child.wait().expect("wait pbcopy").success(), "pbcopy failed");
        }

        fn read() -> String {
            let out = std::process::Command::new("pbpaste")
                .output()
                .expect("run pbpaste");
            assert!(out.status.success(), "pbpaste failed");
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for HostClipboard {
        fn drop(&mut self) {
            match &self.0 {
                Some(previous) => Self::write(previous),
                // 原本没有文本（空剪贴板或图片）：清成空串，别留哨兵。
                None => Self::write(""),
            }
        }
    }

    /// 剪贴板「不支持」的完整契约：**报错**、**文案说清不支持**、**不碰宿主剪贴板**。
    ///
    /// 最后一条才是重点：悄悄回落到宿主剪贴板，模型就会把用户 Mac 上复制的内容
    /// 当成 VM 里的剪贴板。这里先往宿主剪贴板写一个哨兵值，调用前后各读一次。
    #[cfg(target_os = "macos")]
    #[test]
    fn clipboard_calls_leave_the_host_clipboard_alone() {
        const SENTINEL: &str = "pointer-remote-clipboard-sentinel-9f2c";

        let host = HostClipboard::save();
        HostClipboard::write(SENTINEL);
        assert_eq!(
            HostClipboard::read(),
            SENTINEL,
            "宿主剪贴板没写进去，用例前提不成立"
        );

        let (c, scripts) = control();
        let set_err = c
            .set_clipboard_text("remote-should-not-touch-host")
            .unwrap_err()
            .to_string();
        let get_err = c.get_clipboard_text().unwrap_err().to_string();

        assert!(
            set_err.contains("不支持"),
            "写剪贴板的错误要说清「不支持」: {set_err}"
        );
        assert!(
            get_err.contains("不支持"),
            "读剪贴板的错误要说清「不支持」: {get_err}"
        );
        assert!(
            !get_err.contains(SENTINEL) && !set_err.contains(SENTINEL),
            "远程剪贴板的错误把宿主剪贴板内容带出来了: set={set_err} get={get_err}"
        );

        assert_eq!(
            HostClipboard::read(),
            SENTINEL,
            "远程剪贴板调用动了宿主剪贴板（哨兵值被覆盖）"
        );
        assert!(
            scripts.lock().unwrap().is_empty(),
            "剪贴板不该发脚本到 VM"
        );
        eprintln!("remote clipboard: set_err={set_err} | get_err={get_err} | host clipboard after calls={:?}", HostClipboard::read());
        drop(host);
    }

    #[test]
    fn click_covers_positioned_and_bare_forms() {
        let (c, s) = control();
        c.click(MouseButton::Left, Some(1), Some(2), 1).unwrap();
        assert_eq!(only_script(&s), "pyautogui.click(button='left', x=1, y=2)");

        let (c, s) = control();
        c.click(MouseButton::Left, Some(1), Some(2), 2).unwrap();
        assert_eq!(
            only_script(&s),
            "pyautogui.click(button='left', x=1, y=2, clicks=2)"
        );

        let (c, s) = control();
        c.click(MouseButton::Right, None, None, 1).unwrap();
        assert_eq!(only_script(&s), "pyautogui.click(button='right')");
    }

    #[test]
    fn click_rejects_zero_clicks() {
        let (c, _) = control();
        assert!(c.click(MouseButton::Left, Some(1), Some(2), 0).is_err());
    }

    #[test]
    fn mouse_phase_and_key_phase_emit_named_calls() {
        let (c, s) = control();
        c.mouse_down(MouseButton::Left).unwrap();
        c.mouse_up(MouseButton::Right).unwrap();
        c.key_down("shift").unwrap();
        c.key_up("shift").unwrap();
        let log = s.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![
                "pyautogui.mouseDown(button='left')".to_string(),
                "pyautogui.mouseUp(button='right')".to_string(),
                "pyautogui.keyDown('shift')".to_string(),
                "pyautogui.keyUp('shift')".to_string(),
            ]
        );
    }

    #[test]
    fn right_and_double_click_emit_dedicated_calls() {
        let (c, s) = control();
        c.right_click(3, 4).unwrap();
        assert_eq!(only_script(&s), "pyautogui.rightClick(x=3, y=4)");

        let (c, s) = control();
        c.double_click(3, 4).unwrap();
        assert_eq!(only_script(&s), "pyautogui.doubleClick(x=3, y=4)");
    }

    #[test]
    fn drag_to_uses_current_pointer_semantics() {
        let (c, s) = control();
        c.drag_to(30, 40, true).unwrap();
        assert_eq!(
            only_script(&s),
            "pyautogui.dragTo(30, 40, duration=1.0, button='left', mouseDownUp=True)"
        );
    }

    #[test]
    fn scroll_emits_one_statement_per_axis() {
        assert_eq!(scroll_script(0, -3), "pyautogui.vscroll(-3)");
        assert_eq!(scroll_script(5, 0), "pyautogui.hscroll(5)");
        assert_eq!(
            scroll_script(5, -3),
            "pyautogui.hscroll(5)\npyautogui.vscroll(-3)"
        );
        assert_eq!(scroll_script(0, 0), "");
    }

    #[test]
    fn scroll_with_no_axis_sends_nothing() {
        let (c, s) = control();
        c.scroll(0, 0).unwrap();
        assert!(s.lock().unwrap().is_empty());
    }

    #[test]
    fn typing_escapes_quotes_and_newlines() {
        let (c, s) = control();
        c.typing("it's\nfine\\ok").unwrap();
        assert_eq!(
            only_script(&s),
            "pyautogui.typewrite('it\\'s\\nfine\\\\ok')"
        );
    }

    /// 纯 ASCII 仍然走 `typewrite`：快、无副作用，不该碰 VM 剪贴板。
    #[test]
    fn typing_ascii_uses_typewrite_only() {
        let (c, s) = control();
        c.typing("hello world").unwrap();
        let script = only_script(&s);
        assert_eq!(script, "pyautogui.typewrite('hello world')");
        assert!(
            !script.contains("pyperclip"),
            "ASCII 不该碰剪贴板: {script}"
        );
    }

    /// 非 ASCII 走 VM 内部剪贴板：先存原剪贴板 → 写入新内容 → `ctrl+v` → 写回。
    /// 任何一步缺了都会回到「静默丢字」或「用户剪贴板被吃掉」。
    #[test]
    fn typing_non_ascii_uses_vm_clipboard_and_restores_it() {
        let (c, s) = control();
        c.typing("腾讯财报0700").unwrap();
        let script = only_script(&s);

        assert!(
            !script.contains("typewrite"),
            "非 ASCII 不能落到 typewrite（会丢字）: {script}"
        );
        assert!(script.contains("import pyperclip as _pc"), "{script}");
        assert!(script.contains("_prev = _pc.paste()"), "缺「先存原剪贴板」: {script}");
        assert!(script.contains("_pc.copy('腾讯财报0700')"), "{script}");
        assert!(script.contains("_pg.hotkey('ctrl', 'v')"), "{script}");
        assert!(
            script.contains("_t.sleep(0.08)"),
            "粘完要留时间给目标应用: {script}"
        );
        assert!(
            script.contains("_pc.copy(_prev)"),
            "缺「粘完写回原剪贴板」: {script}"
        );

        let at = |needle: &str| {
            script
                .find(needle)
                .unwrap_or_else(|| panic!("脚本里没有 {needle}: {script}"))
        };
        assert!(
            at("_prev = _pc.paste()") < at("_pc.copy('腾讯财报0700')"),
            "必须先存原剪贴板再写新内容: {script}"
        );
        assert!(
            at("_pc.copy('腾讯财报0700')") < at("_pg.hotkey('ctrl', 'v')"),
            "先写剪贴板再粘贴: {script}"
        );
        assert!(
            at("_pg.hotkey('ctrl', 'v')") < at("_pc.copy(_prev)"),
            "粘完才写回原剪贴板: {script}"
        );
    }

    /// 非 ASCII 路径同样走 `python_str`：引号、换行、反斜杠都要转义成合法 Python。
    #[test]
    fn typing_non_ascii_escapes_the_pasted_literal() {
        let (c, s) = control();
        c.typing("中文'x'\n\\ok").unwrap();
        let script = only_script(&s);
        assert!(
            script.contains("_pc.copy('中文\\'x\\'\\n\\\\ok')"),
            "粘贴内容转义不对: {script}"
        );
    }

    /// VM 里没有 `pyperclip` 时必须显式失败，**不**降级回 `typewrite`（那会继续丢字）。
    #[test]
    fn typing_without_pyperclip_fails_loudly() {
        let (c, s) = control();
        c.typing("中文").unwrap();
        let script = only_script(&s);
        assert!(script.contains("raise RuntimeError("), "{script}");
        assert!(
            script.contains("缺少 pyperclip") && script.contains("非 ASCII 文本无法输入"),
            "报错要说明「VM 缺 pyperclip，中文无法输入」: {script}"
        );
        assert!(!script.contains("typewrite"), "{script}");
    }

    #[test]
    fn hotkey_quotes_each_key() {
        let (c, s) = control();
        c.hotkey(&["command".to_string(), "c".to_string()]).unwrap();
        assert_eq!(only_script(&s), "pyautogui.hotkey('command', 'c')");
    }

    #[test]
    fn hotkey_needs_at_least_one_key() {
        let (c, _) = control();
        assert!(c.hotkey(&[]).is_err());
    }

    #[test]
    fn wait_emits_no_script() {
        let (c, s) = control();
        c.wait(500).unwrap();
        assert!(s.lock().unwrap().is_empty());
    }

    #[test]
    fn observation_delegates_to_the_transport() {
        let (c, _) = control();
        assert_eq!(c.screen_size().unwrap(), (1920, 1080));
        assert_eq!(c.cursor_position().unwrap(), (7, 9));
        assert_eq!(c.screenshot().unwrap(), vec![1, 2, 3]);
    }

    /// Every one of the 13 `computer_13` actions, one row per action, in the
    /// order of design §4.1. This is the alignment contract: the emitted
    /// pyautogui statement must match the table verbatim.
    #[test]
    fn all_thirteen_actions_match_the_osworld_table() {
        struct Row {
            action: &'static str,
            expected: &'static str,
            call: fn(&RemoteControl),
        }

        let rows = [
            Row {
                action: "MOVE_TO",
                expected: "pyautogui.moveTo(120, 240)",
                call: |c| c.move_to(120, 240).unwrap(),
            },
            Row {
                action: "CLICK",
                expected: "pyautogui.click(button='left', x=120, y=240)",
                call: |c| c.click(MouseButton::Left, Some(120), Some(240), 1).unwrap(),
            },
            Row {
                action: "MOUSE_DOWN",
                expected: "pyautogui.mouseDown(button='left')",
                call: |c| c.mouse_down(MouseButton::Left).unwrap(),
            },
            Row {
                action: "MOUSE_UP",
                expected: "pyautogui.mouseUp(button='left')",
                call: |c| c.mouse_up(MouseButton::Left).unwrap(),
            },
            Row {
                action: "RIGHT_CLICK",
                expected: "pyautogui.rightClick(x=120, y=240)",
                call: |c| c.right_click(120, 240).unwrap(),
            },
            Row {
                action: "DOUBLE_CLICK",
                expected: "pyautogui.doubleClick(x=120, y=240)",
                call: |c| c.double_click(120, 240).unwrap(),
            },
            Row {
                action: "DRAG_TO",
                expected:
                    "pyautogui.dragTo(120, 240, duration=1.0, button='left', mouseDownUp=True)",
                call: |c| c.drag_to(120, 240, true).unwrap(),
            },
            Row {
                action: "SCROLL",
                expected: "pyautogui.hscroll(30)\npyautogui.vscroll(-40)",
                call: |c| c.scroll(30, -40).unwrap(),
            },
            Row {
                action: "TYPING",
                expected: "pyautogui.typewrite('hi')",
                call: |c| c.typing("hi").unwrap(),
            },
            Row {
                action: "PRESS",
                expected: "pyautogui.press('enter')",
                call: |c| c.press("enter").unwrap(),
            },
            Row {
                action: "KEY_DOWN",
                expected: "pyautogui.keyDown('shift')",
                call: |c| c.key_down("shift").unwrap(),
            },
            Row {
                action: "KEY_UP",
                expected: "pyautogui.keyUp('shift')",
                call: |c| c.key_up("shift").unwrap(),
            },
            Row {
                action: "HOTKEY",
                expected: "pyautogui.hotkey('ctrl', 'c')",
                call: |c| c.hotkey(&["ctrl".to_string(), "c".to_string()]).unwrap(),
            },
        ];

        assert_eq!(rows.len(), 13, "the action set is 13, not more");
        for row in rows {
            let (c, scripts) = control();
            (row.call)(&c);
            let emitted = only_script(&scripts);
            assert_eq!(emitted, row.expected, "action {} drifted", row.action);
        }
    }

    #[test]
    fn all_three_buttons_reach_pyautogui() {
        for (button, name) in [
            (MouseButton::Left, "left"),
            (MouseButton::Middle, "middle"),
            (MouseButton::Right, "right"),
        ] {
            let (c, s) = control();
            c.mouse_down(button).unwrap();
            assert_eq!(
                only_script(&s),
                format!("pyautogui.mouseDown(button='{name}')")
            );

            let (c, s) = control();
            c.mouse_up(button).unwrap();
            assert_eq!(
                only_script(&s),
                format!("pyautogui.mouseUp(button='{name}')")
            );

            let (c, s) = control();
            c.click(button, Some(3), Some(4), 1).unwrap();
            assert_eq!(
                only_script(&s),
                format!("pyautogui.click(button='{name}', x=3, y=4)")
            );
        }
    }

    #[test]
    fn click_forwards_click_counts_above_one() {
        let (c, s) = control();
        c.click(MouseButton::Middle, Some(3), Some(4), 2).unwrap();
        assert_eq!(
            only_script(&s),
            "pyautogui.click(button='middle', x=3, y=4, clicks=2)"
        );
    }
}
