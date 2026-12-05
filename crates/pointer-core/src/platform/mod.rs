//! Platform-specific integration helpers.

/// Run a closure that drives synthetic keyboard/mouse input (enigo).
///
/// On macOS, Text Input Source / keyboard layout APIs used by enigo are main-thread-only; calling
/// them from Tokio worker threads commonly crashes the host (SIGTRAP / immediate exit in Tauri).
///
/// The hop is **bounded**: a process whose main queue never drains — the standalone
/// server has no AppKit run loop at all — gets an error instead of a caller that
/// blocks forever. Callers must propagate that error; it means "this desktop action
/// cannot run here", not "retry later".
///
/// `F` and `R` are `'static` because the work is posted to the main queue; share
/// state with the closure through an `Arc`, never through a borrow.
#[inline]
pub fn run_synthetic_input<R, F>(f: F) -> anyhow::Result<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    // `cargo test` runs each case on its own thread and never drains the GCD main
    // queue; hopping there would make every input test pay the timeout and fail,
    // and the tests drive the backend without real key delivery. Tests run inline;
    // every shipping binary (app, standalone server) takes the bounded hop below.
    #[cfg(all(target_os = "macos", not(test)))]
    {
        synthetic_input_hop(f)
    }
    #[cfg(any(not(target_os = "macos"), test))]
    {
        Ok(f())
    }
}

/// The production hop: always through the main thread, always bounded by
/// [`macos::run_on_main_thread`]'s timeout.
///
/// Split out from [`run_synthetic_input`] so the timeout path stays testable under
/// `cargo test`, where `run_synthetic_input` runs inline on purpose. A test that
/// calls this off the main thread reproduces the standalone-server shape exactly.
#[cfg(target_os = "macos")]
fn synthetic_input_hop<R, F>(f: F) -> anyhow::Result<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    macos::run_on_main_thread(f).map_err(|err| {
        anyhow::anyhow!("synthetic input cannot reach the macOS main thread: {err}")
    })
}

/// Run `f` on the process main thread and return its value.
///
/// macOS AppKit objects (`NSPasteboard`, `NSWorkspace`, Text Input Source) may only be touched from
/// the main thread; the alternatives are a native abort or a silently wrong result. Off macOS the
/// closure runs inline — see [`clipboard`] for the crash this exists to prevent.
///
/// Runs inline when the caller is already on the main thread, so nesting is free.
pub fn run_on_main_thread<T, F>(f: F) -> anyhow::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    #[cfg(target_os = "macos")]
    {
        macos::run_on_main_thread(f)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(f())
    }
}

/// 用例：主线程不 drain 时必须**报错**而不是挂住。
///
/// `cargo test` 的进程从不 drain 主队列，形态与服务端进程一致（没有 AppKit 主循环）。
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn main_thread_hop_times_out_instead_of_hanging() {
        let started = Instant::now();
        let err = run_on_main_thread(|| ()).unwrap_err();
        assert!(err.to_string().contains("main thread"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "跳转没有在超时内返回：{:?}",
            started.elapsed()
        );
    }

    /// `run_synthetic_input` 的生产路径同样必须报错：服务端上 local 档位的键鼠
    /// 以前就在这里永久挂住。
    #[test]
    fn synthetic_input_reports_the_missing_main_loop() {
        let started = Instant::now();
        let err = synthetic_input_hop(|| ()).unwrap_err();
        assert!(
            err.to_string()
                .contains("synthetic input cannot reach the macOS main thread"),
            "{err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "跳转没有在超时内返回：{:?}",
            started.elapsed()
        );
    }
}

pub mod app_access;
pub mod clipboard;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub mod macos_permissions;
