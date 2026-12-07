//! Temporary PTY for commands that need a real TTY (SSH password, sudo, expect).
//! One PTY per terminal tool call; destroyed when the command exits.

use crate::dotenv::build_terminal_child_environment_for;
use anyhow::{anyhow, Result};
use log::{info, warn};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitStatus as StdExitStatus;
use std::sync::mpsc;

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
}

impl From<StdExitStatus> for UnifiedExitStatus {
    fn from(status: StdExitStatus) -> Self {
        Self {
            code: status.code(),
            success: status.success(),
        }
    }
}

impl From<portable_pty::ExitStatus> for UnifiedExitStatus {
    fn from(status: portable_pty::ExitStatus) -> Self {
        Self {
            code: Some(status.exit_code() as i32),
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
    Pty(Option<Box<dyn portable_pty::Child + Send + Sync>>),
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
            Self::Pty(slot) => match slot.as_mut() {
                Some(child) => child
                    .try_wait()
                    .map(|s| s.map(UnifiedExitStatus::from))
                    .map_err(|e| anyhow!("pty wait failed: {e}"))?,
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
            Self::Pty(slot) => {
                let Some(child) = slot.as_mut() else {
                    return Err(anyhow!("terminal pty child already reaped"));
                };
                child
                    .wait()
                    .map(UnifiedExitStatus::from)
                    .map_err(|e| anyhow!("pty wait failed: {e}"))?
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
            Self::Pty(Some(child)) => {
                // portable-pty spawns the command with `setsid()`, so the child is
                // both session and process-group leader: signalling the group also
                // reaps grandchildren, not just the direct child.
                #[cfg(unix)]
                if let Some(pid) = child.process_id() {
                    super::terminal::kill_unix_process_group(pid);
                }
                if let Err(e) = child.kill() {
                    warn!("terminal pty: kill failed: {e}");
                }
            }
            Self::Pty(None) => {}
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
            Self::Pty(slot) => {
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
            Self::Pty(slot) => {
                if let Some(mut child) = slot.take() {
                    reap_detached(move || {
                        let _ = child.wait();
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
    if super::terminal_askpass::command_wants_ssh_askpass(command) {
        return true;
    }
    if lower.contains("sudo ") || lower.starts_with("sudo ") {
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

#[cfg(unix)]
fn shell_command_builder(command: &str) -> CommandBuilder {
    let mut builder = CommandBuilder::new("sh");
    builder.arg("-lc");
    builder.arg(command);
    builder
}

#[cfg(windows)]
fn shell_command_builder(command: &str) -> CommandBuilder {
    use super::terminal::{
        parse_direct_cmd_invocation, parse_direct_powershell_invocation,
        windows_command_uses_explicit_shell,
    };
    use crate::windows_shell_encoding::{
        prefix_cmd_utf8_codepage, wrap_powershell_args_with_utf8, wrap_powershell_command,
    };

    if let Some((flag, script)) = parse_direct_cmd_invocation(command) {
        let mut builder = CommandBuilder::new("cmd.exe");
        builder.arg(flag);
        builder.arg(prefix_cmd_utf8_codepage(&script));
        return builder;
    }
    if let Some((exe, args)) = parse_direct_powershell_invocation(command) {
        let mut builder = CommandBuilder::new(exe);
        for arg in wrap_powershell_args_with_utf8(args) {
            builder.arg(arg);
        }
        return builder;
    }
    if windows_command_uses_explicit_shell(command) {
        let mut builder = CommandBuilder::new("cmd.exe");
        builder.arg("/C");
        builder.arg(prefix_cmd_utf8_codepage(command));
        return builder;
    }
    let mut builder = CommandBuilder::new("powershell");
    builder.arg("-ExecutionPolicy");
    builder.arg("Bypass");
    builder.arg("-Command");
    builder.arg(wrap_powershell_command(command));
    builder
}

fn apply_env_to_builder(
    builder: &mut CommandBuilder,
    env: &dyn crate::env::Environment,
    env_files: &[PathBuf],
    askpass_env: Option<&[(String, String)]>,
    session_user_id: Option<&str>,
) {
    for (key, value) in build_terminal_child_environment_for(Some(env), env_files, session_user_id) {
        builder.env(key, value);
    }
    if let Some(pairs) = askpass_env {
        for (key, value) in pairs {
            builder.env(key, value);
        }
    } else {
        // Clear inherited askpass so sudo/expect PTY sessions do not steal a
        // parent SSH_ASKPASS. SSH interactive runs pass askpass_env explicitly.
        builder.env("SSH_ASKPASS", "");
        builder.env("SSH_ASKPASS_REQUIRE", "");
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

pub fn try_spawn_terminal_pty(
    command: &str,
    cwd: &Path,
    env: &dyn crate::env::Environment,
    env_files: &[PathBuf],
    askpass_env: Option<&[(String, String)]>,
    session_user_id: Option<&str>,
) -> Result<(
    Box<dyn portable_pty::Child + Send + Sync>,
    TerminalInputSink,
    mpsc::Receiver<String>,
)> {
    // Win7 / Server 2012 没有 ConPTY：portable-pty 动态解析拿到空指针，
    // openpty 会直接把进程 AV 掉。先问一句，明确拒绝。
    crate::env::pty_support::ensure_pty_supported()?;
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| anyhow!("openpty failed: {e}"))?;

    let mut builder = shell_command_builder(command);
    builder.cwd(cwd);
    apply_env_to_builder(&mut builder, env, env_files, askpass_env, session_user_id);
    builder.env("TERM", "xterm-256color");

    let child = pair
        .slave
        .spawn_command(builder)
        .map_err(|e| anyhow!("pty spawn failed: {e}"))?;
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| anyhow!("pty reader failed: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| anyhow!("pty writer failed: {e}"))?;

    let (tx, rx) = mpsc::channel();
    spawn_pty_reader(reader, tx);
    info!("terminal pty: spawned interactive session");

    Ok((child, TerminalInputSink::Pty(writer), rx))
}

#[cfg(test)]
mod tests {
    use super::command_wants_pty;

    #[test]
    fn pty_commands_include_ssh_and_sudo() {
        assert!(command_wants_pty("ssh user@host"));
        assert!(command_wants_pty("sudo apt update"));
        assert!(command_wants_pty("expect -c 'spawn ssh'"));
        assert!(!command_wants_pty("git status"));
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
