//! 交互式终端（PTY）能力探测。
//!
//! Windows 上 `portable-pty` 走 **ConPTY**，那是 Windows 10 1809 才有的
//! `CreatePseudoConsole`。Win7 / Server 2012 上没有这个导出：`portable-pty`
//! 动态解析拿到空指针，`openpty` 直接在进程里 AV，连 `Result` 都回不来
//! （现场表现就是「一开终端整个 app 消失」）。
//!
//! 所以开 PTY 之前先问一句 [`ensure_pty_supported`]：不可用就返回明确错误，
//! 让终端面板把「系统不支持」显示给用户，而不是崩掉整个进程。
//!
//! 不做「Win7 退化成管道模拟」：没有 tty 的交互式 TUI 会错乱，明确不支持比
//! 假装能用更好。

use anyhow::{bail, Result};

/// 宿主系统能不能开交互式终端。
///
/// 非 Windows 恒为 `true`（POSIX 的 `openpty` 一直在）。Windows 上只看
/// `kernel32.dll` 有没有导出 `CreatePseudoConsole`——查导出表，不调用它。
pub fn pty_supported() -> bool {
    #[cfg(windows)]
    {
        host_has_conpty()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// 开 PTY 前的门禁：宿主不支持时返回给用户看的错误。
///
/// 必须在 `portable_pty::native_pty_system().openpty(...)` **之前**调用；
/// 少了这一关，Win7 上不是「报错」而是「进程消失」。
pub fn ensure_pty_supported() -> Result<()> {
    ensure_pty_supported_with(pty_supported())
}

/// [`ensure_pty_supported`] 的可注入版本：非 Windows 也能验证「不可用 → 报错」。
pub fn ensure_pty_supported_with(supported: bool) -> Result<()> {
    if supported {
        return Ok(());
    }
    log::warn!("terminal pty: ConPTY unavailable on this host; refusing to open a pty");
    bail!("当前系统不支持交互式终端：需要 Windows 10 1809 及以上版本（ConPTY）")
}

/// `kernel32.dll` 是否导出 ConPTY 入口。
///
/// 只查导出表：老系统上 `GetProcAddress` 返回空，调用方据此拒绝，绝不去调它。
#[cfg(windows)]
fn host_has_conpty() -> bool {
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    let module_name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
    let Ok(module) = (unsafe { GetModuleHandleW(PCWSTR(module_name.as_ptr())) }) else {
        log::warn!("terminal pty: cannot open kernel32.dll to probe ConPTY");
        return false;
    };
    let proc_name = b"CreatePseudoConsole\0";
    let present = unsafe { GetProcAddress(module, PCSTR(proc_name.as_ptr())) }.is_some();
    if !present {
        log::info!("terminal pty: kernel32!CreatePseudoConsole is missing (pre-Win10 1809)");
    }
    present
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 老系统（无 ConPTY）必须拿到明确错误，而不是 panic / 空指针。
    #[test]
    fn unsupported_host_reports_a_clear_error() {
        let err = ensure_pty_supported_with(false).expect_err("unsupported host must fail");
        let text = err.to_string();
        assert!(text.contains("交互式终端"), "message: {text}");
        assert!(text.contains("Windows 10 1809"), "message: {text}");
    }

    #[test]
    fn supported_host_passes_the_gate() {
        ensure_pty_supported_with(true).expect("supported host");
    }

    /// 非 Windows 恒可用；Windows 只要求探测本身不炸（老系统返回 false 是正常结果）。
    #[test]
    fn platform_probe_is_sane() {
        if cfg!(windows) {
            let _ = pty_supported();
        } else {
            assert!(pty_supported(), "POSIX 平台必须支持交互式终端");
            ensure_pty_supported().expect("POSIX 平台必须过门禁");
        }
    }
}
