//! Temporary PTY for commands that need a real TTY (SSH password, sudo, expect).
//! One PTY per terminal tool call; destroyed when the command exits.

use anyhow::{anyhow, Result};
use log::warn;
use std::io::{Read, Write};
use std::process::ExitStatus as StdExitStatus;
use std::sync::mpsc;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct UnifiedExitStatus {
    code: Option<i32>,
    success: bool,
}

impl UnifiedExitStatus {
    pub fn success(&self) -> bool {
        self.success
    }

    pub fn code(&self) -> Option<i32> {
        self.code
    }

    /// 环境 PTY 只给退出码，没有 `ExitStatus` 结构。
    fn from_code(code: i32) -> Self {
        Self {
            code: Some(code),
            success: code == 0,
        }
    }
}

impl From<StdExitStatus> for UnifiedExitStatus {
    fn from(status: StdExitStatus) -> Self {
        Self {
            code: status.code(),
            success: status.success(),
        }
    }
}

/// A running terminal child.
///
/// The handle is `Option`-wrapped so [`Drop`] can `take()` it and hand it to a
/// detached reaper thread: `drop` only gets `&mut self` and cannot move the
/// child out of the enum.
pub enum ActiveChild {
    Process(Option<std::process::Child>),
    /// 环境分配的 PTY（`Environment::pty_open`）：读写、等待、强杀都问环境。
    EnvPty(Option<Arc<dyn crate::env::PtyHandle>>),
}

impl ActiveChild {
    pub fn try_wait(&mut self) -> Result<Option<UnifiedExitStatus>> {
        let status = match self {
            Self::Process(slot) => match slot.as_mut() {
                Some(child) => child
                    .try_wait()
                    .map(|s| s.map(UnifiedExitStatus::from))
                    .map_err(|e| anyhow!("wait failed: {e}"))?,
                // Already reaped (see `release_child`); nothing left to observe.
                None => return Ok(None),
            },
            Self::EnvPty(slot) => match slot.as_ref() {
                Some(handle) => handle
                    .try_wait()
                    .map(|code| code.map(UnifiedExitStatus::from_code))
                    .map_err(|e| anyhow!("env pty wait failed: {e}"))?,
                None => return Ok(None),
            },
        };
        // `try_wait` reaped the child: release the handle so `Drop` neither
        // signals nor waits it a second time.
        if status.is_some() {
            self.release_child();
        }
        Ok(status)
    }

    pub fn wait(&mut self) -> Result<UnifiedExitStatus> {
        let status = match self {
            Self::Process(slot) => {
                let Some(child) = slot.as_mut() else {
                    return Err(anyhow!("terminal child already reaped"));
                };
                child
                    .wait()
                    .map(UnifiedExitStatus::from)
                    .map_err(|e| anyhow!("wait failed: {e}"))?
            }
            Self::EnvPty(slot) => {
                let Some(handle) = slot.as_ref() else {
                    return Err(anyhow!("terminal pty child already reaped"));
                };
                // `PtyHandle` 只有非阻塞 `try_wait`：轮询到退出，超时按失败报。
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    if let Some(code) = handle
                        .try_wait()
                        .map_err(|e| anyhow!("env pty wait failed: {e}"))?
                    {
                        break UnifiedExitStatus::from_code(code);
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(anyhow!("env pty wait timed out"));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        };
        // Reaped: drop the handle so `Drop` does not wait twice.
        self.release_child();
        Ok(status)
    }

    pub fn kill_best_effort(&mut self) {
        match self {
            Self::Process(Some(child)) => {
                super::terminal::kill_terminal_child_tree_best_effort(child)
            }
            Self::Process(None) => {}
            Self::EnvPty(Some(handle)) => {
                // 与 portable-pty 一样：进程是 session / process-group leader，
                // 先整组杀，再让句柄自己杀一次（幂等）。
                #[cfg(unix)]
                super::terminal::kill_unix_process_group(handle.id());
                if let Err(e) = handle.kill() {
                    warn!("terminal pty: kill failed: {e}");
                }
            }
            Self::EnvPty(None) => {}
        }
    }

    /// Forget an already-reaped child handle (idempotent).
    ///
    /// Dropping a `Child` that has been `wait`ed does not touch the OS process;
    /// it only closes the handle. Keeping it would make [`Drop`] signal a pid
    /// that no longer belongs to us.
    fn release_child(&mut self) {
        match self {
            Self::Process(slot) => {
                slot.take();
            }
            Self::EnvPty(slot) => {
                slot.take();
            }
        }
    }
}

impl Drop for ActiveChild {
    /// Last-resort cleanup for a child that was never `wait`ed.
    ///
    /// The terminal tool normally reaps the child itself. But when the tool
    /// future is dropped mid-run (session cancel, an outer `select!` returning
    /// early, an interrupted turn), the child used to be dropped while still
    /// running: it kept executing, and became a zombie once it exited.
    ///
    /// 1. Kill the process group first (the handle is still in place).
    /// 2. Move the handle to a detached thread for the blocking `wait()` so
    ///    `drop` never blocks the thread tearing the future down.
    ///
    /// Handles already reaped via `try_wait` / `wait` are `None` here, so the
    /// normal path neither re-signals nor double-waits.
    fn drop(&mut self) {
        self.kill_best_effort();
        match self {
            Self::Process(slot) => {
                if let Some(mut child) = slot.take() {
                    reap_detached(move || {
                        let _ = child.wait();
                    });
                }
            }
            Self::EnvPty(slot) => {
                if let Some(handle) = slot.take() {
                    reap_detached(move || {
                        // 轮询回收：`PtyHandle` 没有阻塞 `wait`，但也要等它真的退出，
                        // 否则杀掉之后留下僵尸。
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(10);
                        while std::time::Instant::now() < deadline {
                            match handle.try_wait() {
                                Ok(Some(_)) => return,
                                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                                Err(_) => return,
                            }
                        }
                    });
                }
            }
        }
    }
}

/// Run `reap` on a detached thread so a blocking `wait()` never stalls `drop`.
///
/// If the thread cannot be spawned the child stays killed-but-unreaped; log it
/// rather than block (or panic) inside `drop`.
fn reap_detached(reap: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new()
        .name("terminal-child-reaper".to_string())
        .spawn(reap)
    {
        warn!("terminal: could not spawn child reaper thread: {e}");
    }
}

/// Commands that should run under a temporary PTY when interactive UI hooks are active.
pub fn command_wants_pty(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    if super::terminal_ssh::wants_interactive_ssh(command) {
        return true;
    }
    if lower.contains("sudo ") || lower.starts_with("sudo ") {
        return true;
    }
    // `expect` 自己驱动交互（`expect -c 'spawn ssh'`）。以前靠
    // `contains("ssh ")` 顺带命中，判据收紧后要显式认它。
    if lower.contains("expect ") {
        return true;
    }
    if lower.contains(" expect ") || lower.starts_with("expect ") {
        return true;
    }
    false
}

pub enum TerminalInputSink {
    Pipe(std::process::ChildStdin),
    Pty(Box<dyn Write + Send>),
}

impl TerminalInputSink {
    pub fn write_line(&mut self, text: &str, append_newline: bool) -> Result<()> {
        match self {
            Self::Pipe(stdin) => {
                stdin.write_all(text.as_bytes())?;
                if append_newline && !text.ends_with('\n') {
                    stdin.write_all(b"\n")?;
                }
                stdin.flush()?;
            }
            Self::Pty(writer) => {
                writer.write_all(text.as_bytes())?;
                if append_newline && !text.ends_with('\n') && !text.ends_with('\r') {
                    writer.write_all(b"\r")?;
                }
                writer.flush()?;
            }
        }
        Ok(())
    }
}

struct PtyReaderState {
    carry: Vec<u8>,
}

impl PtyReaderState {
    fn push(&mut self, chunk: &[u8]) -> String {
        crate::windows_shell_encoding::decode_utf8_stream(&mut self.carry, chunk)
    }

    fn finish(&mut self) -> String {
        crate::windows_shell_encoding::decode_utf8_finish(&mut self.carry)
    }
}

/// 交互式命令的 shell 调用串（argv 形态）。
///
/// Local 档位把这段 argv 交给 [`crate::env::Environment::pty_open`]，PTY 由环境
/// 自己组装（宿主用 portable_pty，沙箱用 envd）；这里只决定「命令怎么包成 shell 调用」。
#[cfg(unix)]
pub fn shell_argv(command: &str) -> Vec<String> {
    vec!["sh".to_string(), "-lc".to_string(), command.to_string()]
}

#[cfg(windows)]
pub fn shell_argv(command: &str) -> Vec<String> {
    use super::terminal::{
        parse_direct_cmd_invocation, parse_direct_powershell_invocation,
        windows_command_uses_explicit_shell,
    };
    use crate::windows_shell_encoding::{
        prefix_cmd_utf8_codepage, wrap_powershell_args_with_utf8, wrap_powershell_command,
    };

    if let Some((flag, script)) = parse_direct_cmd_invocation(command) {
        return vec![
            "cmd.exe".to_string(),
            flag.to_string(),
            prefix_cmd_utf8_codepage(&script),
        ];
    }
    if let Some((exe, args)) = parse_direct_powershell_invocation(command) {
        let mut argv = vec![exe.to_string()];
        argv.extend(wrap_powershell_args_with_utf8(args));
        return argv;
    }
    if windows_command_uses_explicit_shell(command) {
        return vec![
            "cmd.exe".to_string(),
            "/C".to_string(),
            prefix_cmd_utf8_codepage(command),
        ];
    }
    vec![
        "powershell".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-Command".to_string(),
        wrap_powershell_command(command),
    ]
}

/// 把 [`crate::env::PtyHandle`] 包成 `Write`：终端循环的输入槽位只认 `Write`。
///
/// 换行仍由 [`TerminalInputSink::write_line`] 负责（PTY 里补 `\r`），这里只写字节。
pub struct EnvPtySink(Arc<dyn crate::env::PtyHandle>);

impl EnvPtySink {
    pub fn new(handle: Arc<dyn crate::env::PtyHandle>) -> Self {
        Self(handle)
    }
}

impl Write for EnvPtySink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .write(buf)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // `PtyHandle::write` 自带 flush。
        Ok(())
    }
}

fn spawn_pty_reader<R>(mut reader: R, tx: mpsc::Sender<String>)
where
    R: Read + Send + 'static,
{
    std::thread::spawn(move || {
        let mut state = PtyReaderState { carry: Vec::new() };
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let text = state.push(&buf[..n]);
                    if !text.is_empty() {
                        let _ = tx.send(text);
                    }
                }
                Err(e) => {
                    warn!("terminal pty: read failed: {e}");
                    break;
                }
            }
        }
        let tail = state.finish();
        if !tail.is_empty() {
            let _ = tx.send(tail);
        }
    });
}

/// 把 PTY 输出流接到一条文本通道上：UTF-8 流式解码，跨块字符不会丢。
pub fn spawn_pty_text_pump(reader: Box<dyn Read + Send>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    spawn_pty_reader(reader, tx);
    rx
}

#[cfg(test)]
// 测试代码直接建宿主临时目录（clippy.toml 规定的例外写法）；生产路径一律走 `Environment`。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod tests {
    use super::command_wants_pty;

    /// Local 档位迁到 `Environment::pty_open` 之后，PTY 这条链路要能真跑通：
    /// 开 PTY → 输出泵 → 写回 → 取退出码。等价性靠这个用例兜底。
    #[cfg(unix)]
    #[test]
    fn local_pty_open_streams_output_and_accepts_writes() {
        use crate::env::{Environment, PtySpec};
        use std::io::Write;
        use std::time::{Duration, Instant};

        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = crate::env::LocalEnv::new(tmp.path());

        // `cat` 既回显（PTY echo）也原样输出，一次覆盖「读」和「写」。
        let handle = env
            .pty_open(PtySpec {
                argv: super::shell_argv("cat"),
                cwd: Some(tmp.path().to_path_buf()),
                env: Vec::new(),
                cols: 80,
                rows: 24,
            })
            .expect("pty_open");
        // 与 `terminal.rs` 的 Local 分支一致：句柄进 `Arc`，读、写、kill 共用一份。
        let handle: std::sync::Arc<dyn crate::env::PtyHandle> = std::sync::Arc::from(handle);
        let reader = handle.take_reader().expect("reader");
        let rx = super::spawn_pty_text_pump(reader);

        let mut sink = super::EnvPtySink::new(handle.clone());
        sink.write_all(b"ping-pty\n").expect("write");
        sink.flush().expect("flush");

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut text = String::new();
        while Instant::now() < deadline && !text.contains("ping-pty") {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => text.push_str(&chunk),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
        assert!(text.contains("ping-pty"), "写回的内容要能读出来：{text:?}");

        // 关掉输入（EOF）之后 cat 退出，退出码要能取到。
        handle.kill().expect("kill");
        let mut code = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = handle.try_wait().expect("try_wait") {
                code = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(code.is_some(), "PTY 子进程退出后 try_wait 要有结果");
    }

    #[test]
    fn pty_commands_include_ssh_and_sudo() {
        assert!(command_wants_pty("ssh user@host"));
        assert!(command_wants_pty("sudo apt update"));
        assert!(command_wants_pty("expect -c 'spawn ssh'"));
        assert!(!command_wants_pty("git status"));
    }

    /// 判据收紧之后：只是**提到** ssh 的普通命令不再占用 PTY，
    /// 包在 `sh -c` 里的 ssh 仍然要 PTY。
    #[test]
    fn pty_judgement_follows_the_ssh_invocation_parser() {
        assert!(!command_wants_pty("grep -r \"ssh \" ."));
        assert!(!command_wants_pty("man ssh"));
        assert!(!command_wants_pty("ssh-keygen -t ed25519"));
        assert!(!command_wants_pty("ssh -o BatchMode=yes user@host"));
        assert!(command_wants_pty("bash -lc \"ssh root@host\""));
    }

    /// Local 档位把 argv 交给 `Environment::pty_open`：unix 上必须是 `sh -lc`。
    #[cfg(unix)]
    #[test]
    fn shell_argv_wraps_the_command_in_a_login_shell() {
        assert_eq!(
            super::shell_argv("echo hi"),
            vec!["sh".to_string(), "-lc".to_string(), "echo hi".to_string()]
        );
    }

    /// `kill(pid, 0)` probe: `true` while the pid exists (running **or** zombie),
    /// `false` once it is gone — i.e. once someone reaped it.
    #[cfg(unix)]
    fn pid_exists(pid: i32) -> bool {
        // SAFETY: signal 0 only probes existence; no memory is touched.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// Dropping a still-running child must kill it and reap it, not leak a
    /// zombie, and must not block on `wait()`.
    #[cfg(unix)]
    #[test]
    fn dropping_running_child_kills_and_reaps_it() {
        use super::ActiveChild;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id() as i32;
        assert!(pid_exists(pid), "child must still be running before drop");

        let start = Instant::now();
        drop(ActiveChild::Process(Some(child)));
        let drop_elapsed = start.elapsed();
        assert!(
            drop_elapsed < Duration::from_secs(2),
            "drop must not block on wait(): {drop_elapsed:?}"
        );

        // A killed-but-unreaped child stays visible to `kill(pid, 0)`, so this
        // only turns false once the detached reaper thread's `wait()` landed.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !pid_exists(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("child {pid} still present after drop: killed but never reaped (zombie)");
    }

    /// Normal path: `try_wait` reaps exactly once; a later `wait()` cannot
    /// fabricate a second status, and the following `drop` is a no-op.
    #[cfg(unix)]
    #[test]
    fn try_wait_reaps_once_then_drop_is_noop() {
        use super::ActiveChild;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let mut child = ActiveChild::Process(Some(
            Command::new("sh")
                .arg("-c")
                .arg("exit 7")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn exit 7"),
        ));

        let status = loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                break status;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(7));

        // Handle released by `try_wait`: no live child left to reap.
        assert!(
            child.wait().is_err(),
            "wait() after try_wait() must not return a second status"
        );
        assert!(child.try_wait().expect("try_wait").is_none());

        let start = Instant::now();
        drop(child);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "drop after a reaped child must not block"
        );
    }
}
