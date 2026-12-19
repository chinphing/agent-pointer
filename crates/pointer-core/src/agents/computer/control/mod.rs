//! L1 control abstraction: the OSWorld `computer_13` action set plus observation.
//!
//! [`LocalControl`] drives this host directly. A remote implementation (OSWorld
//! VM over HTTP) implements the same trait, so L2 and the tool layer never
//! branch on which backend is in use.
//!
//! # Observation contract
//!
//! `screenshot()` and `screen_size()` must describe the **same** pixel space.
//! Local capture reads physical pixels and resamples to the logical resolution,
//! so both report logical pixels. A backend that breaks this makes every
//! locator result land at a scaled offset.
//!
//! # Coordinates
//!
//! All coordinates in this trait are **logical screen pixels**, matching what
//! the model sees in the screenshot it is given.

use anyhow::Result;

use super::input::actions::MouseButton;

pub mod local;
pub mod remote;
pub mod sandbox;

pub use local::LocalControl;
pub use remote::{RemoteControl, RemoteTransport};
pub use sandbox::SandboxControl;

/// 用户可见的「宿主没有显示器」错误文案（面向最终用户，不放配置项或底层错误）。
pub const HOST_DISPLAY_UNAVAILABLE_MESSAGE: &str =
    "当前环境没有可用的显示器，无法执行桌面操作。请使用带桌面的环境，或联系管理员检查部署配置。";

fn require_host_display_with(available: bool, detail: &str, context: &str) -> Result<()> {
    if available {
        return Ok(());
    }
    log::warn!(
        "host display unavailable ({context}): {detail}; hint: container deployments should set environment.admin_tier=inherit or accounts.<uid>=desktop"
    );
    anyhow::bail!(HOST_DISPLAY_UNAVAILABLE_MESSAGE)
}

/// local 会话走宿主桌面前的准入：宿主没有可用显示器时给用户可读文案，
/// 技术原因和配置建议只写日志。
pub fn require_host_display(context: &str) -> Result<()> {
    if crate::agents::computer::vision::screen::host_display_available() {
        return Ok(());
    }
    let detail = crate::agents::computer::vision::screen::host_display_probe_error()
        .unwrap_or("unknown host display probe failure");
    require_host_display_with(false, detail, context)
}

fn control_for_conversation_with_host_display(
    fallback: &std::sync::Arc<dyn ComputerControl>,
    conversation_id: &str,
    host_display_error: Option<&str>,
) -> anyhow::Result<std::sync::Arc<dyn ComputerControl>> {
    if let Some(control) = sandbox_desktop_for(conversation_id) {
        return Ok(control);
    }
    crate::env::ensure_host_execution_allowed(conversation_id, "键鼠桌面操作")?;
    if let Some(detail) = host_display_error {
        require_host_display_with(
            false,
            detail,
            &format!("control_for_conversation conversation_id={conversation_id}"),
        )?;
    }
    Ok(fallback.clone())
}

/// 按会话挑控制后端：有桌面的执行环境走它自己的桌面，local 会话走宿主。
///
/// 这一步必须按会话解析——同一个进程里可能一个会话在沙箱里跑、
/// 另一个在宿主跑。`fallback` 是宿主后端（进程级构造的那份）。
///
/// 会话运行在 headless（没有桌面）等沙箱档位时**拒绝**，不回落宿主：
/// 否则 agent 的键鼠输入会直接落到运行 app 的那台机器上。
pub fn control_for_conversation(
    fallback: &std::sync::Arc<dyn ComputerControl>,
    conversation_id: &str,
) -> anyhow::Result<std::sync::Arc<dyn ComputerControl>> {
    let host_display_error = if crate::agents::computer::vision::screen::host_display_available() {
        None
    } else {
        Some(
            crate::agents::computer::vision::screen::host_display_probe_error()
                .unwrap_or("unknown host display probe failure"),
        )
    };
    control_for_conversation_with_host_display(fallback, conversation_id, host_display_error)
}

/// 会话的桌面如果由**执行环境自己**提供（容器、远程沙箱），返回驱动它的控制后端。
///
/// 判据是 `capabilities().desktop`，不是后端类型：envd 沙箱只要声明有桌面，
/// 这里自动接上，不需要再改一次选路。返回 `None` 表示桌面在宿主上。
pub fn sandbox_desktop_for(conversation_id: &str) -> Option<std::sync::Arc<dyn ComputerControl>> {
    Some(std::sync::Arc::new(SandboxControl::new(sandbox_env_for(
        conversation_id,
    )?)))
}

/// 桌面由执行环境提供时，返回那个环境本身。
///
/// 应用清单/启动、剪贴板这些要按环境读写（`.desktop`、X 选择区），光有控制
/// 后端不够。
pub fn sandbox_env_for(
    conversation_id: &str,
) -> Option<std::sync::Arc<dyn crate::env::Environment>> {
    let env = crate::env::session_env::env_for_conversation(conversation_id)?;
    env_provides_desktop(env.as_ref()).then_some(env)
}

/// 这次调用的桌面是不是由**执行环境自己**提供（容器 / 远程沙箱）。
///
/// local 档位是**宿主**桌面，不是"环境提供的桌面"：
/// `Capabilities::local().desktop` 表示"这台机器有桌面"，把它当成沙箱桌面会让
/// 鼠标键盘工具去宿主上跑 `xdotool`，应用清单也会去读容器的 `.desktop`。
/// 宿主桌面走调用方传的 fallback（`LocalControl`）与 `platform::app_access`。
///
/// 判据只看环境能力，**不看宿主 OS**：同一台 macOS 上既有容器会话也有宿主会话，
/// 按 `cfg!(target_os = "macos")` 分支会把容器会话送到 AppKit 上（服务端进程没有
/// 主循环，`exec_sync` 永远不返回，整个回合卡死）。
pub fn env_provides_desktop(env: &dyn crate::env::Environment) -> bool {
    env.kind() != crate::env::EnvKind::Local && env.capabilities().desktop
}

/// The OSWorld `computer_13` actions plus screen observation.
pub trait ComputerControl: Send + Sync {
    /// `MOVE_TO` — move the pointer to `(x, y)`.
    fn move_to(&self, x: i32, y: i32) -> Result<()>;

    /// `CLICK` — with coordinates, or at the current pointer when both are `None`.
    ///
    /// `clicks` is 1 or 2. Implementations must reject counts they cannot
    /// express rather than silently collapsing them to 1.
    fn click(&self, button: MouseButton, x: Option<i32>, y: Option<i32>, clicks: u32)
        -> Result<()>;

    /// `MOUSE_DOWN` — press a button at the current pointer.
    fn mouse_down(&self, button: MouseButton) -> Result<()>;

    /// `MOUSE_UP` — release a button at the current pointer.
    fn mouse_up(&self, button: MouseButton) -> Result<()>;

    /// Release every modifier key and mouse button this backend may be holding.
    ///
    /// `MOUSE_DOWN` / `KEY_DOWN` are stateful. Call this when a run ends, is
    /// cancelled, or the process is about to exit — an unpaired press turns
    /// every later click into a modified click and leaves the keyboard stuck.
    fn release_stranded_input(&self) -> Result<()>;

    /// `RIGHT_CLICK` at `(x, y)`.
    fn right_click(&self, x: i32, y: i32) -> Result<()>;

    /// `DOUBLE_CLICK` at `(x, y)`.
    fn double_click(&self, x: i32, y: i32) -> Result<()>;

    /// `DRAG_TO` — drag from the current pointer to `(x, y)`.
    ///
    /// `pre_jitter` toggles the human-like pre-move cursor jitter on the held
    /// segment; backends without human-like movement ignore it.
    fn drag_to(&self, x: i32, y: i32, pre_jitter: bool) -> Result<()>;

    /// `SCROLL` — horizontal `dx`, vertical `dy`.
    fn scroll(&self, dx: i32, dy: i32) -> Result<()>;

    /// `TYPING` — type `text` into the focused widget.
    fn typing(&self, text: &str) -> Result<()>;

    /// `PRESS` — press and release one key.
    fn press(&self, key: &str) -> Result<()>;

    /// `KEY_DOWN` — hold a key.
    fn key_down(&self, key: &str) -> Result<()>;

    /// `KEY_UP` — release a key.
    fn key_up(&self, key: &str) -> Result<()>;

    /// `HOTKEY` — press `keys` in order, release in reverse.
    fn hotkey(&self, keys: &[String]) -> Result<()>;

    /// `WAIT` — terminal signal; sleeps for `ms` milliseconds.
    fn wait(&self, ms: u64) -> Result<()>;

    /// Current screen as JPEG bytes at logical-pixel resolution.
    fn screenshot(&self) -> Result<Vec<u8>>;

    /// Screen size in logical pixels; matches [`screenshot`](Self::screenshot).
    fn screen_size(&self) -> Result<(u32, u32)>;

    /// Pointer position in logical screen pixels (diagnostics only).
    fn cursor_position(&self) -> Result<(i32, i32)>;

    /// 这个桌面有几块屏、各自编号是什么。
    ///
    /// 必须是**这个后端自己的**显示器列表：容器后端只有一块虚拟屏，宿主的
    /// `xcap` 枚举出来的是 Mac 的屏。调用点（`[CUR_SCREEN]` 前导、`use_screen`）
    /// 只允许从这里取，不许直接问 OS。
    ///
    /// 没有默认实现：新增后端时编译器会强制回答「你的桌面有几块屏」，
    /// 而不是让它静默继承一个宿主的答案。
    fn monitors(&self) -> Result<Vec<crate::models::ComputerMonitor>>;

    /// 写系统剪贴板。容器后端覆盖成容器内的 X 剪贴板——
    /// 宿主剪贴板和容器剪贴板是两个世界，写错了粘贴出来就是空。
    ///
    /// **没有默认实现**：默认写成宿主剪贴板等于「忘了覆盖 = 静默写用户的
    /// Mac」，而容器里粘贴出来是空内容，症状离原因很远。未实现的后端必须
    /// 明确报错。
    fn set_clipboard_text(&self, text: &str) -> Result<()>;

    /// 读系统剪贴板（用于粘贴后恢复原内容）。
    ///
    /// 同 [`set_clipboard_text`](Self::set_clipboard_text)：没有默认实现，
    /// 未实现的后端报错而不是读宿主剪贴板。
    fn get_clipboard_text(&self) -> Result<Option<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// local 档位是**宿主**桌面：必须交给 fallback（`LocalControl`），
    /// 不能让 `SandboxControl` 去宿主上跑 `xdotool` / `import`。
    #[test]
    fn local_session_is_not_a_sandbox_desktop() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = tempfile::tempdir().unwrap();
        crate::env::session_env::remember_local_for_test("conv-local-control", dir.path());
        assert!(
            sandbox_env_for("conv-local-control").is_none(),
            "local 档位不能当成沙箱桌面"
        );
        assert!(sandbox_desktop_for("conv-local-control").is_none());
        crate::env::session_env::release("conv-local-control");
    }

    #[test]
    fn unknown_conversation_has_no_sandbox_desktop() {
        assert!(sandbox_env_for("conv-never-bound").is_none());
    }

    /// 只用来做 fallback 身份比较的占位后端：本测试不会真的调用它。
    struct NoopControl;

    impl ComputerControl for NoopControl {
        fn move_to(&self, _x: i32, _y: i32) -> Result<()> {
            Ok(())
        }
        fn click(
            &self,
            _button: MouseButton,
            _x: Option<i32>,
            _y: Option<i32>,
            _clicks: u32,
        ) -> Result<()> {
            Ok(())
        }
        fn mouse_down(&self, _button: MouseButton) -> Result<()> {
            Ok(())
        }
        fn mouse_up(&self, _button: MouseButton) -> Result<()> {
            Ok(())
        }
        fn release_stranded_input(&self) -> Result<()> {
            Ok(())
        }
        fn right_click(&self, _x: i32, _y: i32) -> Result<()> {
            Ok(())
        }
        fn double_click(&self, _x: i32, _y: i32) -> Result<()> {
            Ok(())
        }
        fn drag_to(&self, _x: i32, _y: i32, _pre_jitter: bool) -> Result<()> {
            Ok(())
        }
        fn scroll(&self, _dx: i32, _dy: i32) -> Result<()> {
            Ok(())
        }
        fn typing(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn press(&self, _key: &str) -> Result<()> {
            Ok(())
        }
        fn key_down(&self, _key: &str) -> Result<()> {
            Ok(())
        }
        fn key_up(&self, _key: &str) -> Result<()> {
            Ok(())
        }
        fn hotkey(&self, _keys: &[String]) -> Result<()> {
            Ok(())
        }
        fn wait(&self, _ms: u64) -> Result<()> {
            Ok(())
        }
        fn screenshot(&self) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn screen_size(&self) -> Result<(u32, u32)> {
            Ok((1, 1))
        }
        fn cursor_position(&self) -> Result<(i32, i32)> {
            Ok((0, 0))
        }
        fn monitors(&self) -> Result<Vec<crate::models::ComputerMonitor>> {
            Ok(Vec::new())
        }
        fn set_clipboard_text(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        fn get_clipboard_text(&self) -> Result<Option<String>> {
            Ok(None)
        }
    }

    /// 负向：headless 会话（无桌面）请求键鼠时必须失败，绝不能回落到宿主 fallback。
    #[test]
    fn headless_session_refuses_host_control_fallback() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-headless-control-refused";
        crate::env::session_env::remember_env_for_test(cid, crate::env::test_denied_env());
        let fallback: std::sync::Arc<dyn ComputerControl> = std::sync::Arc::new(NoopControl);
        let result = control_for_conversation(&fallback, cid);
        crate::env::session_env::release(cid);
        assert!(result.is_err(), "headless 会话不能回落到宿主键鼠");
    }

    /// 正向：local 会话的宿主桌面就是 fallback，应当原样放行。
    #[test]
    fn local_session_uses_host_control_fallback() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-local-control-allowed";
        let dir = tempfile::tempdir().unwrap();
        crate::env::session_env::remember_local_for_test(cid, dir.path());
        let fallback: std::sync::Arc<dyn ComputerControl> = std::sync::Arc::new(NoopControl);
        let result = control_for_conversation_with_host_display(&fallback, cid, None);
        crate::env::session_env::release(cid);
        let picked = result.expect("local 会话应当放行到宿主 fallback");
        assert!(std::sync::Arc::ptr_eq(&picked, &fallback));
    }

    /// 负向：local 会话但宿主没有显示器时，用户只看到可读文案，技术细节只进日志。
    #[test]
    fn local_session_without_host_display_gets_user_facing_error() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-local-control-no-display";
        let dir = tempfile::tempdir().unwrap();
        crate::env::session_env::remember_local_for_test(cid, dir.path());
        let fallback: std::sync::Arc<dyn ComputerControl> = std::sync::Arc::new(NoopControl);
        let result = control_for_conversation_with_host_display(
            &fallback,
            cid,
            Some("list monitors: xcb connection closed"),
        );
        crate::env::session_env::release(cid);
        let message = match result {
            Ok(_) => panic!("无显示器的 local 会话必须被拒绝"),
            Err(err) => err.to_string(),
        };
        assert_eq!(message, HOST_DISPLAY_UNAVAILABLE_MESSAGE);
        assert!(!message.contains("admin_tier"));
        assert!(!message.contains("xcb"));
    }

    #[test]
    fn host_display_available_allows_host_path() {
        assert!(require_host_display_with(true, "xcb connection closed", "test").is_ok());
        let err = require_host_display_with(false, "xcb connection closed", "test").unwrap_err();
        assert_eq!(err.to_string(), HOST_DISPLAY_UNAVAILABLE_MESSAGE);
    }
}
