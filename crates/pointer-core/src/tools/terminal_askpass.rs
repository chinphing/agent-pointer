//! OpenSSH `SSH_ASKPASS` bridge for password / passphrase prompts.
//!
//! Unix only — the helper connects back to a Unix socket; we show the input
//! modal and write the password once.
//!
//! Used for:
//! - Piped (non-TTY) SSH: no terminal to type into
//! - PTY SSH with `SSH_ASKPASS_REQUIRE=force`: host-key yes/no still uses the
//!   PTY; password/passphrase is forced through askpass so the UI modal works
//!   even when the PTY does not clearly echo `password:`
//!
//! 建桥与落 helper 都交给 [`super::terminal_secret::SocketSecretDelivery`]：
//! 这里只保留「什么时候建」的判据和「把口令送进连接」的动作。
//! 口令是弹框之后才有的，所以守卫在**命令启动前**就 `prepare` 出来（此时还没有
//! 口令），拿到口令后由终端循环送进 socket。

#[cfg(unix)]
use anyhow::{anyhow, Result};
#[cfg(unix)]
use log::{info, warn};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::thread;

#[cfg(unix)]
use crate::env::Environment;

#[cfg(unix)]
use super::terminal_secret::{SecretDelivery, SecretGuard, SocketSecretDelivery};

#[cfg(unix)]
const ASKPASS_HELPER: &str = r#"#!/bin/sh
exec python3 -c '
import os, socket, sys
path = os.environ.get("POINTER_ASKPASS_SOCKET", "")
if not path:
    sys.exit(1)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
data = s.recv(8192)
sys.stdout.write(data.decode("utf-8", errors="replace"))
' 2>/dev/null
"#;

/// True when OpenSSH is likely to need a GUI/askpass password (no BatchMode).
///
/// 判据本体在 [`super::terminal_ssh::wants_interactive_ssh`]：这里只保留旧名字，
/// 避免桥接代码另立一套字符串匹配。
pub fn command_wants_ssh_askpass(command: &str) -> bool {
    super::terminal_ssh::wants_interactive_ssh(command)
}

#[cfg(unix)]
pub struct AskpassBridge {
    socket_path: PathBuf,
    connection_rx: mpsc::Receiver<UnixStream>,
    _listener_thread: thread::JoinHandle<()>,
}

#[cfg(unix)]
impl AskpassBridge {
    /// 用调用方持有的环境建桥：socket 优先落在 `env.scratch_dir()` 下。
    ///
    /// Unix socket 路径有 `SUN_LEN` 上限（macOS 104 字节），而会话数据目录往往很长
    /// （`…/Application Support/…/users/<uid>/data/tmp/…`）。所以用 8 位短名，并且
    /// 第一次 bind 失败就退到宿主临时目录——两条都在宿主机上，本桥只在 local 档位建。
    pub(crate) fn start_with_env(env: Arc<dyn Environment>) -> Result<Self> {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let tag = &tag[..8];
        let mut candidates: Vec<PathBuf> = Vec::new();
        let scratch = env.scratch_dir().join("ap");
        if env.create_dir_all(&scratch).is_ok() {
            candidates.push(scratch.join(format!("{tag}.sock")));
        }
        candidates.push(crate::host::temp().join(format!("pointer-ap-{tag}.sock")));

        let mut failures: Vec<String> = Vec::new();
        for socket_path in candidates {
            match UnixListener::bind(&socket_path) {
                Ok(listener) => {
                    let (connection_tx, connection_rx) = mpsc::channel();
                    let listener_thread = thread::spawn(move || {
                        for conn in listener.incoming().flatten() {
                            if connection_tx.send(conn).is_err() {
                                break;
                            }
                        }
                    });
                    info!("terminal askpass: listening on {}", socket_path.display());
                    return Ok(Self {
                        socket_path,
                        connection_rx,
                        _listener_thread: listener_thread,
                    });
                }
                Err(err) => failures.push(format!("{}: {err}", socket_path.display())),
            }
        }
        Err(anyhow!(
            "askpass: bind socket failed: {}",
            failures.join("; ")
        ))
    }

    /// Env vars for portable-pty `CommandBuilder` / `std::process::Command`.
    pub fn env_pairs(&self, helper_path: &Path) -> Vec<(String, String)> {
        vec![
            ("SSH_ASKPASS".to_string(), helper_path.display().to_string()),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            (
                "POINTER_ASKPASS_SOCKET".to_string(),
                self.socket_path.display().to_string(),
            ),
            // OpenSSH still checks DISPLAY on some builds even with ASKPASS_REQUIRE=force.
            ("DISPLAY".to_string(), ":0".to_string()),
        ]
    }

    pub fn try_accept_connection(&self) -> Option<UnixStream> {
        self.connection_rx.try_recv().ok()
    }

    /// 桥的 socket 路径：清理方（[`super::terminal_secret::SecretGuard`]）要按它删文件。
    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for AskpassBridge {
    fn drop(&mut self) {
        // socket 可能落在宿主临时目录（SUN_LEN 兜底），会话路径表管不到；
        // 进程自身的 IO 视图（`process_io`）对宿主路径不设限。
        if let Err(err) = crate::env::process_io().remove_file(&self.socket_path) {
            warn!(
                "terminal askpass: remove socket failed path={} err={err}",
                self.socket_path.display()
            );
        }
    }
}

/// 命令启动前就把 socket 通道准备好（helper + 监听 + 注入用的环境变量）。
///
/// 口令此刻还不知道：`SocketSecretDelivery` 建的是**空口令**的通道，口令等 UI
/// 弹框之后由终端循环写进 socket（见 [`deliver_askpass_password`]）。
#[cfg(unix)]
pub fn try_create_ssh_askpass(
    command: &str,
    input_hooks_active: bool,
    env: &Arc<dyn Environment>,
) -> Option<SecretGuard> {
    if !input_hooks_active || !command_wants_ssh_askpass(command) {
        return None;
    }
    match SocketSecretDelivery.prepare(env.clone(), "") {
        Ok(guard) => {
            info!("terminal askpass: socket delivery prepared");
            Some(guard)
        }
        Err(err) => {
            // 桥建不起来不致命：退回 PTY 提示识别（仍能弹框，只是不强制走 askpass）。
            warn!("terminal askpass: prepare failed, falling back to pty prompt: {err:#}");
            None
        }
    }
}

/// 把 socket 版 helper 脚本写进 `env.scratch_dir()`，返回它的路径。
///
/// 落点必须问调用方手里的环境：按宿主临时目录取路径会「写得进、删不掉」——
/// 用户会话的路径表只放行 home / data，跨档位的删除会被拒。
#[cfg(unix)]
pub(crate) fn write_helper_script(env: &Arc<dyn Environment>) -> Result<PathBuf> {
    let path = env
        .scratch_dir()
        .join(format!("pointer-ssh-askpass-{}.sh", uuid::Uuid::new_v4()));
    env.write_file(&path, ASKPASS_HELPER.as_bytes())?;
    env.set_executable(&path)?;
    Ok(path)
}

#[cfg(unix)]
pub fn deliver_askpass_password(mut stream: UnixStream, password: &str) -> Result<()> {    stream
        .write_all(password.as_bytes())
        .map_err(|e| anyhow!("askpass: write password failed: {e}"))?;
    stream
        .flush()
        .map_err(|e| anyhow!("askpass: flush failed: {e}"))?;
    Ok(())
}

#[cfg(unix)]
pub fn try_setup_ssh_askpass(
    command: &str,
    input_hooks_active: bool,
    env: &Arc<dyn Environment>,
    cmd: &mut Command,
) -> Option<SecretGuard> {
    let guard = try_create_ssh_askpass(command, input_hooks_active, env)?;
    for (key, value) in guard.env_pairs() {
        cmd.env(key, value);
    }
    info!("terminal askpass: enabled for OpenSSH command");
    Some(guard)
}

#[cfg(test)]
mod tests {
    use super::command_wants_ssh_askpass;

    #[test]
    fn ssh_commands_enable_askpass() {
        assert!(command_wants_ssh_askpass("ssh user@host"));
        assert!(command_wants_ssh_askpass("scp file user@host:/tmp"));
        assert!(!command_wants_ssh_askpass("ssh -o BatchMode=yes user@host"));
        assert!(!command_wants_ssh_askpass("git status"));
    }
}
