use anyhow::{anyhow, Result};
use log::warn;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use super::terminal::TerminalStreamingResult;

pub fn terminal_requests_elevation(args: &serde_json::Value) -> bool {
    args.get("elevated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// 用户会话不提供宿主提权。本地档位（`EnvKind::Local`）直接失败。
///
/// 容器档位（Headless / Desktop）不走这里：命令在容器内用 `sudo` 执行，
/// 见 [`wrap_container_elevated_command`]。
pub fn run_terminal_command_elevated(
    _args: serde_json::Value,
    _session_workspace: String,
    _on_output: impl Fn(&str) + Send,
    _cancel: Option<CancellationToken>,
    _run_abort: Option<Arc<AtomicBool>>,
    _session_user_id: Option<&str>,
) -> Result<TerminalStreamingResult> {
    warn!("terminal elevated: refused in a user session");
    Err(anyhow!("用户会话不提供宿主提权"))
}

/// 容器档位的 elevated：把命令包成容器内的 `sudo -n /bin/sh -lc '<原命令>'`。
///
/// 镜像给 `pointer` 配了免密 sudo（`docker/base.Dockerfile`），所以不需要宿主授权、
/// 也不碰宿主进程。原命令按 POSIX 单引号规则转义（`'` → `'\''`），交给内层
/// `sh -lc` 再解析，语义与宿主档位直接执行原命令一致（管道、`&&` 链、引号都保留）。
pub fn wrap_container_elevated_command(command: &str) -> String {
    let escaped = command.replace('\'', "'\\''");
    format!("sudo -n /bin/sh -lc '{escaped}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_requests_elevation_parses_bool() {
        assert!(!terminal_requests_elevation(
            &serde_json::json!({"command": "ls"})
        ));
        assert!(terminal_requests_elevation(
            &serde_json::json!({"command": "ls", "elevated": true})
        ));
        assert!(!terminal_requests_elevation(
            &serde_json::json!({"command": "ls", "elevated": false})
        ));
    }

    #[test]
    fn user_session_elevation_returns_error() {
        let result = run_terminal_command_elevated(
            serde_json::json!({"command": "id", "elevated": true}),
            String::new(),
            |_| {},
            None,
            None,
            None,
        );
        let Err(err) = result else {
            panic!("elevation must fail");
        };
        assert!(
            err.to_string().contains("用户会话不提供宿主提权"),
            "{err:#}"
        );
    }

    #[test]
    fn container_elevated_wraps_plain_command() {
        assert_eq!(
            wrap_container_elevated_command("id"),
            "sudo -n /bin/sh -lc 'id'"
        );
    }

    #[test]
    fn container_elevated_preserves_chains_and_redirects() {
        assert_eq!(
            wrap_container_elevated_command("apt-get update && apt-get install -y jq"),
            "sudo -n /bin/sh -lc 'apt-get update && apt-get install -y jq'"
        );
        assert_eq!(
            wrap_container_elevated_command("echo hi > /etc/motd"),
            "sudo -n /bin/sh -lc 'echo hi > /etc/motd'"
        );
    }

    #[test]
    fn container_elevated_escapes_single_quotes() {
        assert_eq!(
            wrap_container_elevated_command("echo 'a b'"),
            "sudo -n /bin/sh -lc 'echo '\\''a b'\\'''"
        );
    }

    #[test]
    fn container_elevated_empty_command_stays_quoted() {
        assert_eq!(
            wrap_container_elevated_command(""),
            "sudo -n /bin/sh -lc ''"
        );
    }
}
