//! `ComputerControl` 的容器后端：驱动沙箱里的 X 桌面（desktop 档位）。
//!
//! 宿主侧不碰任何 GUI API——所有动作都翻译成容器内的 `xdotool` 调用，
//! 截图用 ImageMagick 的 `import`。这样"agent 在隔离环境里点鼠标"和
//! "在本机点鼠标"走的是同一套 L1 接口，上层不用分叉。
//!
//! 坐标语义与 [`ComputerControl`] 一致：逻辑像素，和截图同一像素空间。
//! 这里 `xdotool getdisplaygeometry` 与 `import -window root` 都取自同一个
//! X screen，天然对齐。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use super::super::input::actions::{
    ActionBackend, ActionExecutor, ActionResult, KeyPhase, MouseButton,
};
use super::super::input::mouse_move::{
    plan_move_with_profile, MouseMoveProfile, MouseMoveSchedule,
};
use super::ComputerControl;
use crate::agents::computer::tools::args_util::effective_human_like_default;
use crate::env::{Environment, ExecOptions};

/// 通过执行环境自己的 `exec` 驱动那块桌面的控制后端。
///
/// 不绑定 Docker：任何 `capabilities().desktop == true` 的环境（本地容器、
/// 将来的远程沙箱）都走这里；环境差异只在 `exec` 的实现里。
///
/// 鼠标动作与宿主走同一套 [`ActionExecutor`]（拟人轨迹、点击节拍、拖拽
/// `pre_jitter`），底层由 [`SandboxActionBackend`] 把整条移动轨迹拼成一条
/// 容器内的 `xdotool mousemove … sleep …` 命令一次提交。键盘/剪贴板仍走容器
/// 自己的 `xdotool` / `xclip`。
pub struct SandboxControl {
    env: Arc<dyn Environment>,
    display: String,
    executor: Arc<Mutex<ActionExecutor>>,
    human_like: bool,
}

/// 桌面档位每条 `exec` 的兜底超时。
///
/// `xdotool` / `import` / `xclip` 正常都是几十毫秒级；60s 只在明显异常时触发
/// （后台守护进程握着管道、X 无响应）。触发时按错误上报，不静默当成成功。
const DESKTOP_OP_TIMEOUT: Duration = Duration::from_secs(60);

/// 容器（执行环境自带）桌面的虚拟屏编号。
///
/// 只有一块屏，编号是采集侧写死的；`[CUR_SCREEN]` 前导、`use_screen` 都按它
/// 比对，所以只能有一个定义处。
pub const CONTAINER_DISPLAY_ID: &str = "container:desktop";

/// 键盘动作遇到「没有窗口持有焦点」时的报错文案。
///
/// X 把按键发给当前聚焦窗口；没有焦点时按键被**静默丢弃**（退出码还是 0），
/// 所以必须报错并给出下一步，而不是替调用方挑一个窗口。
const NO_FOCUS_HINT: &str =
    "当前没有窗口持有键盘焦点，X 会把按键静默丢弃。请先用鼠标点击目标窗口，或用 launch_app 打开应用后再重试。";

/// 解析 `xdotool getactivewindow` 打印的窗口 id（十进制；`0x` 前缀也认）。
fn parse_window_id(raw: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(raw);
    let token = text.split_whitespace().next()?;
    match token.strip_prefix("0x").or_else(|| token.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => token.parse().ok(),
    }
}

/// 从 `xwininfo -root` 的 `Window id: 0x1e5 (the root window)` 里取根窗口 id。
fn parse_root_window_id(raw: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(raw);
    let rest = text.split("Window id:").nth(1)?;
    let token = rest.split_whitespace().next()?;
    let hex = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))?;
    u64::from_str_radix(hex, 16).ok()
}

/// 跑一条容器内命令，非零退出码转成错误（带上 stderr）。
///
/// `retryable` 决定数据面自愈能不能在「请求没送达」时重放这次调用。桌面**写**
/// 操作必须传 `false`：连接级失败本来没执行过，重放没有副作用问题；但重建后
/// 桌面是**新的**，把点击重放到空白桌面等于对着空气乱点——用户看到的是「点了
/// 没反应」，比直接报错更难查。读操作（截图 / 取几何 / 取焦点窗口）照常可重试。
fn sandbox_run_with(env: &dyn Environment, argv: &[&str], retryable: bool) -> Result<Vec<u8>> {
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let mut opts = ExecOptions::new().with_timeout(DESKTOP_OP_TIMEOUT);
    if !retryable {
        opts = opts.without_retry();
    }
    let out = env.exec(&argv, opts)?;
    if out.timed_out {
        bail!(
            "容器内命令超时（{:?}，多半是后台进程握着管道或 X 无响应）：{}",
            DESKTOP_OP_TIMEOUT,
            argv.join(" ")
        );
    }
    if out.status != 0 {
        bail!(
            "容器内命令失败（{}）: {}",
            argv.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// 读操作：允许自愈重试。
fn sandbox_run(env: &dyn Environment, argv: &[&str]) -> Result<Vec<u8>> {
    sandbox_run_with(env, argv, true)
}

/// 写操作：禁止自愈重试（重建后桌面是新的）。
fn sandbox_run_write(env: &dyn Environment, argv: &[&str]) -> Result<Vec<u8>> {
    sandbox_run_with(env, argv, false)
}

fn sandbox_run_ok_write(env: &dyn Environment, argv: &[&str]) -> Result<()> {
    sandbox_run_write(env, argv).map(|_| ())
}

/// 读容器桌面的指针位置（`xdotool getmouselocation --shell`）。
fn sandbox_read_cursor_position(env: &dyn Environment) -> Result<(i32, i32)> {
    let out = sandbox_run(env, &["xdotool", "getmouselocation", "--shell"])?;
    let text = String::from_utf8_lossy(&out);
    let mut x = None;
    let mut y = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("X=") {
            x = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("Y=") {
            y = v.trim().parse().ok();
        }
    }
    match (x, y) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => bail!("getmouselocation 输出无法解析: {text}"),
    }
}

fn button_number(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "1",
        MouseButton::Right => "3",
        MouseButton::Middle => "2",
    }
}

/// `ActionBackend` 的容器实现：把 [`ActionExecutor`] 的鼠标原语翻成 `xdotool`。
///
/// 轨迹（Bézier / 直线 / 抖动）和节拍全部由 [`ActionExecutor`] 与
/// [`super::super::input::mouse_move`] 决定，这里只负责把整条时间表翻成一条
/// `xdotool mousemove … sleep …` 命令（一次 exec，省掉逐点往返）。
/// 键盘不走这里——[`SandboxControl`] 自己直接驱动 `xdotool`（焦点校验、剪贴板
/// 粘贴非 ASCII）。
struct SandboxActionBackend {
    env: Arc<dyn Environment>,
}

/// 把一条移动时间表拼成单条 `xdotool` 链式命令：
/// `xdotool [sleep pre] mousemove x y sleep dt mousemove … [sleep post]`。
///
/// `xdotool` 按顺序执行链上的子命令，`sleep` 支持小数秒；整条轨迹只走一次
/// `env.exec`，不再按 waypoint 往返。
fn build_xdotool_move_argv(schedule: &MouseMoveSchedule) -> Vec<String> {
    fn push_sleep(argv: &mut Vec<String>, secs: f64) {
        if secs > 0.0 {
            argv.push("sleep".to_string());
            argv.push(format!("{secs:.6}"));
        }
    }

    let mut argv = vec!["xdotool".to_string()];
    push_sleep(&mut argv, schedule.pre_delay_secs);
    for step in &schedule.steps {
        argv.push("mousemove".to_string());
        argv.push(step.x.to_string());
        argv.push(step.y.to_string());
        push_sleep(&mut argv, step.delay_after_secs);
    }
    push_sleep(&mut argv, schedule.drag_release_pause_secs);
    argv
}

impl SandboxActionBackend {
    fn click_button(&self, button: MouseButton) -> Result<ActionResult> {
        sandbox_run_ok_write(
            self.env.as_ref(),
            &["xdotool", "click", button_number(button)],
        )?;
        Ok(ActionResult::success("click"))
    }

    fn wheel_clicks(&self, button: &str, notches: i32) -> Result<ActionResult> {
        for _ in 0..notches.unsigned_abs() {
            sandbox_run_ok_write(self.env.as_ref(), &["xdotool", "click", button])?;
        }
        Ok(ActionResult::success(format!("scrolled {notches} notches")))
    }
}

impl ActionBackend for SandboxActionBackend {
    fn click(&self) -> Result<ActionResult> {
        self.click_button(MouseButton::Left)
    }

    fn double_click(&self) -> Result<ActionResult> {
        sandbox_run_ok_write(
            self.env.as_ref(),
            &["xdotool", "click", "--repeat", "2", "1"],
        )?;
        Ok(ActionResult::success("double-click"))
    }

    fn right_click(&self) -> Result<ActionResult> {
        self.click_button(MouseButton::Right)
    }

    fn move_to_with_profile(
        &self,
        x: i32,
        y: i32,
        profile: MouseMoveProfile,
    ) -> Result<ActionResult> {
        let from = self.get_position()?;
        let target = (x, y);
        let mut rng = rand::thread_rng();
        let Some((plan, schedule)) = plan_move_with_profile(from, target, profile, &mut rng)
        else {
            return Ok(ActionResult::success(format!(
                "Move skipped (already at ({}, {}))",
                x, y
            )));
        };
        let argv = build_xdotool_move_argv(&schedule);
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        sandbox_run_ok_write(self.env.as_ref(), &argv_refs)?;
        let total_secs: f64 = plan.timing.step_intervals_secs.iter().sum();
        Ok(ActionResult::success(format!(
            "Moved to ({}, {}) with {} points over {:.2}s",
            x,
            y,
            plan.path.points.len(),
            total_secs
        )))
    }

    /// X11 滚轮：4/5 上下，6/7 左右。正数 = 上/右（与 pyautogui 一致）。
    fn scroll(&self, lines: i32) -> Result<ActionResult> {
        let button = if lines >= 0 { "4" } else { "5" };
        self.wheel_clicks(button, lines)
    }

    fn scroll_horizontal(&self, lines: i32) -> Result<ActionResult> {
        let button = if lines >= 0 { "7" } else { "6" };
        self.wheel_clicks(button, lines)
    }

    /// 容器键盘由 [`SandboxControl`] 直接驱动（焦点校验 / 剪贴板粘贴），不经
    /// `ActionExecutor`；调用到说明走错路径，报错而不是静默丢弃。
    fn type_text(&self, _text: &str) -> Result<ActionResult> {
        bail!("容器键盘不走 ActionBackend（由 SandboxControl 直接驱动 xdotool）")
    }

    fn hotkey(&self, _keys: &[&str]) -> Result<ActionResult> {
        bail!("容器键盘不走 ActionBackend（由 SandboxControl 直接驱动 xdotool）")
    }

    fn get_position(&self) -> Result<(i32, i32)> {
        sandbox_read_cursor_position(self.env.as_ref())
    }

    fn key_phase(&self, _name: &str, _phase: KeyPhase) -> Result<ActionResult> {
        bail!("容器键盘不走 ActionBackend（由 SandboxControl 直接驱动 xdotool）")
    }

    fn mouse_phase(&self, button: MouseButton, phase: KeyPhase) -> Result<ActionResult> {
        let verb = match phase {
            KeyPhase::Press => "mousedown",
            KeyPhase::Release => "mouseup",
        };
        sandbox_run_ok_write(
            self.env.as_ref(),
            &["xdotool", verb, button_number(button)],
        )?;
        Ok(ActionResult::success(format!("{verb} {}", button.as_str())))
    }
}

impl SandboxControl {
    pub fn new(env: Arc<dyn Environment>) -> Self {
        Self::with_human_like(env, effective_human_like_default())
    }

    /// 指定 `human_like` 的构造入口（与宿主 `LocalControl::new(executor, human_like)`
    /// 同义；生产由 [`Self::new`] 从设置读取）。
    pub fn with_human_like(env: Arc<dyn Environment>, human_like: bool) -> Self {
        let backend = SandboxActionBackend { env: env.clone() };
        Self {
            env,
            display: ":99".to_string(),
            executor: Arc::new(Mutex::new(ActionExecutor::new(Box::new(backend)))),
            human_like,
        }
    }

    fn exec(&self) -> std::sync::MutexGuard<'_, ActionExecutor> {
        self.executor.lock().unwrap()
    }

    fn run_with(&self, argv: &[&str], retryable: bool) -> Result<Vec<u8>> {
        sandbox_run_with(self.env.as_ref(), argv, retryable)
    }

    /// 读操作：允许自愈重试。
    fn run(&self, argv: &[&str]) -> Result<Vec<u8>> {
        self.run_with(argv, true)
    }

    /// 写操作：禁止自愈重试（重建后桌面是新的）。
    fn run_write(&self, argv: &[&str]) -> Result<Vec<u8>> {
        self.run_with(argv, false)
    }

    fn run_ok_write(&self, argv: &[&str]) -> Result<()> {
        self.run_write(argv).map(|_| ())
    }

    /// 确保有一个**客户端窗口**持有键盘焦点；没有就报错，不替调用方挑窗口。
    ///
    /// X 把按键发给「当前聚焦窗口」。容器里 openbox 会把焦点给新起来的窗口，
    /// 所以「没有焦点窗口」只可能是异常状态（窗口管理器没起、桌面上一个窗口都没有）。
    ///
    /// 这里**不做**自动选窗口的回落：旧实现用 `search --onlyvisible --name ".*"`
    /// 挑第一个窗口去 `windowactivate`，挑中的往往是根窗口——按键照样被丢弃，
    /// 模型却以为打进了目标。宁可报错，让它先点一下目标窗口。
    fn ensure_focus(&self) -> Result<()> {
        // 已有焦点：不打扰用户/agent 当前操作的那个窗口。
        let active = match self.run(&["xdotool", "getactivewindow"]) {
            Ok(out) => parse_window_id(&out).filter(|id| *id != 0),
            // 没有窗口管理器 / 桌面上没有客户端窗口时，这条命令直接失败。
            Err(err) => bail!("{NO_FOCUS_HINT}（xdotool getactivewindow 失败：{err}）"),
        };
        let Some(active) = active else {
            bail!("{NO_FOCUS_HINT}（活动窗口 id 为 0，不是能接收键盘的客户端窗口）");
        };
        // `getactivewindow` 在没有焦点时可能报出根窗口（而不是失败）：根窗口
        // 不接收键盘事件，同样按「没有焦点」处理。
        if self.root_window_id() == Some(active) {
            bail!("活动窗口是根窗口 {active}，它不接收键盘事件，按键会被丢弃。{NO_FOCUS_HINT}");
        }
        Ok(())
    }

    /// 根窗口 id。
    ///
    /// 取不到（镜像里缺 `xwininfo`）返回 `None`：此时只剩「id 为 0」的判定，
    /// 不因为一个观察类命令缺失就把正常打字拦住。
    fn root_window_id(&self) -> Option<u64> {
        self.run(&["xwininfo", "-root"])
            .ok()
            .and_then(|out| parse_root_window_id(&out))
    }

    /// 键名 → X keysym。对齐 `enigo::parse_key_name` 的命名。
    fn keysym(key: &str) -> Result<String> {
        let lower = key.to_lowercase();
        let mapped = match lower.as_str() {
            "command" | "cmd" | "control" | "ctrl" => "ctrl",
            "meta" | "win" | "windows" | "super" | "lwin" | "rwin" => "super",
            "alt" | "option" | "opt" => "alt",
            "shift" => "shift",
            "return" | "enter" => "Return",
            "tab" => "Tab",
            "space" => "space",
            "escape" | "esc" => "Escape",
            "backspace" => "BackSpace",
            "delete" => "Delete",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "home" => "Home",
            "end" => "End",
            "pageup" => "Prior",
            "pagedown" => "Next",
            other if other.len() == 1 => return Ok(other.to_string()),
            other => bail!("容器桌面不认识的键名: {other}"),
        };
        Ok(mapped.to_string())
    }
}

impl ComputerControl for SandboxControl {
    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.exec().move_to(x, y, self.human_like)?;
        Ok(())
    }

    fn click(
        &self,
        button: MouseButton,
        x: Option<i32>,
        y: Option<i32>,
        clicks: u32,
    ) -> Result<()> {
        let exec = self.exec();
        match (x, y) {
            (Some(x), Some(y)) => {
                exec.click_button_at(button, x, y, clicks, self.human_like)?;
            }
            (None, None) => {
                exec.click_button_here(button, clicks)?;
            }
            _ => return Err(anyhow!("click needs both x and y, or neither")),
        }
        Ok(())
    }

    fn mouse_down(&self, button: MouseButton) -> Result<()> {
        self.exec().mouse_phase(button, KeyPhase::Press)?;
        Ok(())
    }

    fn mouse_up(&self, button: MouseButton) -> Result<()> {
        self.exec().mouse_phase(button, KeyPhase::Release)?;
        Ok(())
    }

    fn release_stranded_input(&self) -> Result<()> {
        // 释放所有鼠标键 + 常见修饰键。失败不致命（可能本来就没按住）。
        let _ = self.run_ok_write(&["xdotool", "mouseup", "1"]);
        let _ = self.run_ok_write(&["xdotool", "mouseup", "2"]);
        let _ = self.run_ok_write(&["xdotool", "mouseup", "3"]);
        for key in ["ctrl", "alt", "shift", "super"] {
            let _ = self.run_ok_write(&["xdotool", "keyup", key]);
        }
        Ok(())
    }

    fn right_click(&self, x: i32, y: i32) -> Result<()> {
        self.exec().right_click_at(x, y, self.human_like)?;
        Ok(())
    }

    fn double_click(&self, x: i32, y: i32) -> Result<()> {
        self.exec().double_click_at(x, y, self.human_like)?;
        Ok(())
    }

    fn drag_to(&self, x: i32, y: i32, pre_jitter: bool) -> Result<()> {
        self.exec()
            .drag_left_from_current_to(x, y, self.human_like, pre_jitter)?;
        Ok(())
    }

    fn scroll(&self, dx: i32, dy: i32) -> Result<()> {
        self.exec().scroll_at_current_notches(dx, dy)?;
        Ok(())
    }

    fn typing(&self, text: &str) -> Result<()> {
        self.ensure_focus()?;
        // `xdotool type` 只能敲当前 keymap 里存在的键：中文、emoji 会被**静默丢弃**
        // （实测 "腾讯财报0700" 只进去 "0700"，退出码还是 0）。非 ASCII 改走
        // 剪贴板粘贴——和 input_at 用的是同一套原语。
        if !text.is_ascii() {
            let previous = self.get_clipboard_text().ok().flatten();
            self.set_clipboard_text(text)?;
            self.run_ok_write(&["xdotool", "key", "--clearmodifiers", "ctrl+v"])?;
            if let Some(prev) = previous {
                // 给目标应用一点时间读完剪贴板，否则粘出来的是恢复后的旧内容。
                std::thread::sleep(std::time::Duration::from_millis(80));
                let _ = self.set_clipboard_text(&prev);
            }
            return Ok(());
        }
        // `--clearmodifiers` 防止上一个动作残留的修饰键污染输入。
        self.run_ok_write(&[
            "xdotool",
            "type",
            "--clearmodifiers",
            "--delay",
            "12",
            "--",
            text,
        ])
    }

    fn press(&self, key: &str) -> Result<()> {
        self.ensure_focus()?;
        let keysym = Self::keysym(key)?;
        self.run_ok_write(&["xdotool", "key", "--clearmodifiers", &keysym])
    }

    fn key_down(&self, key: &str) -> Result<()> {
        self.ensure_focus()?;
        let keysym = Self::keysym(key)?;
        self.run_ok_write(&["xdotool", "keydown", &keysym])
    }

    fn key_up(&self, key: &str) -> Result<()> {
        self.ensure_focus()?;
        let keysym = Self::keysym(key)?;
        self.run_ok_write(&["xdotool", "keyup", &keysym])
    }

    fn hotkey(&self, keys: &[String]) -> Result<()> {
        self.ensure_focus()?;
        if keys.is_empty() {
            bail!("hotkey 需要至少一个键");
        }
        let mut combo = Vec::new();
        for key in keys {
            combo.push(Self::keysym(key)?);
        }
        let joined = combo.join("+");
        self.run_ok_write(&["xdotool", "key", "--clearmodifiers", &joined])
    }

    fn wait(&self, ms: u64) -> Result<()> {
        std::thread::sleep(Duration::from_millis(ms));
        Ok(())
    }

    fn screenshot(&self) -> Result<Vec<u8>> {
        // `import -window root png:-` 把整屏 PNG 写到 stdout。
        let png = self
            .env
            .exec(
                &[
                    "import".into(),
                    "-display".into(),
                    self.display.clone(),
                    "-window".into(),
                    "root".into(),
                    "png:-".into(),
                ],
                ExecOptions {
                    max_output_bytes: Some(64 * 1024 * 1024),
                    timeout: Some(DESKTOP_OP_TIMEOUT),
                    ..ExecOptions::new()
                },
            )
            .context("容器截图失败（ImageMagick import）")?;
        if png.timed_out {
            bail!(
                "容器截图超时（{:?}）：ImageMagick import 没返回",
                DESKTOP_OP_TIMEOUT
            );
        }
        if png.status != 0 {
            bail!(
                "容器截图失败: {}",
                String::from_utf8_lossy(&png.stderr).trim()
            );
        }
        let image = image::load_from_memory(&png.stdout).context("截图不是合法 PNG")?;
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82);
        encoder
            .encode_image(&image)
            .map_err(|e| anyhow!("截图转 JPEG 失败: {e}"))?;
        Ok(jpeg)
    }

    fn screen_size(&self) -> Result<(u32, u32)> {
        let out = self.run(&["xdotool", "getdisplaygeometry"])?;
        let text = String::from_utf8_lossy(&out);
        let mut parts = text.split_whitespace();
        let w: u32 = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| anyhow!("getdisplaygeometry 输出无法解析: {text}"))?;
        let h: u32 = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| anyhow!("getdisplaygeometry 输出无法解析: {text}"))?;
        Ok((w, h))
    }

    fn set_clipboard_text(&self, text: &str) -> Result<()> {
        // 只有一份实现：`env::clipboard` 那条脚本会把 xclip 守护进程的 stdout/stderr
        // 重定向到 /dev/null，exec 不会等管道 EOF。直接 exec `xclip -i` 会让工具
        // 一直等那个常驻进程（真机 389s），别在这里重写一份。
        crate::env::clipboard::write_clipboard(self.env.as_ref(), text)
            .context("写容器剪贴板失败（xclip）")
    }

    fn get_clipboard_text(&self) -> Result<Option<String>> {
        crate::env::clipboard::read_clipboard_optional(self.env.as_ref())
            .context("读容器剪贴板失败（xclip）")
    }

    fn cursor_position(&self) -> Result<(i32, i32)> {
        sandbox_read_cursor_position(self.env.as_ref())
    }

    /// 容器桌面只有一块虚拟屏：编号固定，尺寸取自 X screen 本身。
    ///
    /// 绝不能去枚举宿主显示器 —— 列出来的是 Mac 的屏，模型会照着一个不存在的
    /// 编号要求换屏，下一帧还是容器桌面。
    fn monitors(&self) -> Result<Vec<crate::models::ComputerMonitor>> {
        let (width, height) = self.screen_size()?;
        Ok(vec![crate::models::ComputerMonitor {
            id: CONTAINER_DISPLAY_ID.to_string(),
            left: 0,
            top: 0,
            width: width.max(1) as i32,
            height: height.max(1) as i32,
            is_primary: true,
            work_area: None,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::computer::tools::test_env::ContainerTestEnv;
    use crate::env::LocalEnv;

    #[test]
    fn key_names_map_to_x_keysyms() {
        assert_eq!(SandboxControl::keysym("ctrl").unwrap(), "ctrl");
        assert_eq!(SandboxControl::keysym("Enter").unwrap(), "Return");
        assert_eq!(SandboxControl::keysym("esc").unwrap(), "Escape");
        assert_eq!(SandboxControl::keysym("a").unwrap(), "a");
        assert!(SandboxControl::keysym("nosuchkey").is_err());
    }

    fn container_control() -> SandboxControl {
        let env: Arc<dyn Environment> =
            Arc::new(crate::agents::computer::tools::test_env::ContainerTestEnv::new());
        SandboxControl::new(env)
    }

    /// 容器后端只报一块虚拟屏：编号固定，尺寸来自容器自己的 X screen。
    ///
    /// 这是 `[CUR_SCREEN]` 前导的显示器清单来源 —— 它要是去枚举宿主，模型看到
    /// 的就是 Mac 的屏号。
    #[test]
    fn monitors_report_the_single_container_display() {
        let control = container_control();
        let monitors = control.monitors().expect("容器显示器列表");
        assert_eq!(monitors.len(), 1, "容器只有一块虚拟屏");
        assert_eq!(monitors[0].id, CONTAINER_DISPLAY_ID);
        assert_eq!(
            (monitors[0].width, monitors[0].height),
            (1280, 800),
            "尺寸必须来自容器的 getdisplaygeometry"
        );
        assert!(monitors[0].is_primary);
        assert_eq!((monitors[0].left, monitors[0].top), (0, 0));
    }

    /// 容器光标来自容器内的 `xdotool getmouselocation`，不是宿主光标。
    /// verify 帧上的十字标记就画在这里。
    #[test]
    fn cursor_position_reads_the_container_pointer() {
        let control = container_control();
        assert_eq!(control.cursor_position().unwrap(), (412, 233));
    }

    /// 装一个**会 fork 守护进程**的假 `xclip`，复刻真 xclip 0.13 的行为：
    /// 读完 stdin 立刻 fork 一个常驻进程（selection owner）并继承 stdout/stderr，
    /// 父进程马上退出。exec 若等管道 EOF 就会被它拖住。
    fn fake_xclip_with_daemon(dir: &std::path::Path) -> std::path::PathBuf {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("xclip");
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(
            file,
            "#!/bin/sh\ncat > \"{stdin}\"\nprintf '%s\\n' \"$@\" > \"{argv}\"\n(sleep 20) &\nexit 0",
            stdin = dir.join("stdin.txt").display(),
            argv = dir.join("argv.txt").display(),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// 容器后端写剪贴板必须**立即返回**，不能等 xclip 守护进程的管道 EOF。
    ///
    /// 回归用例：旧实现直接 exec `xclip -i`，守护进程握着管道，工具一直等到
    /// 超时（真机 389s）。用线程 + `recv_timeout` 兜住：卡死时测试失败，
    /// 而不是把测试进程挂住。
    #[test]
    fn clipboard_write_returns_without_waiting_for_the_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_xclip_with_daemon(dir.path());
        let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(dir.path()));
        let control = SandboxControl::new(env);
        let text = "协和医院报销; $(id)";

        let _lock = crate::test_support::path_env_lock();
        let original = std::env::var("PATH").unwrap_or_default();
        std::env::set_var(
            "PATH",
            format!("{}:/bin:/usr/bin:/usr/local/bin", bin.display()),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(control.set_clipboard_text(text));
        });
        let outcome = rx.recv_timeout(Duration::from_secs(10));
        std::env::set_var("PATH", original);

        outcome
            .expect("写剪贴板必须立即返回，不能等 xclip 守护进程")
            .expect("写入应成功");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("stdin.txt")).unwrap(),
            text,
            "文本必须原样走 stdin"
        );
    }

    /// 写一个可执行的假命令（`#!/bin/sh` + 给定脚本体）。
    fn write_fake_script(path: &std::path::Path, body: &str) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// 在「只有假 `xdotool` / `xwininfo`」的 PATH 下跑一次 `ensure_focus`。
    ///
    /// `active` 是假 `xdotool` 的脚本体（成功时打印 id，失败时 `exit 1`），
    /// `root_id` 是假 `xwininfo -root` 报出的根窗口 id。
    /// PATH 是进程全局的：拿 `path_env_lock` 串行化，退出时（含断言 panic）恢复。
    fn ensure_focus_with_fake_x(active: &str, root_id: u64) -> Result<()> {
        struct RestorePath(String);
        impl Drop for RestorePath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }

        let _lock = crate::test_support::path_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_fake_script(&bin.join("xdotool"), active);
        write_fake_script(
            &bin.join("xwininfo"),
            &format!(
                "printf '%s\\n' 'xwininfo: Window id: 0x{root_id:x} (the root window) (has no name)'"
            ),
        );

        let _restore = RestorePath(std::env::var("PATH").unwrap_or_default());
        std::env::set_var(
            "PATH",
            format!("{}:/bin:/usr/bin:/usr/local/bin", bin.display()),
        );
        let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(dir.path()));
        SandboxControl::new(env).ensure_focus()
    }

    /// 有客户端窗口持有焦点：不打扰它，直接放行。
    #[test]
    fn ensure_focus_accepts_a_focused_client_window() {
        ensure_focus_with_fake_x("printf '23068706\\n'", 0x21f)
            .expect("有焦点窗口时键盘动作应放行");
    }

    /// `getactivewindow` 失败（没有窗口管理器 / 空桌面）= 没有焦点：必须报错，
    /// 而且要告诉调用方下一步怎么做。
    #[test]
    fn ensure_focus_fails_when_no_window_holds_focus() {
        let err = ensure_focus_with_fake_x(
            "echo 'Your windowmanager claims not to support _NET_ACTIVE_WINDOW, so I cannot determine the active window.' >&2\nexit 1",
            0x21f,
        )
        .expect_err("没有焦点窗口时必须报错");
        let msg = format!("{err:#}");
        assert!(msg.contains("焦点"), "错误文案要说清没有窗口持有焦点：{msg}");
        assert!(msg.contains("点击"), "错误文案要给出下一步：{msg}");
    }

    /// `getactivewindow` 返回 0 = 没有真正的客户端窗口持有焦点：同样报错。
    #[test]
    fn ensure_focus_rejects_window_id_zero() {
        let err = ensure_focus_with_fake_x("printf '0\\n'", 0x21f).expect_err("id 为 0 必须报错");
        assert!(format!("{err:#}").contains("焦点"), "错误文案要说清没有焦点：{err:#}");
    }

    /// 活动窗口就是根窗口（旧实现会挑中它）：不接收键盘事件，必须报错。
    #[test]
    fn ensure_focus_rejects_the_root_window() {
        let err = ensure_focus_with_fake_x("printf '543\\n'", 543).expect_err("根窗口必须报错");
        let msg = format!("{err:#}");
        assert!(msg.contains("根窗口"), "错误文案要点明根窗口：{msg}");
        assert!(msg.contains("焦点"), "错误文案要说清没有焦点：{msg}");
    }

    /// 窗口 id 的两种打印格式：`xdotool` 十进制、`xwininfo` 十六进制带前缀。
    #[test]
    fn window_ids_parse_from_both_tools() {
        assert_eq!(parse_window_id(b"23068706\n"), Some(23068706));
        assert_eq!(parse_window_id(b"0x21f\n"), Some(0x21f));
        assert_eq!(parse_window_id(b""), None);
        assert_eq!(parse_window_id(b"not-an-id\n"), None);
        assert_eq!(
            parse_root_window_id(b"xwininfo: Window id: 0x21f (the root window) (has no name)\n"),
            Some(0x21f)
        );
        assert_eq!(parse_root_window_id(b""), None);
    }

    /// 从一条 `xdotool` 链式命令里解析出所有 `mousemove x y` 点。
    fn xdotool_moves(argv: &[String]) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < argv.len() {
            if argv[i] == "mousemove" && i + 2 < argv.len() {
                out.push((argv[i + 1].parse().unwrap(), argv[i + 2].parse().unwrap()));
                i += 3;
            } else {
                i += 1;
            }
        }
        out
    }

    /// 容器里的拟人移动复用宿主的轨迹规划：整条轨迹（逐点 waypoint，不是一步
    /// 跳到终点）合并成**一次** `xdotool` 链式命令提交；`pre_jitter` 开关正好
    /// 多出/少掉 `pre_jitter_steps` 个预抖动点。
    #[test]
    fn sandbox_backend_uses_the_shared_human_like_planner() {
        fn instant(profile: MouseMoveProfile) -> MouseMoveProfile {
            let mut p = profile;
            p.timing.use_random_total_duration = false;
            p.timing.total_duration_secs = 0.0;
            p.exec.pre_delay_secs = 0.0;
            p.exec.drag_release_pause_secs = 0.0;
            p.exec.pre_jitter_sleep_min_secs = 0.0;
            p.exec.pre_jitter_sleep_max_secs = 0.0;
            p
        }

        let moves = |pre_jitter: bool| {
            let env = Arc::new(ContainerTestEnv::new());
            let calls = env.calls();
            let backend = SandboxActionBackend { env };
            let mut profile = instant(MouseMoveProfile::human_like());
            profile.exec.pre_jitter = pre_jitter;
            backend.move_to_with_profile(700, 500, profile).unwrap();
            let recorded = calls.lock().unwrap().clone();
            let move_calls: Vec<&Vec<String>> = recorded
                .iter()
                .filter(|argv| argv.iter().any(|arg| arg == "mousemove"))
                .collect();
            assert_eq!(
                move_calls.len(),
                1,
                "整条轨迹必须合并成一次 exec，不能逐点发：{recorded:?}"
            );
            assert!(
                !move_calls[0].iter().any(|arg| arg == "sleep"),
                "instant profile 不该带 sleep：{move_calls:?}"
            );
            xdotool_moves(move_calls[0])
        };

        let plain = moves(false);
        let jittered = moves(true);
        assert!(
            plain.len() > 3,
            "必须逐点移动而不是一步跳到终点：{plain:?}"
        );
        assert_eq!(plain.last(), Some(&(700, 500)));
        assert_eq!(jittered.last(), Some(&(700, 500)));
        assert_eq!(
            jittered.len(),
            plain.len() + MouseMoveProfile::human_like().exec.pre_jitter_steps as usize,
            "pre_jitter 开启应多出预抖动点"
        );
    }

    /// 有耗时的移动把每个 waypoint 后的等待写成同一条 xdotool 命令里的
    /// `sleep <secs>`，总时长与原规划一致（不在宿主逐点 sleep）。
    #[test]
    fn sandbox_move_batches_waypoint_sleeps_into_one_command() {
        let env = Arc::new(ContainerTestEnv::new());
        let calls = env.calls();
        let backend = SandboxActionBackend { env };
        let mut profile = MouseMoveProfile::standard();
        profile.timing.use_random_total_duration = false;
        profile.timing.total_duration_secs = 0.3;
        profile.exec.pre_delay_secs = 0.05;
        profile.exec.drag_release_pause_secs = 0.02;
        backend.move_to_with_profile(700, 500, profile).unwrap();

        let recorded = calls.lock().unwrap().clone();
        let move_calls: Vec<&Vec<String>> = recorded
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "mousemove"))
            .collect();
        assert_eq!(move_calls.len(), 1, "整条轨迹必须一次提交：{recorded:?}");
        let argv = move_calls[0];
        let moves = xdotool_moves(argv);
        assert_eq!(moves.len(), 11, "10 个直线点 + 终点：{moves:?}");
        assert_eq!(moves.last(), Some(&(700, 500)));
        let sleeps: Vec<f64> = argv
            .windows(2)
            .filter(|pair| pair[0] == "sleep")
            .map(|pair| pair[1].parse::<f64>().unwrap())
            .collect();
        // pre 0.05 + 10 个点间隔（合计 0.3）+ post 0.02
        assert_eq!(sleeps.len(), 12, "sleep 数不对：{argv:?}");
        assert!((sleeps[0] - 0.05).abs() < 1e-5);
        let total: f64 = sleeps.iter().sum();
        assert!(
            (total - 0.37).abs() < 1e-3,
            "批内 sleep 总时长应等于规划时长：{total}"
        );
    }

    /// 容器档位的拖拽与宿主同一套 `ActionExecutor`：按下 → 拟人轨迹（复用
    /// `drag_segment` 的 human_like profile，`pre_jitter=false` 时不抖）→ 松开；
    /// 移到起点和按住拖拽各自都是**一条**批量命令。
    #[test]
    fn sandbox_drag_uses_the_shared_human_like_profile() {
        let env = Arc::new(ContainerTestEnv::new());
        let calls = env.calls();
        let control = SandboxControl::with_human_like(env, true);
        control.drag_to(700, 500, false).unwrap();

        let recorded = calls.lock().unwrap().clone();
        let down = recorded
            .iter()
            .position(|argv| argv.get(1).map(String::as_str) == Some("mousedown"))
            .expect("拖拽必须先按下左键");
        let up = recorded
            .iter()
            .position(|argv| argv.get(1).map(String::as_str) == Some("mouseup"))
            .expect("拖拽结束必须松开左键");
        assert_eq!(recorded[down], vec!["xdotool", "mousedown", "1"]);
        assert_eq!(recorded[up], vec!["xdotool", "mouseup", "1"]);

        // 测试环境的 getmouselocation 固定返回 (412,233)，所以「移到起点」
        // 会命中 skip-if-same；若发了也只能是一条批量命令，不能逐点。
        let before_down: Vec<&Vec<String>> = recorded[..down]
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "mousemove"))
            .collect();
        assert!(
            before_down.len() <= 1,
            "移到起点若发生应一次提交：{:?}",
            &recorded[..down]
        );

        let between: Vec<&Vec<String>> = recorded[down + 1..up]
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "mousemove"))
            .collect();
        assert_eq!(
            between.len(),
            1,
            "按住拖拽段应一次提交：{:?}",
            &recorded[down + 1..up]
        );
        // drag_segment(human_like=true, pre_jitter=false)：10 个贝塞尔点 + 终点
        // 修正事件，没有预抖动点（开启会再多 2 个）。
        let moves = xdotool_moves(between[0]);
        assert_eq!(
            moves.len(),
            11,
            "拖拽按住段应走完整拟人轨迹：{moves:?}"
        );
        assert_eq!(moves.last(), Some(&(700, 500)));
    }
}
