#[cfg(unix)]
use super::terminal_askpass::{
    deliver_askpass_password, try_create_ssh_askpass, try_setup_ssh_askpass,
};
use super::terminal_elevated::{
    run_terminal_command_elevated, wrap_container_elevated_command,
};
use super::terminal_prompt::{
    agent_retry_forbidden, detect_prompt_state, input_context_snippet,
    post_interactive_ssh_secret_prompt, scrub_secret_echo, PROMPT_DETECT_IDLE_MS,
};
use super::terminal_pty::{
    command_wants_pty, shell_argv, spawn_pty_text_pump, ActiveChild, EnvPtySink,
    TerminalInputSink,
};
use super::terminal_secret::{FileSecretDelivery, SecretDelivery, SecretGuard};
use super::{ToolEntry, ToolHandler, ToolRegistry};

pub(crate) use super::terminal_elevated::terminal_requests_elevation;
pub use super::terminal_prompt::InputClass;
use crate::dotenv::{
    apply_supplemental_env_files_for, build_terminal_child_environment_for,
    default_user_env_file, parse_env_file_args, resolve_env_file_path,
    sandbox_terminal_env_overlays,
};
use anyhow::{anyhow, bail, Result};
use log::{info, warn};
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 子进程不创建控制台窗口（避免 Windows 上执行 terminal 工具时闪出黑框 / PowerShell 控制台）。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const TERMINAL_DEFAULT_WAIT_FOR_INPUT_MS: u64 = 120_000;
const TERMINAL_MAX_WAIT_FOR_INPUT_MS: u64 = 600_000;

/// askpass 让路窗口（毫秒）。
///
/// Local 档位对交互式 ssh 一定建 askpass 守卫，启发式 Secret 弹框要让路给 socket
/// （走 askpass 的 ssh 不打印 `password:`，弹框由连接触发），否则同一个提示会弹两次。
/// 但让路不能无限期：helper 起不来（没有 python3）、或 OpenSSH < 8.4 不认
/// `SSH_ASKPASS_REQUIRE` 时 socket 永远不来，一直让路就是**永久不弹框**、命令卡到超时。
/// 所以只让路一个窗口，窗口过后回落启发式弹框。
const ASKPASS_GRACE_MS: u64 = 600;

#[cfg(test)]
thread_local! {
    /// 单测覆盖 [`ASKPASS_GRACE_MS`]：thread-local 是怕并行用例互相看到对方的窗口。
    static ASKPASS_GRACE_OVERRIDE: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// 让路窗口的当前值：单测可以调小，生产固定 [`ASKPASS_GRACE_MS`]。
fn askpass_grace_ms() -> u64 {
    #[cfg(test)]
    if let Some(ms) = ASKPASS_GRACE_OVERRIDE.with(|cell| cell.get()) {
        return ms;
    }
    ASKPASS_GRACE_MS
}

#[cfg(test)]
fn set_askpass_grace_ms(ms: Option<u64>) {
    ASKPASS_GRACE_OVERRIDE.with(|cell| cell.set(ms));
}

/// Ceiling for stdout/stderr returned to the model. Tool `maxOutputBytes` may only lower it.
pub(crate) fn resolve_max_output_bytes(args: &serde_json::Value) -> usize {
    let ceiling = crate::storage::load_user_settings()
        .ok()
        .map(|u| crate::models::clamp_terminal_output_max_bytes(u.terminal_output_max_bytes))
        .unwrap_or(crate::models::DEFAULT_TERMINAL_OUTPUT_MAX_BYTES) as u64;
    args.get("maxOutputBytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(ceiling)
        .clamp(1, ceiling) as usize
}

/// Idle timeout. Settings value is the default when `timeoutMs` is omitted.
/// Tool `timeoutMs` is clamped to 1s–86400s and is not capped by that default.
pub(crate) fn resolve_timeout_ms(args: &serde_json::Value) -> u64 {
    let default_ms = crate::storage::load_user_settings()
        .ok()
        .map(|u| crate::models::terminal_timeout_ms(u.terminal_timeout_seconds))
        .unwrap_or_else(|| {
            crate::models::terminal_timeout_ms(crate::models::DEFAULT_TERMINAL_TIMEOUT_SECONDS)
        });
    let hard_cap =
        crate::models::terminal_timeout_ms(crate::models::CEILING_TERMINAL_TIMEOUT_SECONDS);
    args.get("timeoutMs")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(1_000, hard_cap.max(1_000)))
        .unwrap_or(default_ms)
}

/// Wall-clock cap from settings (hours). Tool `maxWallMs` may only lower it.
pub(crate) fn resolve_max_wall_ms(args: &serde_json::Value) -> u64 {
    let ceiling = crate::storage::load_user_settings()
        .ok()
        .map(|u| crate::models::terminal_max_wall_ms(u.terminal_max_wall_hours))
        .unwrap_or_else(|| {
            crate::models::terminal_max_wall_ms(crate::models::DEFAULT_TERMINAL_MAX_WALL_HOURS)
        });
    args.get("maxWallMs")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(1_000, ceiling))
        .unwrap_or(ceiling)
}

/// `None` = wait until the command ends (default).
/// `Some(0)` = return a job handle immediately.
/// `Some(n)` = wait up to n ms, then detach if still running.
pub fn parse_block_until_ms(args: &serde_json::Value) -> Result<Option<u64>, String> {
    match args.get("blockUntilMs") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_u64().or_else(|| {
                v.as_i64()
                    .and_then(|n| if n >= 0 { Some(n as u64) } else { None })
            });
            match n {
                Some(ms) => Ok(Some(ms)),
                None => Err("blockUntilMs must be a non-negative integer (milliseconds)".into()),
            }
        }
    }
}

/// Hard cap on how long one `terminal` call may hold the parent turn while
/// waiting for a background command (`blockUntilMs: N`).
///
/// `N` above this is clamped: the command keeps running as a job and the call
/// returns the job handle after at most this many ms. Only `blockUntilMs: 0`
/// detaches immediately.
pub const MAX_BLOCK_UNTIL_MS: u64 = 60_000;

/// Effective in-call wait for a background `terminal` call.
///
/// `0` stays `0` (detach now, parent turn is not held); any positive value is
/// clamped to [`MAX_BLOCK_UNTIL_MS`] so a large `N` cannot park the turn.
pub fn effective_block_until_ms(requested: u64) -> u64 {
    if requested == 0 {
        0
    } else {
        requested.min(MAX_BLOCK_UNTIL_MS)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalNeedsInputPrompt {
    pub request_id: String,
    pub command: String,
    pub output_context: Option<String>,
    pub input_hint: Option<String>,
    pub input_class: InputClass,
    pub wait_for_input_ms: u64,
}

#[derive(Debug, Clone)]
pub enum TerminalInputResolution {
    Submit(String),
    Dismiss,
    Cancelled,
}

pub struct TerminalInputHooks {
    pub prompt_tx: std::sync::mpsc::Sender<TerminalNeedsInputPrompt>,
    pub resolution_rx: std::sync::mpsc::Receiver<TerminalInputResolution>,
}

pub fn register_all(reg: &ToolRegistry) {
    register_terminal(reg);
}

fn register_terminal(reg: &ToolRegistry) {
    const DOC_SOURCE: &str = "tools/prompts/terminal.md";
    let doc = include_str!("prompts/terminal.md").trim();
    let h: ToolHandler = Arc::new(run_terminal_command);
    reg.register(ToolEntry::new("terminal", DOC_SOURCE, "high", true, doc, h));
}

pub(crate) fn effective_terminal_cwd(
    ctx: &crate::session_ctx::SessionCtx,
    explicit: Option<PathBuf>,
    session_workspace: &str,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        // 规范化问环境：宿主 cwd 在宿主上 realpath，guest cwd 在容器里 realpath。
        let canon = ctx.io().canonicalize(&path).unwrap_or(path);
        return Ok(normalize_terminal_cwd(canon));
    }
    let trimmed = session_workspace.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        // headless/desktop：工作区是沙箱路径（`~/.pointer/...`），宿主上不存在，
        // 判定必须走 Environment，否则每次 terminal 都报"工作区不存在"。
        //
        // 三种失败必须分开报：环境没绑定 ≠ 沙箱里没这个路径 ≠ 宿主目录不存在。
        // 以前一律报「工作区目录无效或不存在」，把"漏绑定"藏成"路径不对"。
        let env = ctx.io_arc();
        if let Some(err) = crate::env::workspace_dir_error(Some(env.as_ref()), &p) {
            return Err(err);
        }
        return env
            .canonicalize(&p)
            .map(normalize_terminal_cwd)
            .map_err(|e| anyhow!("无法解析工作区路径: {e}"));
    }
    Err(anyhow!(
        "未设置工作区：terminal 不会使用进程 cwd 作为默认工作目录"
    ))
}

/// `canonicalize()` on Windows may return extended-length paths (`\\?\C:\...`).
/// `cmd.exe` rejects those as `WorkingDirectory` — strip before spawning shells.
#[cfg(windows)]
fn normalize_terminal_cwd(path: PathBuf) -> PathBuf {
    PathBuf::from(strip_windows_extended_path_prefix(
        path.display().to_string(),
    ))
}

#[cfg(not(windows))]
fn normalize_terminal_cwd(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
pub(crate) fn strip_windows_extended_path_prefix(path: String) -> String {
    const UNC_PREFIX: &str = "\\\\?\\UNC\\";
    if let Some(rest) = path.strip_prefix(UNC_PREFIX) {
        return format!("\\\\{rest}");
    }
    path.strip_prefix("\\\\?\\")
        .map(str::to_string)
        .unwrap_or(path)
}

/// 超时或需要强制结束时：在 Windows 上仅 `Child::kill` 往往只杀掉 shell（如 PowerShell），
/// 由其拉起的子进程会继续跑；用 `taskkill /T` 结束整棵进程树。
///
/// Unix 上 terminal 子进程被放进独立进程组（`configure_terminal_process_group`），
/// 因此对**进程组**发 `SIGKILL` 才能连同孙进程一起终止 —— `sh -lc` 会为管道、
/// 后台任务、常驻服务等 fork 出子进程，只杀 shell 会把它们变成孤儿。
pub(crate) fn kill_terminal_child_tree_best_effort(child: &mut std::process::Child) {
    crate::env::process::kill_tree(child);
}

/// `SIGKILL` 整个进程组。terminal 子进程是该组的组长（`process_group(0)` /
/// portable-pty 的 `setsid()`），所以 `pgid == pid`；组已消失时 `kill(2)` 返回
/// `ESRCH`，忽略即可。
#[cfg(unix)]
pub(crate) fn kill_unix_process_group(pid: u32) {
    crate::env::process::kill_group(pid);
}

/// 让 terminal 子进程成为独立进程组的组长，使取消/超时能一次终止整棵树
/// （见 `kill_terminal_child_tree_best_effort`）。
fn configure_terminal_process_group(cmd: &mut Command) {
    crate::env::process::configure_process_group(cmd);
}

fn run_terminal_command(
    ctx: &crate::session_ctx::SessionCtx,
    args: serde_json::Value,
) -> Result<String> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("缺少 command"))?;
    let session_workspace = crate::tools::file::workspace_root_from_ctx(ctx);
    let cwd = effective_terminal_cwd(
        ctx,
        parse_terminal_cwd(ctx, args.get("cwd"))?,
        &session_workspace,
    )?;
    let max_output_bytes = resolve_max_output_bytes(&args);
    let (shell, _) = terminal_shell_command(&command);
    let env_files = resolve_terminal_env_files(ctx, &args, Some(cwd.as_path()))?;

    let r = run_terminal_command_streaming(
        ctx,
        args,
        session_workspace,
        |_| {},
        None,
        None,
        None,
        None,
    )?;

    let conversation_id = crate::tools::context::current_tool_context()
        .map(|ctx| ctx.conversation_id().to_string())
        .unwrap_or_default();
    let visible_cwd =
        crate::media::store::model_visible_path(&conversation_id, &cwd.display().to_string())
            .unwrap_or_else(|error| {
                log::warn!("terminal: cwd not in session: {error:#}");
                String::new()
            });
    let visible_env_files: Vec<String> = env_files
        .iter()
        .filter_map(
            |path| match crate::media::store::model_visible_path(&conversation_id, path) {
                Ok(visible) => Some(visible),
                Err(error) => {
                    log::warn!("terminal: env file not in session: {error:#}");
                    None
                }
            },
        )
        .collect();

    Ok(serde_json::json!({
        "command": command.as_str(),
        "cwd": visible_cwd,
        "envFiles": visible_env_files,
        "shell": shell,
        "exitCode": r.exit_code,
        "success": r.success,
        "timedOut": r.timed_out,
        "cancelled": r.cancelled,
        "runAborted": r.run_aborted,
        "needsInputLikely": r.needs_input_likely,
        "inputHint": r.input_hint,
        "inputClass": r.input_class,
        "agentRetryForbidden": r.agent_retry_forbidden,
        "userInputProvided": r.user_input_provided,
        "inputDismissed": r.input_dismissed,
        "durationMs": r.duration_ms,
        "stdout": r.stdout,
        "stderr": r.stderr,
        "stdoutTruncated": r.stdout_truncated,
        "stderrTruncated": r.stderr_truncated,
        "maxOutputBytes": max_output_bytes
    })
    .to_string())
}

pub struct TerminalStreamingResult {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    /// User stopped the assistant turn (or equivalent cancel token fired).
    pub cancelled: bool,
    /// Host requested abort of this terminal run only (conversation still active).
    pub run_aborted: bool,
    /// User denied OS elevation (UAC / admin password / polkit).
    pub elevation_denied: bool,
    pub needs_input_likely: bool,
    pub input_hint: Option<String>,
    pub input_class: InputClass,
    pub agent_retry_forbidden: bool,
    pub user_input_provided: bool,
    pub input_dismissed: bool,
    pub waited_for_input_ms: u64,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Run a terminal command with optional cooperative cancel.
/// - `cancel`: whole turn stopped (e.g. user "stop generation").
/// - `run_abort`: only this subprocess should stop (`Arc<AtomicBool>` set by host).
/// - `input_hooks`: UI popup path for interactive stdin (streaming dispatch only).
// 参数多是因为「显式上下文 + 流式回调 + 三种取消/输入通道」各自独立；收进结构体
// 只是把同一个调用点搬进结构体字面量，可读性不会更好。
#[allow(clippy::too_many_arguments)]
pub fn run_terminal_command_streaming(
    ctx: &crate::session_ctx::SessionCtx,
    args: serde_json::Value,
    session_workspace: String,
    on_output: impl Fn(&str) + Send,
    cancel: Option<CancellationToken>,
    run_abort: Option<Arc<AtomicBool>>,
    input_hooks: Option<TerminalInputHooks>,
    session_user_id: Option<&str>,
) -> Result<TerminalStreamingResult> {
    // Server-only optional guard (pointer-server.toml). Desktop leaves this off.
    // Workspace Console PTY is a separate path and is never checked here.
    if crate::server_config::forbid_session_user_id_in_terminal() {
        reject_session_user_id_keyword_in_terminal_args(&args)?;
    }

    // 宿主本地档位不提供提权：原样拒绝。容器档位（Headless / Desktop）不在这里
    // 早退——命令在下面包成容器内 `sudo`，复用整套沙箱执行路径。
    let active_env = ctx.io_arc();
    let elevated = terminal_requests_elevation(&args);
    if elevated && active_env.kind() == crate::env::EnvKind::Local {
        return run_terminal_command_elevated(
            args,
            session_workspace,
            on_output,
            cancel,
            run_abort,
            session_user_id,
        );
    }

    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("缺少 command"))?;
    // 闸门判的是**有没有交互通道**，不是「命令里有没有 ssh」：
    // 没有 input_hooks（服务端 / 控制台 / 无 UI 的调用）时没人能输密码，提前拒绝；
    // 有通道就往下走 PTY + 提示弹框（Local 用宿主 portable_pty，容器用 env 的 pty）。
    if input_hooks.is_none() && super::terminal_ssh::wants_interactive_ssh(command) {
        warn!("terminal: interactive ssh without an input channel; rejected");
        return Err(anyhow!(
            "终端没有可用的交互输入通道，无法输入 SSH 密码。请改用密钥并加 `-o BatchMode=yes` 重试，例如：`ssh -o BatchMode=yes -i ~/.ssh/id_ed25519 user@host`"
        ));
    }
    let cwd = effective_terminal_cwd(
        ctx,
        parse_terminal_cwd(ctx, args.get("cwd"))?,
        &session_workspace,
    )?;
    let timeout_ms = resolve_timeout_ms(&args);
    let wall_cap_ms = resolve_max_wall_ms(&args);
    let max_output_bytes = resolve_max_output_bytes(&args);
    let wait_for_input_ms = args
        .get("waitForInputMs")
        .and_then(|v| v.as_u64())
        .unwrap_or(TERMINAL_DEFAULT_WAIT_FOR_INPUT_MS)
        .clamp(1_000, TERMINAL_MAX_WAIT_FOR_INPUT_MS);
    info!(
        "terminal: cwd={} max_output_bytes={}",
        cwd.display(),
        max_output_bytes
    );

    // headless/desktop 档位：命令在环境内执行，不经宿主 shell / PTY。
    // 宿主 spawn 会把命令跑在本机（工作区在沙箱里根本不存在）。
    // 超时语义与 Local 对齐：timeoutMs = 空闲无输出；maxWall = 墙钟上限。
    // 旧路径把 timeoutMs 塞进 ExecOptions.timeout（墙钟），静默长命令 30s 就被杀。
    if active_env.kind() != crate::env::EnvKind::Local {
        // 容器档位 elevated：镜像给 pointer 配了免密 sudo，命令在容器内提权执行，
        // 不弹宿主授权、不碰宿主进程；后续 PTY / 管道 / 超时 / 取消 / 输出全部复用。
        // PTY 判定看原始命令：包装后的前缀是 `sudo -n`，会命中 `command_wants_pty`，
        // 让 `apt-get install` 这类非交互命令无故走 PTY（合并 stderr、改行尾）。
        let wants_pty = command_wants_pty(command);
        let elevated_command;
        let command: &str = if elevated {
            info!("terminal: elevated via container sudo");
            elevated_command = wrap_container_elevated_command(command);
            &elevated_command
        } else {
            command
        };
        // 自愈在数据面出口（`EnvdBackedEnv`）统一做：这里只负责把命令跑起来。
        // 工具层不再判断「要不要再来一次」——流中断本来就不能重放。
        //
        // 交互式命令（ssh / sudo / expect）且有输入通道时，容器里也开 PTY：
        // 输出喂给提示识别，密码经 `PtyHandle::write` 写回。PTY 打不开就退回
        // 管道分支，命令照跑（只是没有弹框）。
        if let Some(hooks) = input_hooks.as_ref().filter(|_| wants_pty) {
            // 只有「开 PTY」失败才回落管道；开起来之后的错误直接上抛，
            // 避免同一条命令被跑第二次。
            match open_sandbox_pty(
                ctx,
                active_env.as_ref(),
                command,
                &cwd,
                &args,
                session_user_id,
            ) {
                Ok(handle) => {
                    return run_sandbox_pty_loop(
                        handle.as_ref(),
                        command,
                        &args,
                        timeout_ms,
                        wall_cap_ms,
                        max_output_bytes,
                        cancel,
                        run_abort,
                        &on_output,
                        hooks,
                        wait_for_input_ms,
                    );
                }
                Err(err) => {
                    warn!("sandbox terminal pty: open failed, falling back to pipe: {err:#}");
                    // PTY 打不开 = ssh 没有可写的终端。这时改用 file 投递：
                    // 先把口令要过来，再把 SSH_ASKPASS 那套环境带给管道分支。
                    if super::terminal_ssh::wants_interactive_ssh(command) {
                        match prefetch_sandbox_ssh_secret(
                            &active_env,
                            hooks,
                            command,
                            wait_for_input_ms,
                            cancel.as_ref(),
                            run_abort.as_ref(),
                        )? {
                            SandboxSecretOutcome::Declined {
                                cancelled: was_cancelled,
                                waited_ms,
                            } => {
                                return Ok(sandbox_secret_declined_result(
                                    was_cancelled,
                                    waited_ms,
                                    &on_output,
                                ));
                            }
                            SandboxSecretOutcome::Prepared {
                                guard,
                                env_pairs,
                                waited_ms,
                            } => {
                                let result = run_sandbox_terminal_streaming(
                                    ctx,
                                    active_env.as_ref(),
                                    command,
                                    &cwd,
                                    &args,
                                    session_user_id,
                                    timeout_ms,
                                    wall_cap_ms,
                                    max_output_bytes,
                                    cancel,
                                    run_abort,
                                    &on_output,
                                    &env_pairs,
                                );
                                // 子进程已经退出，helper 与口令文件可以回收了。
                                drop(guard);
                                let mut result = result?;
                                result.needs_input_likely = true;
                                result.input_hint = Some("SSH password".to_string());
                                result.input_class = InputClass::Secret;
                                result.agent_retry_forbidden =
                                    agent_retry_forbidden(InputClass::Secret);
                                result.user_input_provided = true;
                                result.waited_for_input_ms = waited_ms;
                                return Ok(result);
                            }
                        }
                    }
                }
            }
        }
        return run_sandbox_terminal_streaming(
            ctx,
            active_env.as_ref(),
            command,
            &cwd,
            &args,
            session_user_id,
            timeout_ms,
            wall_cap_ms,
            max_output_bytes,
            cancel,
            run_abort,
            &on_output,
            &[],
        );
    }

    let env_file_paths = resolve_terminal_env_files(ctx, &args, Some(cwd.as_path()))?;

    // 只在 Host 档位刷新进程 PATH：headless/desktop 的命令跑在环境里，
    // 宿主 PATH 与它无关（Windows 注册表刷新是进程级副作用）。
    if active_env.kind() == crate::env::EnvKind::Local {
        crate::shell_env::refresh_process_path_from_registry();
    }

    let paths: Vec<PathBuf> = env_file_paths.iter().map(PathBuf::from).collect();
    let stdin_text = args
        .get("stdin")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let use_pty = input_hooks.is_some() && command_wants_pty(command);
    let (tx, rx) = mpsc::channel::<TerminalPipeChunk>();
    let mut input_sink: Option<TerminalInputSink> = None;
    let mut stdin_piped = false;
    #[cfg(unix)]
    let mut askpass_guard: Option<super::terminal_secret::SecretGuard> = None;
    #[cfg(not(unix))]
    let ssh_askpass_active = false;
    #[cfg(unix)]
    let mut ssh_askpass_active = false;

    let mut using_pty = false;

    let pty_spawn = if use_pty {
        // askpass 桥要在命令启动前就建好（此时还没有口令）：helper + socket 先落地，
        // 口令等弹框之后由下面的循环写进 socket。
        #[cfg(unix)]
        if let Some(guard) = try_create_ssh_askpass(command, input_hooks.is_some(), &active_env) {
            askpass_guard = Some(guard);
            ssh_askpass_active = true;
            info!("terminal askpass: enabled for OpenSSH PTY session");
        }

        // 环境注入沿用管道分支的整套规则（env 文件 / 会话键 / UTF-8 locale），
        // 再补 TERM 与 askpass。没走 askpass 时清掉继承来的 SSH_ASKPASS，
        // 免得 sudo / expect 的 PTY 会话顺手用了父进程的口令助手。
        #[cfg(unix)]
        let askpass_pairs = askpass_guard.as_ref().map(|guard| guard.env_pairs());
        #[cfg(not(unix))]
        let askpass_pairs: Option<&[(String, String)]> = None;
        let pty_env = local_pty_env(ctx.io(), &paths, session_user_id, askpass_pairs);

        // 尺寸与旧实现一致（80x24）；cwd / HOME / 路径表校验交给环境自己做。
        let spec = crate::env::PtySpec {
            argv: shell_argv(command),
            cwd: Some(cwd.clone()),
            env: pty_env,
            cols: 80,
            rows: 24,
        };
        match active_env.pty_open(spec) {
            Ok(handle) => {
                let handle: Arc<dyn crate::env::PtyHandle> = Arc::from(handle);
                match handle.take_reader() {
                    Ok(reader) => {
                        let pty_rx = spawn_pty_text_pump(reader);
                        let tx_bridge = tx.clone();
                        thread::spawn(move || {
                            while let Ok(text) = pty_rx.recv() {
                                let _ = tx_bridge.send(TerminalPipeChunk {
                                    pipe: TerminalPipe::Stdout,
                                    text,
                                });
                            }
                        });
                        input_sink = Some(TerminalInputSink::Pty(Box::new(EnvPtySink::new(
                            handle.clone(),
                        ))));
                        stdin_piped = true;
                        using_pty = true;
                        Some(ActiveChild::EnvPty(Some(handle)))
                    }
                    Err(e) => {
                        // PTY 已经起来了却拿不到输出流：先杀掉再回落管道，别留孤儿进程。
                        warn!("terminal pty: reader failed, falling back to pipe: {e:#}");
                        let _ = handle.kill();
                        #[cfg(unix)]
                        {
                            askpass_guard = None;
                            ssh_askpass_active = false;
                        }
                        None
                    }
                }
            }
            Err(e) => {
                warn!("terminal pty: spawn failed, falling back to pipe: {e:#}");
                #[cfg(unix)]
                {
                    askpass_guard = None;
                    ssh_askpass_active = false;
                }
                None
            }
        }
    } else {
        None
    };

    let mut child = if let Some(pty_child) = pty_spawn {
        pty_child
    } else {
        let want_stdin_pipe = stdin_text.is_some();
        let (_shell, mut cmd) = terminal_shell_command(command);
        cmd.current_dir(&cwd);
        configure_terminal_process_group(&mut cmd);
        apply_supplemental_env_files_for(Some(ctx.io()), &mut cmd, &paths, session_user_id);
        stdin_piped = want_stdin_pipe;
        cmd.stdin(if want_stdin_pipe {
            Stdio::piped()
        } else {
            Stdio::inherit()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        #[cfg(unix)]
        {
            askpass_guard =
                try_setup_ssh_askpass(command, input_hooks.is_some(), &active_env, &mut cmd);
            ssh_askpass_active = askpass_guard.is_some();
        }
        let mut process = cmd.spawn().map_err(|e| anyhow!("启动终端命令失败: {e}"))?;
        if want_stdin_pipe {
            if let Some(stdin) = process.stdin.take() {
                input_sink = Some(TerminalInputSink::Pipe(stdin));
            }
        }
        let stdout_pipe = process
            .stdout
            .take()
            .ok_or_else(|| anyhow!("无法获取 stdout"))?;
        let stderr_pipe = process
            .stderr
            .take()
            .ok_or_else(|| anyhow!("无法获取 stderr"))?;
        spawn_pipe_reader(stdout_pipe, TerminalPipe::Stdout, tx.clone());
        spawn_pipe_reader(stderr_pipe, TerminalPipe::Stderr, tx);
        ActiveChild::Process(Some(process))
    };

    if let Some(text) = stdin_text {
        if let Some(sink) = input_sink.as_mut() {
            sink.write_line(text, true)?;
        }
    }

    let started = Instant::now();
    let mut last_output_at = started;
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut run_aborted = false;
    let mut needs_input_likely = false;
    let mut input_hint: Option<String> = None;
    let mut input_class = InputClass::Normal;
    let mut user_input_provided = false;
    let mut input_dismissed = false;
    let mut waited_for_input_ms: u64 = 0;
    let mut last_secret_submitted: Option<String> = None;
    // 已经答过的那段输出长度：同一段输出不再反复弹框（与容器循环的 `answered_len` 同义）。
    let mut answered_len: usize = 0;
    // 第一次看到 Secret 提示的时刻：askpass 让路窗口从这里开始算。
    let mut secret_prompt_since: Option<Instant> = None;
    let mut askpass_fallback_warned = false;

    let status = 'main: loop {
        while let Ok(chunk) = rx.try_recv() {
            last_output_at = Instant::now();
            // 有新输出就是新的提示上下文：让路窗口重新计时。
            secret_prompt_since = None;
            on_output(&chunk.text);
            match chunk.pipe {
                TerminalPipe::Stdout => stdout_buf.push_str(&chunk.text),
                TerminalPipe::Stderr => stderr_buf.push_str(&chunk.text),
            }
        }

        if let Some(status) = child.try_wait()? {
            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
            if !status.success() {
                let code = status.code().unwrap_or(-1);
                on_output(&format!("\n进程退出，退出码: {code}\n"));
            }
            break status;
        }

        if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            cancelled = true;
            warn!("terminal: session cancelled; killing child process tree");
            child.kill_best_effort();
            let status = child.wait()?;
            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
            on_output("\n进程已因会话取消被终止\n");
            break status;
        }

        if run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
            run_aborted = true;
            warn!("terminal: run-only abort; killing child process tree");
            child.kill_best_effort();
            let status = child.wait()?;
            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
            on_output("\n进程已由宿主仅终止当前终端命令\n");
            break status;
        }

        #[cfg(unix)]
        if let Some(ref guard) = askpass_guard {
            if let Some(askpass_stream) = guard.try_accept_askpass_connection() {
                // socket 已经连上：走 askpass 通道，启发式让路窗口作废。
                secret_prompt_since = None;
                needs_input_likely = true;
                input_class = InputClass::Secret;
                input_hint = Some("SSH password".to_string());
                if let Some(hooks) = &input_hooks {
                    info!("terminal: SSH_ASKPASS connected; waiting for password in modal");
                    let wait_started = Instant::now();
                    let wait_deadline = wait_started + Duration::from_millis(wait_for_input_ms);
                    let combined = format!("{}{}", stdout_buf, stderr_buf);
                    let wait_prompt = TerminalNeedsInputPrompt {
                        request_id: uuid::Uuid::new_v4().to_string(),
                        command: command.to_string(),
                        output_context: input_context_snippet(&combined),
                        input_hint: Some("SSH password".to_string()),
                        input_class: InputClass::Secret,
                        wait_for_input_ms,
                    };
                    if hooks.prompt_tx.send(wait_prompt).is_err() {
                        warn!("terminal: askpass prompt channel closed");
                    }

                    let mut askpass_stream = Some(askpass_stream);

                    loop {
                        while let Ok(chunk) = rx.try_recv() {
                            on_output(&chunk.text);
                            match chunk.pipe {
                                TerminalPipe::Stdout => stdout_buf.push_str(&chunk.text),
                                TerminalPipe::Stderr => stderr_buf.push_str(&chunk.text),
                            }
                        }

                        if let Some(status) = child.try_wait()? {
                            waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            break 'main status;
                        }

                        if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                            cancelled = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\n进程已因会话取消被终止\n");
                            break 'main status;
                        }

                        if run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
                            run_aborted = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\n进程已由宿主仅终止当前终端命令\n");
                            break 'main status;
                        }

                        match hooks.resolution_rx.recv_timeout(Duration::from_millis(200)) {
                            Ok(TerminalInputResolution::Submit(text)) => {
                                user_input_provided = true;
                                last_secret_submitted = Some(text.clone());
                                if let Some(stream) = askpass_stream.take() {
                                    if let Err(e) = deliver_askpass_password(stream, &text) {
                                        warn!("terminal: askpass password delivery failed: {e:#}");
                                    }
                                }
                                // 这段输出已经答过了：同一个提示不再弹第二次。
                                answered_len = stdout_buf.len() + stderr_buf.len();
                                waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                                last_output_at = Instant::now();
                                continue 'main;
                            }
                            Ok(TerminalInputResolution::Dismiss) => {
                                input_dismissed = true;
                                timed_out = true;
                                child.kill_best_effort();
                                let status = child.wait()?;
                                drain_pipe_chunks(
                                    &rx,
                                    &mut stdout_buf,
                                    &mut stderr_buf,
                                    &on_output,
                                );
                                on_output("\nSSH 密码输入已取消\n");
                                break 'main status;
                            }
                            Ok(TerminalInputResolution::Cancelled) => {
                                cancelled = true;
                                child.kill_best_effort();
                                let status = child.wait()?;
                                drain_pipe_chunks(
                                    &rx,
                                    &mut stdout_buf,
                                    &mut stderr_buf,
                                    &on_output,
                                );
                                on_output("\n进程已因会话取消被终止\n");
                                break 'main status;
                            }
                            Err(_) => {}
                        }

                        if Instant::now() >= wait_deadline {
                            input_dismissed = true;
                            timed_out = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\nSSH 密码输入超时，已终止执行\n");
                            break 'main status;
                        }

                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }

        if started.elapsed() >= Duration::from_millis(wall_cap_ms) {
            timed_out = true;
            child.kill_best_effort();
            let status = child.wait()?;
            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
            on_output("\n进程已超时（达到墙钟上限），已终止执行\n");
            break status;
        }

        // 本轮是否真的进入了提示框等待分支。空闲超时判断必须在提示检测外层之外，
        // 否则静默命令（输出长度始终为 0 == answered_len）永远进不来，timeoutMs 形同虚设。
        let mut prompt_modal_opened = false;
        if last_output_at.elapsed() >= Duration::from_millis(PROMPT_DETECT_IDLE_MS)
            && stdout_buf.len() + stderr_buf.len() != answered_len
        {
            let combined = format!("{}{}", stdout_buf, stderr_buf);
            let idle_ms = last_output_at.elapsed().as_millis() as u64;
            // Heuristic prompts (password:/y/n/…) after a short settle.
            // Do not proactively force an SSH password modal on first connect —
            // that path was too eager (key auth / hanging connects).
            // Unix: password/passphrase also arrives via SSH_ASKPASS (including PTY).
            // After the user already answered yes/no, fall back to a secret modal
            // when the PTY does not clearly echo password: (Windows / askpass miss).
            let mut prompt = detect_prompt_state(&combined, idle_ms);
            if !prompt.needs_input_likely && !ssh_askpass_active {
                if let Some(fallback) = post_interactive_ssh_secret_prompt(
                    command,
                    &combined,
                    idle_ms,
                    user_input_provided,
                ) {
                    info!("terminal: post-interactive SSH password modal (idle={idle_ms}ms)");
                    prompt = fallback;
                }
            }

            // askpass 让路窗口：走 askpass 的 ssh 不打印 `password:`，弹框由 socket 连接触发，
            // 所以窗口内把启发式 Secret 弹框让给 socket，避免同一个提示弹两次。
            // 窗口一过就说明 socket 不会来了（没有 python3 / OpenSSH 太老不认
            // SSH_ASKPASS_REQUIRE），回落启发式——否则用户永远等不到输入框、命令卡到超时。
            let askpass_defers = ssh_askpass_active
                && prompt.needs_input_likely
                && prompt.input_class == InputClass::Secret
                && match secret_prompt_since {
                    None => {
                        secret_prompt_since = Some(Instant::now());
                        true
                    }
                    Some(since) => {
                        if since.elapsed() < Duration::from_millis(askpass_grace_ms()) {
                            true
                        } else {
                            if !askpass_fallback_warned {
                                warn!(
                                    "terminal: askpass 未在 {}ms 内连上，回落终端提示框",
                                    askpass_grace_ms()
                                );
                                askpass_fallback_warned = true;
                            }
                            false
                        }
                    }
                };

            let open_heuristic_modal = prompt.needs_input_likely && !askpass_defers;
            prompt_modal_opened = open_heuristic_modal;

            if prompt.needs_input_likely {
                needs_input_likely = true;
                input_hint = prompt.input_hint.clone();
                input_class = prompt.input_class;
            }

            if open_heuristic_modal {
                if let Some(hooks) = &input_hooks {
                    info!(
                        "terminal: idle prompt detected; waiting for user input class={:?} stdin_piped={stdin_piped}",
                        prompt.input_class
                    );
                    let wait_started = Instant::now();
                    let wait_deadline = wait_started + Duration::from_millis(wait_for_input_ms);
                    let output_len_before_wait = stdout_buf.len() + stderr_buf.len();
                    let request_id = uuid::Uuid::new_v4().to_string();
                    let wait_prompt = TerminalNeedsInputPrompt {
                        request_id: request_id.clone(),
                        command: command.to_string(),
                        output_context: input_context_snippet(&combined),
                        input_hint: prompt.input_hint.clone(),
                        input_class: prompt.input_class,
                        wait_for_input_ms,
                    };
                    if hooks.prompt_tx.send(wait_prompt).is_err() {
                        warn!(
                            "terminal: input prompt channel closed; falling back to host TTY wait"
                        );
                    } else {
                        info!("terminal: input prompt queued request_id={request_id}");
                    }

                    loop {
                        while let Ok(chunk) = rx.try_recv() {
                            on_output(&chunk.text);
                            match chunk.pipe {
                                TerminalPipe::Stdout => stdout_buf.push_str(&chunk.text),
                                TerminalPipe::Stderr => stderr_buf.push_str(&chunk.text),
                            }
                        }

                        if let Some(status) = child.try_wait()? {
                            waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            break 'main status;
                        }

                        if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                            cancelled = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\n进程已因会话取消被终止\n");
                            break 'main status;
                        }

                        if run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
                            run_aborted = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\n进程已由宿主仅终止当前终端命令\n");
                            break 'main status;
                        }

                        // Host TTY: new output after the prompt usually means the user typed in the dev terminal.
                        if !stdin_piped {
                            let output_len_now = stdout_buf.len() + stderr_buf.len();
                            if output_len_now > output_len_before_wait {
                                waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                                last_output_at = Instant::now();
                                continue 'main;
                            }
                        }

                        match hooks.resolution_rx.recv_timeout(Duration::from_millis(200)) {
                            Ok(TerminalInputResolution::Submit(text)) => {
                                user_input_provided = true;
                                if prompt.input_class == InputClass::Secret {
                                    last_secret_submitted = Some(text.clone());
                                }
                                if stdin_piped {
                                    if let Some(sink) = input_sink.as_mut() {
                                        sink.write_line(&text, true)?;
                                    }
                                } else {
                                    warn!(
                                        "terminal: modal input ignored (host TTY inherit); use the dev terminal"
                                    );
                                }
                                // 这段输出已经答过了：同一个提示不再弹第二次。
                                answered_len = stdout_buf.len() + stderr_buf.len();
                                secret_prompt_since = None;
                                waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                                last_output_at = Instant::now();
                                continue 'main;
                            }
                            Ok(TerminalInputResolution::Dismiss) => {
                                input_dismissed = true;
                                timed_out = true;
                                child.kill_best_effort();
                                let status = child.wait()?;
                                drain_pipe_chunks(
                                    &rx,
                                    &mut stdout_buf,
                                    &mut stderr_buf,
                                    &on_output,
                                );
                                on_output("\n命令等待输入已取消\n");
                                break 'main status;
                            }
                            Ok(TerminalInputResolution::Cancelled) => {
                                cancelled = true;
                                child.kill_best_effort();
                                let status = child.wait()?;
                                drain_pipe_chunks(
                                    &rx,
                                    &mut stdout_buf,
                                    &mut stderr_buf,
                                    &on_output,
                                );
                                on_output("\n进程已因会话取消被终止\n");
                                break 'main status;
                            }
                            Err(_) => {}
                        }

                        if Instant::now() >= wait_deadline {
                            input_dismissed = true;
                            timed_out = true;
                            child.kill_best_effort();
                            let status = child.wait()?;
                            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
                            on_output("\n进程等待输入超时，已终止执行\n");
                            break 'main status;
                        }

                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }

        // 空闲超时放在提示检测外层：静默命令没有新输出、也进不了提示检测分支，
        // 必须在主循环顶层按 timeout_ms 收掉（PTY / askpass 仍由各自分支负责）。
        if !prompt_modal_opened
            && last_output_at.elapsed() >= Duration::from_millis(timeout_ms)
            && !using_pty
            && !ssh_askpass_active
        {
            timed_out = true;
            child.kill_best_effort();
            let status = child.wait()?;
            drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);
            on_output("\n进程已超时（长时间无输出），已终止执行\n");
            break status;
        }

        thread::sleep(Duration::from_millis(50));
    };

    drain_pipe_chunks(&rx, &mut stdout_buf, &mut stderr_buf, &on_output);

    let duration_ms = started.elapsed().as_millis() as u64;
    if input_class == InputClass::Secret {
        if let Some(ref secret) = last_secret_submitted {
            stdout_buf = scrub_secret_echo(&stdout_buf, secret);
            stderr_buf = scrub_secret_echo(&stderr_buf, secret);
        }
    }
    let (stdout, stdout_truncated) = truncate_output(stdout_buf.as_bytes(), max_output_bytes);
    let (stderr, stderr_truncated) = truncate_output(stderr_buf.as_bytes(), max_output_bytes);
    let agent_retry_forbidden = agent_retry_forbidden(input_class);

    Ok(TerminalStreamingResult {
        exit_code: status.code(),
        success: status.success() && !timed_out && !cancelled && !run_aborted,
        timed_out,
        cancelled,
        run_aborted,
        elevation_denied: false,
        needs_input_likely,
        input_hint,
        input_class,
        agent_retry_forbidden,
        user_input_provided,
        input_dismissed,
        waited_for_input_ms,
        duration_ms,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

#[derive(Clone, Copy)]
enum TerminalPipe {
    Stdout,
    Stderr,
}

struct TerminalPipeChunk {
    pipe: TerminalPipe,
    text: String,
}

struct TerminalPipeReaderState {
    carry: Vec<u8>,
}

impl TerminalPipeReaderState {
    fn push(&mut self, chunk: &[u8]) -> String {
        crate::windows_shell_encoding::decode_utf8_stream(&mut self.carry, chunk)
    }

    fn finish(&mut self) -> String {
        crate::windows_shell_encoding::decode_utf8_finish(&mut self.carry)
    }
}

/// 清掉继承来的 askpass：sudo / expect 的 PTY 会话不该顺手用父进程的口令助手。
fn clear_inherited_askpass(env: &mut Vec<(String, String)>) {
    env.push(("SSH_ASKPASS".to_string(), String::new()));
    env.push(("SSH_ASKPASS_REQUIRE".to_string(), String::new()));
}

/// Local 档位 PTY 的子进程环境。
///
/// 与管道分支同源（`build_terminal_child_environment_for`：宿主变量 + env 文件 +
/// 会话键 + UTF-8 locale），再叠 askpass 与 `TERM`。没有 askpass 时清空继承的
/// `SSH_ASKPASS*`，否则 `sudo` / `expect` 的 PTY 会话会用到父进程的口令助手。
fn local_pty_env(
    env: &dyn crate::env::Environment,
    env_files: &[PathBuf],
    session_user_id: Option<&str>,
    askpass_pairs: Option<&[(String, String)]>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        build_terminal_child_environment_for(Some(env), env_files, session_user_id)
            .into_iter()
            .collect();
    match askpass_pairs {
        Some(pairs) => out.extend(pairs.iter().cloned()),
        None => clear_inherited_askpass(&mut out),
    }
    out.push(("TERM".to_string(), "xterm-256color".to_string()));
    out
}

fn spawn_pipe_reader<R>(reader: R, pipe: TerminalPipe, tx: mpsc::Sender<TerminalPipeChunk>)
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut reader = reader;
        let mut state = TerminalPipeReaderState { carry: Vec::new() };
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let text = state.push(&buf[..n]);
                    if !text.is_empty() {
                        let _ = tx.send(TerminalPipeChunk { pipe, text });
                    }
                }
                Err(e) => {
                    warn!("terminal: pipe read failed: {e}");
                    break;
                }
            }
        }
        let tail = state.finish();
        if !tail.is_empty() {
            let _ = tx.send(TerminalPipeChunk { pipe, text: tail });
        }
    });
}

fn drain_pipe_chunks(
    rx: &mpsc::Receiver<TerminalPipeChunk>,
    stdout_buf: &mut String,
    stderr_buf: &mut String,
    on_output: &impl Fn(&str),
) {
    while let Ok(chunk) = rx.try_recv() {
        on_output(&chunk.text);
        match chunk.pipe {
            TerminalPipe::Stdout => stdout_buf.push_str(&chunk.text),
            TerminalPipe::Stderr => stderr_buf.push_str(&chunk.text),
        }
    }
}

fn workspace_root_dir(ctx: &crate::session_ctx::SessionCtx) -> Option<PathBuf> {
    let workspace = crate::tools::file::workspace_root_from_ctx(ctx);
    let trimmed = workspace.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

pub(crate) fn resolve_terminal_env_files(
    ctx: &crate::session_ctx::SessionCtx,
    args: &serde_json::Value,
    cwd: Option<&Path>,
) -> Result<Vec<String>> {
    let raw_paths = parse_env_file_args(args);
    if raw_paths.is_empty() {
        return Ok(default_user_env_file(Some(ctx.io()))
            .map(|p| vec![p.display().to_string()])
            .unwrap_or_default());
    }
    let workspace = workspace_root_dir(ctx);
    let mut resolved = Vec::new();
    for raw in raw_paths {
        let path = resolve_env_file_path(&raw, cwd, workspace.as_deref())?;
        let display = path.display().to_string();
        if !resolved.contains(&display) {
            resolved.push(display);
        }
    }
    Ok(resolved)
}

pub(crate) fn parse_terminal_cwd(
    ctx: &crate::session_ctx::SessionCtx,
    value: Option<&serde_json::Value>,
) -> Result<Option<PathBuf>> {
    let Some(raw) = value.and_then(|v| v.as_str()).map(str::trim) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(raw);
    // 容器档位下 `cwd` 是 guest 路径（`~/.pointer/...`）：宿主 `exists()` / `is_dir()`
    // 恒 false，显式 cwd 会被判成「不存在」。判定只问分发点给出的会话环境，
    // 不回落宿主文件系统。
    let exists = ctx.io().exists(&path);
    let is_dir = ctx.io().metadata(&path).map(|m| m.is_dir).unwrap_or(false);
    if !exists {
        return Err(anyhow!("cwd 不存在: {raw}"));
    }
    if !is_dir {
        return Err(anyhow!("cwd 不是目录: {raw}"));
    }
    Ok(Some(path))
}

/// Split a Windows command tail into argv tokens (handles `"…"` and `'…'`).
#[cfg(windows)]
fn split_windows_command_line(s: &str) -> Vec<String> {
    let s = s.trim();
    if s.is_empty() {
        return Vec::new();
    }
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if !in_single => {
                in_double = !in_double;
            }
            '\'' if !in_double => {
                in_single = !in_single;
            }
            ' ' | '\t' if !in_double && !in_single => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

/// When the model prefixes with `powershell` / `pwsh`, spawn that executable directly.
#[cfg(windows)]
pub(crate) fn parse_direct_powershell_invocation(
    command: &str,
) -> Option<(&'static str, Vec<String>)> {
    let trimmed = command.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (exe, rest) = if lower.starts_with("pwsh.exe") {
        ("pwsh.exe", trimmed.get("pwsh.exe".len()..)?.trim_start())
    } else if lower.starts_with("pwsh ") || lower.starts_with("pwsh/") {
        ("pwsh.exe", trimmed.get(4..)?.trim_start())
    } else if lower.starts_with("powershell.exe") {
        (
            "powershell.exe",
            trimmed.get("powershell.exe".len()..)?.trim_start(),
        )
    } else if lower.starts_with("powershell ") || lower.starts_with("powershell/") {
        ("powershell.exe", trimmed.get(11..)?.trim_start())
    } else {
        return None;
    };
    let args = split_windows_command_line(rest);
    Some((exe, args))
}

/// Strip one pair of matching outer quotes from a `/c` argument string.
#[cfg(windows)]
fn strip_cmd_c_argument_quotes(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 {
        let open = s.as_bytes()[0];
        let close = s.as_bytes()[s.len() - 1];
        if (open == b'"' && close == b'"') || (open == b'\'' && close == b'\'') {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

/// When the model already prefixes with `cmd` / `cmd.exe`, spawn **one** `cmd.exe` process.
#[cfg(windows)]
pub(crate) fn parse_direct_cmd_invocation(command: &str) -> Option<(&'static str, String)> {
    let trimmed = command.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("cmd.exe") {
        trimmed.get(7..)?.trim_start()
    } else if lower.starts_with("cmd/") {
        trimmed.get(3..)?.trim_start()
    } else if lower.starts_with("cmd ") {
        trimmed.get(3..)?.trim_start()
    } else {
        return None;
    };
    let rest_lower = rest.to_ascii_lowercase();
    let (flag, script_start) = if rest_lower.starts_with("/c") {
        ("/C", rest.get(2..)?.trim_start())
    } else if rest_lower.starts_with("/k") {
        ("/K", rest.get(2..)?.trim_start())
    } else {
        return None;
    };
    Some((flag, strip_cmd_c_argument_quotes(script_start)))
}

/// True when `command` already invokes cmd or PowerShell at the start — legacy fallback via `cmd.exe /C`.
#[cfg(windows)]
pub(crate) fn windows_command_uses_explicit_shell(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "cmd ",
        "cmd.exe",
        "cmd/c",
        "cmd.exe/c",
        "powershell ",
        "powershell.exe",
        "pwsh ",
        "pwsh.exe",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

#[cfg(windows)]
fn terminal_shell_command(command: &str) -> (&'static str, Command) {
    use crate::windows_shell_encoding::{
        prefix_cmd_utf8_codepage, wrap_powershell_args_with_utf8, wrap_powershell_command,
    };

    if let Some((flag, script)) = parse_direct_cmd_invocation(command) {
        let mut cmd = crate::env::process::command("cmd.exe");
        cmd.arg(flag).arg(prefix_cmd_utf8_codepage(&script));
        return ("cmd.exe (direct /C)", cmd);
    }
    if let Some((exe, args)) = parse_direct_powershell_invocation(command) {
        let mut cmd = crate::env::process::command(exe);
        cmd.args(wrap_powershell_args_with_utf8(args));
        return ("powershell (direct)", cmd);
    }
    if windows_command_uses_explicit_shell(command) {
        let mut cmd = crate::env::process::command("cmd.exe");
        cmd.arg("/C").arg(prefix_cmd_utf8_codepage(command));
        return ("cmd.exe /C (explicit shell fallback)", cmd);
    }
    let mut cmd = crate::env::process::command("powershell");
    cmd.arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-Command")
        .arg(wrap_powershell_command(command));
    ("powershell -ExecutionPolicy Bypass -Command", cmd)
}

#[cfg(not(windows))]
fn terminal_shell_command(command: &str) -> (&'static str, Command) {
    let mut cmd = crate::env::process::command("sh");
    cmd.arg("-lc").arg(command);
    ("sh -lc", cmd)
}

/// Tool-call UI: timeout always fails; otherwise `Some(0)` ⇒ success.
pub fn terminal_stream_tool_status(r: &TerminalStreamingResult) -> (bool, Option<String>) {
    if r.agent_retry_forbidden && r.needs_input_likely && !r.user_input_provided {
        return (
            false,
            Some(
                "需要你在界面输入密码，Agent 不会也无法代填。请重新发起该命令或在弹窗中完成输入。"
                    .to_string(),
            ),
        );
    }
    if r.cancelled {
        return (false, Some("命令已因会话取消被终止".to_string()));
    }
    if r.run_aborted {
        return (
            false,
            Some("命令已由宿主终止（仅结束当前终端）".to_string()),
        );
    }
    if r.elevation_denied {
        return (false, Some("用户已拒绝系统提权".to_string()));
    }
    if r.timed_out {
        if r.needs_input_likely && !r.user_input_provided && !r.agent_retry_forbidden {
            return (
                false,
                Some(
                    "命令可能在等待输入。优先使用非交互参数，或通过 stdin 参数重试（仅非敏感输入）。"
                        .to_string(),
                ),
            );
        }
        return (false, Some("命令执行超时".to_string()));
    }
    if matches!(r.exit_code, Some(0)) {
        return (true, None);
    }
    let msg = match r.exit_code {
        Some(n) => format!("命令失败（退出码 {n}）"),
        None => "命令失败（无退出码）".to_string(),
    };
    (false, Some(msg))
}

/// JSON body returned to the model and stored on the host `terminal` row.
pub fn terminal_streaming_result_json(r: &TerminalStreamingResult) -> String {
    serde_json::json!({
        "exitCode": r.exit_code,
        "success": r.success,
        "timedOut": r.timed_out,
        "cancelled": r.cancelled,
        "runAborted": r.run_aborted,
        "elevationDenied": r.elevation_denied,
        "needsInputLikely": r.needs_input_likely,
        "inputHint": r.input_hint,
        "inputClass": r.input_class,
        "agentRetryForbidden": r.agent_retry_forbidden,
        "userInputProvided": r.user_input_provided,
        "inputDismissed": r.input_dismissed,
        "waitedForInputMs": r.waited_for_input_ms,
        "durationMs": r.duration_ms,
        "stdout": r.stdout,
        "stderr": r.stderr,
        "stdoutTruncated": r.stdout_truncated,
        "stderrTruncated": r.stderr_truncated,
    })
    .to_string()
}

/// Keep the **tail** of a stream when it exceeds `max_bytes` (test summaries, panic
/// locations, and exit lines sit at the end). Prefix a marker; skip UTF-8
/// continuation bytes so the slice does not split a codepoint.
pub(crate) fn truncate_output(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes {
        return (String::from_utf8_lossy(bytes).to_string(), false);
    }
    const MARKER: &str = "...[output truncated]\n";
    let keep = max_bytes.saturating_sub(MARKER.len()).max(1);
    let mut start = bytes.len().saturating_sub(keep);
    while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    let tail = String::from_utf8_lossy(&bytes[start..]);
    log::info!(
        "terminal: truncated stream from {} bytes to last {} bytes (utf8 start={start})",
        bytes.len(),
        bytes.len().saturating_sub(start)
    );
    (format!("{MARKER}{tail}"), true)
}

/// 容器档位的交互式终端：用**环境自己的 PTY** 跑命令，输出既转给 UI，
/// 也喂给提示识别；用户在弹框里输入的密码经 `PtyHandle::write` 写回 PTY。
///
/// 只有「有输入通道 + 命令需要交互」才走到这里（其余一律走管道分支，
/// 行为与之前完全一致）。`PtyHandle` 的读写都是 `&self`，所以整个循环只持
/// 一个不可变句柄，取消 / 超时直接 `kill`。
///
/// 本函数只负责「开一个 PTY 跑 `command`」；驱动逻辑在 [`run_sandbox_pty_loop`]。
///
/// 调用方拿到 `Err` 就退回管道分支；PTY 已经开起来之后出错不能再重跑命令
/// （那会执行两次），所以循环里的错误直接上抛。
fn open_sandbox_pty(
    ctx: &crate::session_ctx::SessionCtx,
    env: &dyn crate::env::Environment,
    command: &str,
    cwd: &Path,
    args: &serde_json::Value,
    session_user_id: Option<&str>,
) -> Result<Box<dyn crate::env::PtyHandle>> {
    let env_file_paths = resolve_terminal_env_files(ctx, args, Some(cwd))?;
    let paths: Vec<PathBuf> = env_file_paths.iter().map(PathBuf::from).collect();
    let spawn_env: Vec<(String, String)> =
        sandbox_terminal_env_overlays(Some(ctx.io()), &paths, session_user_id)
            .into_iter()
            .collect();
    // `/bin/sh -lc` 与管道分支一致：登录 shell 才拿得到镜像里配好的 PATH。
    let handle = env.pty_open(crate::env::PtySpec {
        argv: vec![
            "/bin/sh".to_string(),
            "-lc".to_string(),
            command.to_string(),
        ],
        cwd: Some(cwd.to_path_buf()),
        env: spawn_env,
        cols: 120,
        rows: 32,
    })?;
    info!("sandbox terminal pty: opened pty_id={}", handle.id());
    Ok(handle)
}

/// 预取结果：要么带着投递环境往下跑，要么用户没给口令。
enum SandboxSecretOutcome {
    Prepared {
        guard: SecretGuard,
        env_pairs: Vec<(String, String)>,
        waited_ms: u64,
    },
    Declined {
        cancelled: bool,
        waited_ms: u64,
    },
}

/// 容器里 PTY 打不开时的兜底：先弹框要口令，再用 file 投递把它交给 ssh。
///
/// 此刻还没有任何输出可参考，所以 `output_context` 留空；口令文件由 helper 轮询
/// 等待，晚到也不会丢（见 [`super::terminal_secret`] 的 helper 脚本）。
fn prefetch_sandbox_ssh_secret(
    env: &Arc<dyn crate::env::Environment>,
    hooks: &TerminalInputHooks,
    command: &str,
    wait_for_input_ms: u64,
    cancel: Option<&CancellationToken>,
    run_abort: Option<&Arc<AtomicBool>>,
) -> Result<SandboxSecretOutcome> {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(wait_for_input_ms);
    let prompt = TerminalNeedsInputPrompt {
        request_id: uuid::Uuid::new_v4().to_string(),
        command: command.to_string(),
        output_context: None,
        input_hint: Some("SSH password".to_string()),
        input_class: InputClass::Secret,
        wait_for_input_ms,
    };
    if hooks.prompt_tx.send(prompt).is_err() {
        warn!("sandbox terminal: ssh password prompt channel closed");
    }
    loop {
        let waited_ms = started.elapsed().as_millis() as u64;
        if cancel.is_some_and(|c| c.is_cancelled())
            || run_abort.is_some_and(|a| a.load(Ordering::SeqCst))
        {
            return Ok(SandboxSecretOutcome::Declined {
                cancelled: true,
                waited_ms,
            });
        }
        match hooks.resolution_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(TerminalInputResolution::Submit(text)) => {
                let guard = FileSecretDelivery.prepare(env.clone(), &text)?;
                let env_pairs = guard.env_pairs().to_vec();
                info!("sandbox terminal: file askpass prepared before spawn");
                return Ok(SandboxSecretOutcome::Prepared {
                    guard,
                    env_pairs,
                    waited_ms,
                });
            }
            Ok(TerminalInputResolution::Dismiss) => {
                return Ok(SandboxSecretOutcome::Declined {
                    cancelled: false,
                    waited_ms,
                })
            }
            Ok(TerminalInputResolution::Cancelled) => {
                return Ok(SandboxSecretOutcome::Declined {
                    cancelled: true,
                    waited_ms,
                })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // 通道断了说明 UI 已经不在了，别再等。
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(SandboxSecretOutcome::Declined {
                    cancelled: true,
                    waited_ms,
                })
            }
        }
        if Instant::now() >= deadline {
            return Ok(SandboxSecretOutcome::Declined {
                cancelled: false,
                waited_ms,
            });
        }
    }
}

/// 用户没给口令（取消 / 关掉弹框 / 超时）：命令不跑，把原因带回去。
fn sandbox_secret_declined_result(
    cancelled: bool,
    waited_for_input_ms: u64,
    on_output: &dyn Fn(&str),
) -> TerminalStreamingResult {
    let notice = if cancelled {
        "\n进程已因会话取消被终止\n"
    } else {
        "\nSSH 密码输入已取消\n"
    };
    on_output(notice);
    TerminalStreamingResult {
        exit_code: None,
        success: false,
        timed_out: !cancelled,
        cancelled,
        run_aborted: false,
        elevation_denied: false,
        needs_input_likely: true,
        input_hint: Some("SSH password".to_string()),
        input_class: InputClass::Secret,
        agent_retry_forbidden: agent_retry_forbidden(InputClass::Secret),
        user_input_provided: false,
        input_dismissed: !cancelled,
        waited_for_input_ms,
        duration_ms: waited_for_input_ms,
        stdout: notice.trim_start_matches('\n').to_string(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

/// PTY 开好之后的驱动循环：泵输出、识别提示、等弹框结果、写回输入。
///
/// 单独拆出来是为了让单测能用假 `PtyHandle` 直接驱动「弹框 + 写回」这段。
#[allow(clippy::too_many_arguments)]
fn run_sandbox_pty_loop(
    handle: &dyn crate::env::PtyHandle,
    command: &str,
    args: &serde_json::Value,
    timeout_ms: u64,
    wall_cap_ms: u64,
    max_output_bytes: usize,
    cancel: Option<CancellationToken>,
    run_abort: Option<Arc<AtomicBool>>,
    on_output: &dyn Fn(&str),
    hooks: &TerminalInputHooks,
    wait_for_input_ms: u64,
) -> Result<TerminalStreamingResult> {
    let started = Instant::now();
    let mut reader = handle.take_reader()?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    if let Some(stdin) = args.get("stdin").and_then(|v| v.as_str()) {
        if !stdin.is_empty() {
            let mut data = stdin.as_bytes().to_vec();
            if !data.ends_with(b"\n") {
                data.push(b'\n');
            }
            if let Err(e) = handle.write(&data) {
                warn!("sandbox terminal pty: stdin write failed: {e:#}");
            }
        }
    }

    let mut last_output_at = started;
    let mut out_buf: Vec<u8> = Vec::new();
    let mut timed_out = false;
    let mut idle_timed_out = false;
    let mut cancelled = false;
    let mut run_aborted = false;
    let mut needs_input_likely = false;
    let mut input_hint: Option<String> = None;
    let mut input_class = InputClass::Normal;
    let mut user_input_provided = false;
    let mut input_dismissed = false;
    let mut waited_for_input_ms: u64 = 0;
    let mut last_secret_submitted: Option<String> = None;
    // 已经回答过的那段输出长度：同一段输出不再反复弹框。
    let mut answered_len: usize = 0;

    let exit_code = 'main: loop {
        while let Ok(chunk) = rx.try_recv() {
            last_output_at = Instant::now();
            let text = String::from_utf8_lossy(&chunk);
            on_output(&text);
            out_buf.extend_from_slice(&chunk);
            if out_buf.len() > max_output_bytes.saturating_mul(2) {
                // 只留工作缓冲；最终输出还要按 max_output_bytes 截尾。
                let drop = out_buf.len() - max_output_bytes;
                out_buf.drain(..drop);
                answered_len = answered_len.saturating_sub(drop);
            }
        }

        if let Some(code) = handle.try_wait()? {
            drain_pty_chunks(&rx, &mut out_buf, on_output);
            break code;
        }

        if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            cancelled = true;
            warn!("sandbox terminal pty: session cancelled; killing pty");
            let _ = handle.kill();
            drain_pty_chunks(&rx, &mut out_buf, on_output);
            on_output("\n进程已因会话取消被终止\n");
            break wait_pty_exit(handle);
        }

        if run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
            run_aborted = true;
            warn!("sandbox terminal pty: run-only abort; killing pty");
            let _ = handle.kill();
            drain_pty_chunks(&rx, &mut out_buf, on_output);
            on_output("\n进程已由宿主仅终止当前终端命令\n");
            break wait_pty_exit(handle);
        }

        if started.elapsed() >= Duration::from_millis(wall_cap_ms) {
            timed_out = true;
            let _ = handle.kill();
            drain_pty_chunks(&rx, &mut out_buf, on_output);
            on_output("\n进程已超时（达到墙钟上限），已终止执行\n");
            break wait_pty_exit(handle);
        }

        // 输出停住之后先看是不是在等输入（ssh 的 `password:` 之后本来就没输出），
        // 再判空闲超时——否则口令还没输就被 30s 空闲杀掉。
        let idle_ms = last_output_at.elapsed().as_millis() as u64;
        if idle_ms >= PROMPT_DETECT_IDLE_MS && out_buf.len() != answered_len {
            let combined = String::from_utf8_lossy(&out_buf).to_string();
            let prompt = detect_prompt_state(&combined, idle_ms);
            if prompt.needs_input_likely {
                needs_input_likely = true;
                input_hint = prompt.input_hint.clone();
                input_class = prompt.input_class;
                info!(
                    "sandbox terminal pty: prompt detected class={:?} idle_ms={idle_ms}",
                    prompt.input_class
                );
                let wait_started = Instant::now();
                let wait_deadline = wait_started + Duration::from_millis(wait_for_input_ms);
                let request_id = uuid::Uuid::new_v4().to_string();
                let wait_prompt = TerminalNeedsInputPrompt {
                    request_id: request_id.clone(),
                    command: command.to_string(),
                    output_context: input_context_snippet(&combined),
                    input_hint: prompt.input_hint.clone(),
                    input_class: prompt.input_class,
                    wait_for_input_ms,
                };
                if hooks.prompt_tx.send(wait_prompt).is_err() {
                    warn!("sandbox terminal pty: prompt channel closed");
                } else {
                    info!("sandbox terminal pty: input prompt queued request_id={request_id}");
                }
                // 这段输出已经问过用户了：弹框期间不再按空闲判超时，
                // 只在下面等 `resolution_rx`。
                loop {
                    while let Ok(chunk) = rx.try_recv() {
                        let text = String::from_utf8_lossy(&chunk);
                        on_output(&text);
                        out_buf.extend_from_slice(&chunk);
                    }

                    if let Some(code) = handle.try_wait()? {
                        waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                        break 'main code;
                    }

                    if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                        cancelled = true;
                        let _ = handle.kill();
                        on_output("\n进程已因会话取消被终止\n");
                        break 'main wait_pty_exit(handle);
                    }

                    if run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)) {
                        run_aborted = true;
                        let _ = handle.kill();
                        on_output("\n进程已由宿主仅终止当前终端命令\n");
                        break 'main wait_pty_exit(handle);
                    }

                    match hooks.resolution_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(TerminalInputResolution::Submit(text)) => {
                            user_input_provided = true;
                            if prompt.input_class == InputClass::Secret {
                                last_secret_submitted = Some(text.clone());
                            }
                            // PTY 行规程要换行才算提交。
                            let mut data = text.into_bytes();
                            if !data.ends_with(b"\n") {
                                data.push(b'\n');
                            }
                            let written = data.len();
                            match handle.write(&data) {
                                Ok(()) => {
                                    info!("sandbox terminal pty: input written back bytes={written}")
                                }
                                Err(e) => {
                                    warn!("sandbox terminal pty: write back failed: {e:#}")
                                }
                            }
                            waited_for_input_ms += wait_started.elapsed().as_millis() as u64;
                            last_output_at = Instant::now();
                            answered_len = out_buf.len();
                            continue 'main;
                        }
                        Ok(TerminalInputResolution::Dismiss) => {
                            input_dismissed = true;
                            timed_out = true;
                            let _ = handle.kill();
                            on_output("\n命令等待输入已取消\n");
                            break 'main wait_pty_exit(handle);
                        }
                        Ok(TerminalInputResolution::Cancelled) => {
                            cancelled = true;
                            let _ = handle.kill();
                            on_output("\n进程已因会话取消被终止\n");
                            break 'main wait_pty_exit(handle);
                        }
                        Err(_) => {}
                    }

                    if Instant::now() >= wait_deadline {
                        input_dismissed = true;
                        timed_out = true;
                        let _ = handle.kill();
                        on_output("\n命令等待输入超时，已终止执行\n");
                        break 'main wait_pty_exit(handle);
                    }

                    thread::sleep(Duration::from_millis(50));
                }
            }
        }

        if idle_ms >= timeout_ms.max(1) {
            timed_out = true;
            idle_timed_out = true;
            let _ = handle.kill();
            drain_pty_chunks(&rx, &mut out_buf, on_output);
            on_output("\n进程已超时（长时间无输出），已终止执行\n");
            break wait_pty_exit(handle);
        }

        thread::sleep(Duration::from_millis(50));
    };

    drain_pty_chunks(&rx, &mut out_buf, on_output);
    let duration_ms = started.elapsed().as_millis() as u64;
    let mut stdout = String::from_utf8_lossy(&out_buf).to_string();
    if input_class == InputClass::Secret {
        if let Some(ref secret) = last_secret_submitted {
            stdout = scrub_secret_echo(&stdout, secret);
        }
    }
    let (stdout, stdout_truncated) = truncate_output(stdout.as_bytes(), max_output_bytes);
    if timed_out {
        info!(
            "sandbox terminal pty: timed_out idle={idle_timed_out} duration_ms={duration_ms} timeout_ms={timeout_ms} wall_cap_ms={wall_cap_ms}"
        );
    }
    Ok(TerminalStreamingResult {
        exit_code: Some(exit_code),
        success: exit_code == 0 && !timed_out && !cancelled && !run_aborted,
        timed_out,
        cancelled,
        run_aborted,
        elevation_denied: false,
        needs_input_likely,
        input_hint,
        input_class,
        agent_retry_forbidden: agent_retry_forbidden(input_class),
        user_input_provided,
        input_dismissed,
        waited_for_input_ms,
        duration_ms,
        stdout,
        stderr: String::new(),
        stdout_truncated,
        stderr_truncated: false,
    })
}

/// 把 PTY 通道里剩下的输出收干净（进程已退出 / 已 kill 时调用）。
fn drain_pty_chunks(
    rx: &mpsc::Receiver<Vec<u8>>,
    out_buf: &mut Vec<u8>,
    on_output: &dyn Fn(&str),
) {
    while let Ok(chunk) = rx.try_recv() {
        if chunk.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(&chunk);
        on_output(&text);
        out_buf.extend_from_slice(&chunk);
    }
}

/// `kill` 之后等 PTY 进程真正退出：envd 侧状态回传有延迟，`try_wait` 可能
/// 先返回 `None`。最多等 2s，拿不到就用 -1（与管道分支的 `wait()` 失败一致）。
fn wait_pty_exit(handle: &dyn crate::env::PtyHandle) -> i32 {
    for _ in 0..100 {
        match handle.try_wait() {
            Ok(Some(code)) => return code,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    -1
}

/// Sandbox terminal with Local-aligned timeouts: idle `timeout_ms`, wall `wall_cap_ms`.
fn run_sandbox_terminal_streaming(
    ctx: &crate::session_ctx::SessionCtx,
    env: &dyn crate::env::Environment,
    command: &str,
    cwd: &Path,
    args: &serde_json::Value,
    session_user_id: Option<&str>,
    timeout_ms: u64,
    wall_cap_ms: u64,
    max_output_bytes: usize,
    cancel: Option<CancellationToken>,
    run_abort: Option<Arc<AtomicBool>>,
    on_output: &dyn Fn(&str),
    // 调用方额外注入的环境（目前只有 ssh 的 file 版 askpass）。
    extra_env: &[(String, String)],
) -> Result<TerminalStreamingResult> {
    let started = Instant::now();
    let cancel_flag = Arc::new(AtomicBool::new(
        cancel.as_ref().is_some_and(|c| c.is_cancelled())
            || run_abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst)),
    ));
    let watch_done = Arc::new(AtomicBool::new(false));
    if !cancel_flag.load(Ordering::SeqCst) {
        let flag = cancel_flag.clone();
        let done = watch_done.clone();
        let token = cancel.clone();
        let abort = run_abort.clone();
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) && !flag.load(Ordering::SeqCst) {
                if token.as_ref().is_some_and(|c| c.is_cancelled())
                    || abort.as_ref().is_some_and(|a| a.load(Ordering::SeqCst))
                {
                    flag.store(true, Ordering::SeqCst);
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });
    }

    let env_file_paths = resolve_terminal_env_files(ctx, args, Some(cwd))?;
    let paths: Vec<PathBuf> = env_file_paths.iter().map(PathBuf::from).collect();
    let overlays = sandbox_terminal_env_overlays(Some(ctx.io()), &paths, session_user_id);
    let mut spawn_env: Vec<(String, String)> = overlays.into_iter().collect();
    spawn_env.extend_from_slice(extra_env);
    let argv = vec![
        "/bin/sh".to_string(),
        "-lc".to_string(),
        command.to_string(),
    ];
    let mut child = env.spawn(
        &argv,
        crate::env::SpawnOptions {
            cwd: Some(cwd.to_path_buf()),
            env: spawn_env,
        },
    )?;

    if let Some(stdin) = args.get("stdin").and_then(|v| v.as_str()) {
        if !stdin.is_empty() {
            let mut data = stdin.as_bytes().to_vec();
            if !data.ends_with(b"\n") {
                data.push(b'\n');
            }
            if let Err(e) = child.write_all(&data) {
                warn!("sandbox terminal: stdin write failed: {e:#}");
            }
        }
    }
    if let Err(e) = child.close_stdin() {
        // One-shot commands still run without CloseStdin on some shims.
        warn!("sandbox terminal: close_stdin failed: {e:#}");
    }

    let mut reader = child.reader()?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut last_output_at = started;
    let mut out_buf = Vec::new();
    let mut timed_out = false;
    let mut idle_timed_out = false;
    let mut cancelled = false;
    let mut run_aborted = false;
    let exit_code;

    loop {
        while let Ok(chunk) = rx.try_recv() {
            if chunk.is_empty() {
                continue;
            }
            last_output_at = Instant::now();
            let text = String::from_utf8_lossy(&chunk);
            on_output(&text);
            out_buf.extend_from_slice(&chunk);
            if out_buf.len() > max_output_bytes.saturating_mul(2) {
                // Keep a bounded working buffer; final truncate still applies.
                let drop = out_buf.len() - max_output_bytes;
                out_buf.drain(..drop);
            }
        }

        if let Some(code) = child.try_wait()? {
            while let Ok(chunk) = rx.try_recv() {
                if !chunk.is_empty() {
                    let text = String::from_utf8_lossy(&chunk);
                    on_output(&text);
                    out_buf.extend_from_slice(&chunk);
                }
            }
            exit_code = code;
            break;
        }

        if cancel_flag.load(Ordering::SeqCst) {
            cancelled = cancel.as_ref().is_some_and(|c| c.is_cancelled());
            run_aborted = run_abort
                .as_ref()
                .is_some_and(|a| a.load(Ordering::SeqCst))
                && !cancelled;
            let _ = child.kill();
            exit_code = child.wait().unwrap_or(-1);
            on_output("\n进程已因会话取消被终止\n");
            break;
        }

        if started.elapsed() >= Duration::from_millis(wall_cap_ms) {
            timed_out = true;
            let _ = child.kill();
            exit_code = child.wait().unwrap_or(-1);
            on_output("\n进程已超时（达到墙钟上限），已终止执行\n");
            break;
        }

        if last_output_at.elapsed() >= Duration::from_millis(timeout_ms.max(1)) {
            timed_out = true;
            idle_timed_out = true;
            let _ = child.kill();
            exit_code = child.wait().unwrap_or(-1);
            on_output("\n进程已超时（长时间无输出），已终止执行\n");
            break;
        }

        thread::sleep(Duration::from_millis(50));
    }

    watch_done.store(true, Ordering::SeqCst);
    let (stdout, stdout_truncated) = truncate_output(&out_buf, max_output_bytes);
    let duration_ms = started.elapsed().as_millis() as u64;
    if timed_out {
        info!(
            "sandbox terminal: timed_out idle={idle_timed_out} duration_ms={duration_ms} timeout_ms={timeout_ms} wall_cap_ms={wall_cap_ms}"
        );
    }
    Ok(TerminalStreamingResult {
        exit_code: Some(exit_code),
        success: exit_code == 0 && !timed_out && !cancelled && !run_aborted,
        timed_out,
        cancelled,
        run_aborted,
        elevation_denied: false,
        needs_input_likely: false,
        input_hint: None,
        input_class: InputClass::Normal,
        agent_retry_forbidden: false,
        user_input_provided: false,
        input_dismissed: false,
        waited_for_input_ms: 0,
        duration_ms,
        stdout,
        stderr: String::new(),
        stdout_truncated,
        stderr_truncated: false,
    })
}

/// Host-injected identity. Agent `terminal` must not mention this name in
/// `command` / `stdin` (blocks `SESSION_USER_ID=…` overrides and related probes).
const TERMINAL_FORBIDDEN_SESSION_USER_ID_KEYWORD: &str = "SESSION_USER_ID";

fn reject_session_user_id_keyword_in_terminal_args(args: &serde_json::Value) -> Result<()> {
    let keyword = TERMINAL_FORBIDDEN_SESSION_USER_ID_KEYWORD;
    if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
        if command.contains(keyword) {
            warn!("terminal: rejected command containing {keyword}");
            bail!("terminal 命令不得包含 {keyword}；该变量由 Host 注入，禁止在命令中设置或改写");
        }
    }
    if let Some(stdin) = args.get("stdin").and_then(|v| v.as_str()) {
        if stdin.contains(keyword) {
            warn!("terminal: rejected stdin containing {keyword}");
            bail!("terminal stdin 不得包含 {keyword}；该变量由 Host 注入，禁止通过输入设置或改写");
        }
    }
    Ok(())
}

#[cfg(test)]
mod cwd_tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    #[test]
    fn rejects_session_user_id_keyword_in_command() {
        let err = reject_session_user_id_keyword_in_terminal_args(&serde_json::json!({
            "command": "SESSION_USER_ID=fanwei1 bash -c 'echo hi'"
        }))
        .unwrap_err();
        assert!(err.to_string().contains("SESSION_USER_ID"));
    }

    #[test]
    fn rejects_session_user_id_keyword_in_stdin() {
        let err = reject_session_user_id_keyword_in_terminal_args(&serde_json::json!({
            "command": "bash",
            "stdin": "export SESSION_USER_ID=other\n"
        }))
        .unwrap_err();
        assert!(err.to_string().contains("SESSION_USER_ID"));
    }

    #[test]
    fn truncate_output_keeps_tail_not_head() {
        let body = format!("{}FAILURE_AT_END", "x".repeat(80));
        let (out, truncated) = truncate_output(body.as_bytes(), 40);
        assert!(truncated);
        assert!(out.starts_with("...[output truncated]\n"));
        assert!(out.contains("FAILURE_AT_END"), "tail must be kept: {out}");
        assert!(
            !out.contains(&"x".repeat(40)),
            "head must be dropped: {out}"
        );
    }

    #[test]
    fn truncate_output_under_limit_is_unchanged() {
        let (out, truncated) = truncate_output(b"hello", 40);
        assert!(!truncated);
        assert_eq!(out, "hello");
    }

    #[test]
    fn truncate_output_does_not_split_multibyte_char() {
        let mut body = "x".repeat(80);
        body.push('中');
        body.push_str("TAIL");
        let (out, truncated) = truncate_output(body.as_bytes(), 40);
        assert!(truncated);
        assert!(out.contains("TAIL"));
        assert!(
            out.chars().all(|c| c != '\u{FFFD}'),
            "must not emit replacement char: {out:?}"
        );
    }

    #[test]
    fn parse_block_until_ms_omit_zero_and_n() {
        assert_eq!(parse_block_until_ms(&serde_json::json!({})).unwrap(), None);
        assert_eq!(
            parse_block_until_ms(&serde_json::json!({ "blockUntilMs": serde_json::Value::Null }))
                .unwrap(),
            None
        );
        assert_eq!(
            parse_block_until_ms(&serde_json::json!({ "blockUntilMs": 0 })).unwrap(),
            Some(0)
        );
        assert_eq!(
            parse_block_until_ms(&serde_json::json!({ "blockUntilMs": 5_000 })).unwrap(),
            Some(5_000)
        );
        assert!(parse_block_until_ms(&serde_json::json!({ "blockUntilMs": -1 })).is_err());
        assert!(parse_block_until_ms(&serde_json::json!({ "blockUntilMs": "soon" })).is_err());
    }

    #[test]
    fn effective_block_until_ms_keeps_zero_and_clamps_long_waits() {
        assert_eq!(effective_block_until_ms(0), 0);
        assert_eq!(effective_block_until_ms(1), 1);
        assert_eq!(effective_block_until_ms(5_000), 5_000);
        assert_eq!(
            effective_block_until_ms(MAX_BLOCK_UNTIL_MS),
            MAX_BLOCK_UNTIL_MS
        );
        // 15 minutes must not park the parent turn for 15 minutes.
        assert_eq!(effective_block_until_ms(900_000), MAX_BLOCK_UNTIL_MS);
        assert_eq!(effective_block_until_ms(u64::MAX), MAX_BLOCK_UNTIL_MS);
    }

    #[test]
    fn parse_block_until_ms_rejects_elevated_combo_at_call_site() {
        let args = serde_json::json!({ "command": "id", "blockUntilMs": 0, "elevated": true });
        assert_eq!(parse_block_until_ms(&args).unwrap(), Some(0));
        assert!(terminal_requests_elevation(&args));
    }

    #[test]
    fn resolve_max_output_bytes_tool_arg_cannot_exceed_ceiling() {
        let ceiling = resolve_max_output_bytes(&serde_json::json!({}));
        assert!(ceiling >= crate::models::FLOOR_TERMINAL_OUTPUT_MAX_BYTES as usize);
        assert!(ceiling <= crate::models::CEILING_TERMINAL_OUTPUT_MAX_BYTES as usize);
        let lowered = resolve_max_output_bytes(&serde_json::json!({ "maxOutputBytes": 1024 }));
        assert_eq!(lowered, 1024);
        let raised = resolve_max_output_bytes(&serde_json::json!({
            "maxOutputBytes": u64::from(crate::models::CEILING_TERMINAL_OUTPUT_MAX_BYTES) * 4
        }));
        assert_eq!(raised, ceiling);
    }

    #[test]
    fn resolve_max_wall_ms_tool_arg_cannot_exceed_ceiling() {
        let ceiling = resolve_max_wall_ms(&serde_json::json!({}));
        let floor =
            crate::models::terminal_max_wall_ms(crate::models::FLOOR_TERMINAL_MAX_WALL_HOURS);
        let cap =
            crate::models::terminal_max_wall_ms(crate::models::CEILING_TERMINAL_MAX_WALL_HOURS);
        assert!(ceiling >= floor);
        assert!(ceiling <= cap);
        let lowered = resolve_max_wall_ms(&serde_json::json!({ "maxWallMs": 3_600_000 }));
        assert_eq!(lowered, 3_600_000);
        let raised = resolve_max_wall_ms(&serde_json::json!({ "maxWallMs": u64::MAX }));
        assert_eq!(raised, ceiling);
    }

    #[test]
    fn resolve_timeout_ms_uses_settings_as_default_not_ceiling() {
        let default_ms = resolve_timeout_ms(&serde_json::json!({}));
        let floor =
            crate::models::terminal_timeout_ms(crate::models::FLOOR_TERMINAL_TIMEOUT_SECONDS);
        let cap =
            crate::models::terminal_timeout_ms(crate::models::CEILING_TERMINAL_TIMEOUT_SECONDS);
        assert!(default_ms >= floor);
        assert!(default_ms <= cap);
        let lowered = resolve_timeout_ms(&serde_json::json!({ "timeoutMs": 5_000 }));
        assert_eq!(lowered, 5_000);
        let raised = resolve_timeout_ms(&serde_json::json!({ "timeoutMs": 120_000 }));
        assert_eq!(raised, 120_000);
        let over_hard_cap = resolve_timeout_ms(&serde_json::json!({ "timeoutMs": u64::MAX }));
        assert_eq!(over_hard_cap, cap);
    }

    #[test]
    fn allows_commands_without_session_user_id_keyword() {
        reject_session_user_id_keyword_in_terminal_args(&serde_json::json!({
            "command": "python3 scripts/demo_platform_cli.py login",
            "stdin": "ok\n"
        }))
        .unwrap();
    }

    /// 显式上下文：terminal 入口一律要求 `&SessionCtx`（分发点构造一次）。
    fn test_ctx(dir: &std::path::Path) -> crate::session_ctx::SessionCtx {
        let session = crate::env::SessionEnv::open_roots("test", dir, dir, dir).expect("session");
        crate::session_ctx::SessionCtx::new(session.environment(), "test", "", dir)
    }

    #[test]
    fn effective_terminal_cwd_defaults_to_workspace_root() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().display().to_string();
        let ctx = test_ctx(dir.path());
        let cwd = effective_terminal_cwd(&ctx, None, &ws).unwrap();
        assert_eq!(cwd, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn effective_terminal_cwd_accepts_host_workspace_under_local_binding() {
        // admin（local 档位）在沙箱档位部署里：绑的是 LocalEnv，工作区是宿主路径。
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().display().to_string();
        let ctx = test_ctx(dir.path());
        let cwd = effective_terminal_cwd(&ctx, None, &ws).unwrap();
        assert_eq!(cwd, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn effective_terminal_cwd_prefers_explicit_path() {
        let ws_dir = tempfile::tempdir().unwrap();
        // 显式 cwd 必须在会话环境看得见的范围内：规范化问的是 `ctx.io()`。
        let other = ws_dir.path().join("explicit");
        std::fs::create_dir_all(&other).unwrap();
        let ctx = test_ctx(ws_dir.path());
        let cwd = effective_terminal_cwd(
            &ctx,
            Some(other.clone()),
            ws_dir.path().to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(cwd, other.canonicalize().unwrap());
    }

    #[test]
    fn effective_terminal_cwd_uses_session_workspace_not_thread_local() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let ws = dir.path().display().to_string();
        let other_root = other.path().to_path_buf();
        // 环境覆盖入参工作区，`ctx` 自己的工作区另给一个：cwd 必须来自入参。
        let env_root = dir.path().to_path_buf();
        let resolved = std::thread::spawn(move || {
            let session =
                crate::env::SessionEnv::open_roots("test", &env_root, &env_root, &env_root)
                    .expect("session");
            let ctx = crate::session_ctx::SessionCtx::new(
                session.environment(),
                "test",
                "",
                &other_root,
            );
            effective_terminal_cwd(&ctx, None, &ws).unwrap()
        })
        .join()
        .unwrap();
        let expected = dir.path().canonicalize().unwrap();
        #[cfg(windows)]
        let expected = normalize_terminal_cwd(expected);
        assert_eq!(resolved, expected);
    }

    #[test]
    fn effective_terminal_cwd_errors_without_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let err = effective_terminal_cwd(&ctx, None, "").unwrap_err().to_string();
        assert!(err.contains("未设置工作区"), "{err}");
    }
}

/// Cancel/timeout must terminate the whole process tree, not only the `sh -lc`
/// wrapper: commands that fork (pipelines, background jobs, dev servers) leave
/// the long-lived process in a *grandchild* position.
#[cfg(all(test, unix))]
mod process_tree_tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    /// 显式上下文：terminal 入口一律要求 `&SessionCtx`。
    fn test_ctx(dir: &std::path::Path) -> crate::session_ctx::SessionCtx {
        let session = crate::env::SessionEnv::open_roots("test", dir, dir, dir).expect("session");
        crate::session_ctx::SessionCtx::new(session.environment(), "test", "", dir)
    }

    /// Exists and has not been reaped into a zombie (a container whose PID 1 does
    /// not reap orphans would otherwise keep reporting `Z` entries as alive).
    fn process_is_alive(pid: i32) -> bool {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                let state = stat
                    .rsplit(')')
                    .next()
                    .and_then(|rest| rest.split_whitespace().next());
                if state == Some("Z") {
                    return false;
                }
            }
        }
        true
    }

    #[test]
    fn cancel_kills_forked_grandchild() {
        let _path_lock = crate::test_support::path_env_lock();
        let dir = tempfile::tempdir().unwrap();
        // 执行路径上分发点已经绑过环境；严格入口要求显式绑定。
        let _env_guard = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("test", dir.path(), dir.path(), dir.path())
                .expect("session"),
        );
        let ctx = test_ctx(dir.path());
        let ws = dir.path().display().to_string();
        let pidfile = dir.path().join("grandchild.pid");
        // `&` forces the shell to fork, so the recorded pid is a grandchild of the
        // terminal child — exactly like a real pipeline / dev server.
        let command = format!("sleep 300 & echo $! > {}; wait", pidfile.display());

        let cancel = CancellationToken::new();
        let cancel_from_thread = cancel.clone();
        let pidfile_for_trigger = pidfile.clone();
        let trigger = thread::spawn(move || {
            // Let the shell fork the background job before tripping the token.
            for _ in 0..200 {
                if pidfile_for_trigger.exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            cancel_from_thread.cancel();
        });

        let result = run_terminal_command_streaming(
            &ctx,
            serde_json::json!({
                "command": command,
                "cwd": ws.clone(),
                "maxWallMs": 30_000_u64,
            }),
            ws,
            |_| {},
            Some(cancel),
            None,
            None,
            None,
        )
        .expect("terminal run");
        trigger.join().unwrap();

        assert!(result.cancelled, "expected the cooperative cancel to trip");
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("the forked grandchild must record its pid")
            .trim()
            .parse()
            .expect("pid");
        // `SIGKILL` 是异步投递：killpg 返回时目标进程可能还没被调度到退出，
        // 立刻断言会随 CI 负载随机变红（本机快、CI 慢，正好是历史现象）。
        // 给一个上限等它真的死掉，而不是把用例删掉或加环境门禁。
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut alive = process_is_alive(pid);
        while alive && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            alive = process_is_alive(pid);
        }
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "grandchild pid {pid} outlived the cancelled run");
    }

    /// 回归：完全无输出的本地命令也必须走空闲超时。
    /// 修复前空闲超时被嵌在提示检测外层条件（输出长度 != answered_len）里，
    /// 静默 `sleep` 的输出长度恒为 0 == answered_len，`timeoutMs` 永远不生效。
    #[test]
    fn local_pipe_idle_timeout_kills_silent_command() {
        let _path_lock = crate::test_support::path_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let _env_guard = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("test", dir.path(), dir.path(), dir.path())
                .expect("session"),
        );
        let ctx = test_ctx(dir.path());
        let ws = dir.path().display().to_string();
        let pidfile = dir.path().join("silent.pid");
        // `exec` 让 shell 原地变成 sleep：pidfile 里的 pid 就是长驻进程本身。
        let command = format!("echo $$ > '{}'; exec sleep 5", pidfile.display());

        let started = Instant::now();
        let result = run_terminal_command_streaming(
            &ctx,
            serde_json::json!({
                "command": command,
                "cwd": ws.clone(),
                "timeoutMs": 1_000_u64,
                "maxWallMs": 30_000_u64,
            }),
            ws,
            |_| {},
            None,
            None,
            None,
            None,
        )
        .expect("terminal run");
        let elapsed = started.elapsed();

        assert!(
            result.timed_out,
            "静默命令应被空闲超时终止：exit={:?} duration={}ms",
            result.exit_code, result.duration_ms
        );
        assert!(!result.cancelled);
        // 本地管道被 SIGKILL 收掉时 `ExitStatus::code()` 为 None，只能断言整体不成功。
        assert!(!result.success, "超时被杀的运行不能算成功");
        assert!(
            elapsed < Duration::from_secs(4),
            "timeoutMs=1000 应明显早于 sleep 5 结束：{:?}",
            elapsed
        );

        // 进程必须真的被收掉（kill 是异步的，给个上限等它退出）。
        let pid_deadline = Instant::now() + Duration::from_secs(2);
        while !pidfile.exists() && Instant::now() < pid_deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("silent command must record its pid")
            .trim()
            .parse()
            .expect("pid");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut alive = process_is_alive(pid);
        while alive && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            alive = process_is_alive(pid);
        }
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "silent command pid {pid} outlived the timed-out run");
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn split_windows_command_line_handles_quotes() {
        assert_eq!(
            split_windows_command_line(r#"-Command "choco -v""#),
            vec!["-Command".to_string(), "choco -v".to_string()]
        );
        assert_eq!(
            split_windows_command_line("-NoProfile -Command foo"),
            vec![
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "foo".to_string()
            ]
        );
    }

    #[test]
    fn parse_direct_powershell_invocation_extracts_args() {
        assert_eq!(
            parse_direct_powershell_invocation(r#"powershell -Command "choco -v""#),
            Some((
                "powershell.exe",
                vec!["-Command".to_string(), "choco -v".to_string()]
            ))
        );
        assert_eq!(
            parse_direct_powershell_invocation("pwsh -NoProfile -Command $env:Path"),
            Some((
                "pwsh.exe",
                vec![
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    "$env:Path".to_string()
                ]
            ))
        );
        assert!(parse_direct_powershell_invocation("cmd /c dir").is_none());
    }

    #[test]
    fn parse_direct_cmd_invocation_extracts_script() {
        assert_eq!(
            parse_direct_cmd_invocation(r#"cmd.exe /c "echo %PATH%""#),
            Some(("/C", "echo %PATH%".to_string()))
        );
        assert_eq!(
            parse_direct_cmd_invocation("cmd /c dir"),
            Some(("/C", "dir".to_string()))
        );
        assert_eq!(
            parse_direct_cmd_invocation(r#"cmd.exe /C "choco -v 2>nul || echo NOT_FOUND""#),
            Some(("/C", "choco -v 2>nul || echo NOT_FOUND".to_string()))
        );
        assert!(parse_direct_cmd_invocation("powershell -Command foo").is_none());
    }

    #[test]
    fn windows_explicit_shell_detects_cmd_prefix() {
        assert!(windows_command_uses_explicit_shell(
            r#"cmd.exe /c "python --version""#
        ));
        assert!(windows_command_uses_explicit_shell("cmd /c dir"));
    }

    #[test]
    fn windows_explicit_shell_detects_powershell_prefix() {
        assert!(windows_command_uses_explicit_shell(
            "powershell -Command Get-Location"
        ));
        assert!(windows_command_uses_explicit_shell(
            "pwsh -c $PSVersionTable"
        ));
    }

    #[test]
    fn windows_explicit_shell_false_for_plain_commands() {
        assert!(!windows_command_uses_explicit_shell("python --version"));
        assert!(!windows_command_uses_explicit_shell("npm run build"));
        assert!(!windows_command_uses_explicit_shell("git status"));
    }

    #[test]
    fn strip_windows_extended_path_prefix_removes_verbatim() {
        assert_eq!(
            strip_windows_extended_path_prefix("\\\\?\\C:\\project\\pointer-app".to_string()),
            "C:\\project\\pointer-app"
        );
        assert_eq!(
            strip_windows_extended_path_prefix("\\\\?\\UNC\\server\\share\\repo".to_string()),
            "\\\\server\\share\\repo"
        );
        assert_eq!(
            strip_windows_extended_path_prefix("C:\\already\\normal".to_string()),
            "C:\\already\\normal"
        );
    }
}

/// 容器分支的 PTY 驱动：用假 `PtyHandle` 跑「识别 ssh 口令提示 → 弹框 → 写回」。
#[cfg(test)]
// 测试代码直接建宿主临时目录（clippy.toml 规定的例外写法）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod local_pty_env_tests {
    use super::*;

    fn get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// 没有 askpass 时：清掉继承的 SSH_ASKPASS，并补上 TERM。
    #[test]
    fn pty_env_keeps_term_and_clears_inherited_askpass() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = crate::env::LocalEnv::new(tmp.path());

        let pairs = local_pty_env(&env, &[], None, None);
        assert_eq!(get(&pairs, "TERM"), Some("xterm-256color"));
        assert_eq!(get(&pairs, "SSH_ASKPASS"), Some(""));
        assert_eq!(get(&pairs, "SSH_ASKPASS_REQUIRE"), Some(""));
    }

    /// 有 askpass 时：注入的四项覆盖继承值，TERM 仍然在。
    #[test]
    fn pty_env_prefers_the_askpass_pairs() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = crate::env::LocalEnv::new(tmp.path());
        let askpass = vec![
            ("SSH_ASKPASS".to_string(), "/tmp/helper.sh".to_string()),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            ("POINTER_ASKPASS_SOCKET".to_string(), "/tmp/a.sock".to_string()),
            ("DISPLAY".to_string(), ":0".to_string()),
        ];

        let pairs = local_pty_env(&env, &[], None, Some(&askpass));
        assert_eq!(get(&pairs, "SSH_ASKPASS"), Some("/tmp/helper.sh"));
        assert_eq!(get(&pairs, "SSH_ASKPASS_REQUIRE"), Some("force"));
        assert_eq!(get(&pairs, "POINTER_ASKPASS_SOCKET"), Some("/tmp/a.sock"));
        assert_eq!(get(&pairs, "TERM"), Some("xterm-256color"));
    }
}

#[cfg(test)]
// 测试代码直接建宿主临时目录（clippy.toml 规定的例外写法）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod sandbox_secret_tests {
    use super::*;

    fn user_env(tmp: &Path) -> Arc<dyn crate::env::Environment> {
        let home = tmp.join("home");
        let data = tmp.join("data");
        let workspace = tmp.join("workspace");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        Arc::new(crate::env::LocalEnv::for_user(&home, &data, &workspace))
    }

    fn hooks_pair() -> (
        TerminalInputHooks,
        mpsc::Receiver<TerminalNeedsInputPrompt>,
        mpsc::Sender<TerminalInputResolution>,
    ) {
        let (prompt_tx, prompt_rx) = mpsc::channel();
        let (resolution_tx, resolution_rx) = mpsc::channel();
        (
            TerminalInputHooks {
                prompt_tx,
                resolution_rx,
            },
            prompt_rx,
            resolution_tx,
        )
    }

    /// 容器兜底：先弹框，再落地 file 投递环境；守卫析构回收口令文件。
    #[test]
    fn prefetch_asks_first_then_prepares_file_delivery() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());
        let (hooks, prompt_rx, resolution_tx) = hooks_pair();
        resolution_tx
            .send(TerminalInputResolution::Submit("hunter2".into()))
            .expect("send");

        let outcome =
            prefetch_sandbox_ssh_secret(&env, &hooks, "ssh root@host", 5_000, None, None)
                .expect("prefetch");
        let prompt = prompt_rx.try_recv().expect("应先弹框");
        assert_eq!(prompt.input_class, InputClass::Secret);
        assert!(prompt
            .input_hint
            .as_deref()
            .unwrap_or_default()
            .contains("password"));

        let SandboxSecretOutcome::Prepared {
            guard, env_pairs, ..
        } = outcome
        else {
            panic!("应当拿到 file 投递环境");
        };
        let helper = env_pairs
            .iter()
            .find(|(k, _)| k == "SSH_ASKPASS")
            .expect("SSH_ASKPASS")
            .1
            .clone();
        let secret_path = env_pairs
            .iter()
            .find(|(k, _)| k == "POINTER_ASKPASS_SECRET")
            .expect("口令文件路径")
            .1
            .clone();
        assert!(env.exists(&PathBuf::from(&helper)), "helper 必须落地");
        assert_eq!(
            env.read_to_string(&PathBuf::from(&secret_path))
                .expect("read secret"),
            "hunter2"
        );

        drop(guard);
        assert!(
            !env.exists(&PathBuf::from(&secret_path)),
            "守卫析构要回收口令文件"
        );
    }

    /// 用户关掉弹框：不跑命令，返回「已取消」而不是超时。
    #[test]
    fn prefetch_reports_a_dismissed_modal() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let env = user_env(tmp.path());
        let (hooks, _prompt_rx, resolution_tx) = hooks_pair();
        resolution_tx
            .send(TerminalInputResolution::Dismiss)
            .expect("send");

        let outcome =
            prefetch_sandbox_ssh_secret(&env, &hooks, "ssh root@host", 5_000, None, None)
                .expect("prefetch");
        match outcome {
            SandboxSecretOutcome::Declined { cancelled, .. } => assert!(!cancelled),
            SandboxSecretOutcome::Prepared { .. } => panic!("关掉弹框不该拿到口令"),
        }
    }
}

#[cfg(test)]
mod sandbox_pty_tests {
    use super::{run_sandbox_pty_loop, InputClass, TerminalInputHooks, TerminalInputResolution};
    use crate::env::PtyHandle;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    /// 假 PTY：`take_reader` 吐出整段脚本输出，写过一次之后 `try_wait` 才报退出。
    struct FakePty {
        script: Mutex<Option<Vec<u8>>>,
        written: Arc<Mutex<Vec<u8>>>,
        killed: AtomicBool,
    }

    impl FakePty {
        fn new(script: &str) -> Self {
            Self {
                script: Mutex::new(Some(script.as_bytes().to_vec())),
                written: Arc::new(Mutex::new(Vec::new())),
                killed: AtomicBool::new(false),
            }
        }
    }

    impl PtyHandle for FakePty {
        fn id(&self) -> u32 {
            1
        }

        fn write(&self, data: &[u8]) -> anyhow::Result<()> {
            self.written.lock().unwrap().extend_from_slice(data);
            Ok(())
        }

        fn resize(&self, _cols: u16, _rows: u16) -> anyhow::Result<()> {
            Ok(())
        }

        fn take_reader(&self) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
            let script = self.script.lock().unwrap().take().unwrap_or_default();
            Ok(Box::new(Cursor::new(script)))
        }

        fn try_wait(&self) -> anyhow::Result<Option<i32>> {
            if self.killed.load(Ordering::SeqCst) {
                return Ok(Some(-9));
            }
            let written = !self.written.lock().unwrap().is_empty();
            Ok(if written { Some(0) } else { None })
        }

        fn kill(&self) -> anyhow::Result<()> {
            self.killed.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    /// 容器里 ssh 等口令：输出停在 `password:`，弹框拿到 Secret 请求，
    /// 用户提交的密码经 `PtyHandle::write` 写回（带换行）。
    #[test]
    fn ssh_password_prompt_pops_modal_and_writes_back() {
        let pty = FakePty::new("root@10.0.0.2's password: ");
        let written = pty.written.clone();
        let (prompt_tx, prompt_rx) = mpsc::channel();
        let (resolution_tx, resolution_rx) = mpsc::channel();
        let hooks = TerminalInputHooks {
            prompt_tx,
            resolution_rx,
        };

        let runner = std::thread::spawn(move || {
            run_sandbox_pty_loop(
                &pty,
                "ssh root@10.0.0.2",
                &serde_json::json!({}),
                30_000,
                60_000,
                4096,
                None,
                None,
                &|_: &str| {},
                &hooks,
                5_000,
            )
        });

        let prompt = prompt_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("ssh 口令提示应弹出输入框");
        assert_eq!(prompt.input_class, InputClass::Secret);
        assert!(
            prompt
                .output_context
                .as_deref()
                .is_some_and(|context| context.contains("password")),
            "弹框要带上提示上下文：{:?}",
            prompt.output_context
        );
        resolution_tx
            .send(TerminalInputResolution::Submit("hunter2".to_string()))
            .expect("resolution 通道");

        let result = runner.join().expect("pty loop 线程").expect("pty loop");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.user_input_provided);
        assert!(result.needs_input_likely);
        assert_eq!(&*written.lock().unwrap(), b"hunter2\n");
        // 假 PTY 不回显；这条锁的是「最终输出里不出现口令」。
        assert!(!result.stdout.contains("hunter2"));
    }
}

/// 真 PTY 用例：Local 档位跑完整链路，容器循环也跑在真进程上。
///
/// 脚本经 `Environment::write_file` / `set_executable` 落地，不碰 `std::fs`，
/// 架构守卫（`tool_and_media_layers_do_not_bypass_environment`）照样绿。
#[cfg(all(test, unix))]
// 测试代码直接建宿主临时目录（clippy.toml 规定的例外写法）；生产路径一律走 `Environment`。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
mod real_pty_tests {
    use super::{
        run_sandbox_pty_loop, run_terminal_command_streaming, InputClass, TerminalInputHooks,
        TerminalInputResolution, TerminalNeedsInputPrompt,
    };
    use crate::env::{Environment, LocalEnv, PtyHandle, PtySpec};
    use std::path::Path;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};
    use tokio_util::sync::CancellationToken;

    /// 假 ssh（askpass 版）：有 `$SSH_ASKPASS` 就走 helper 回连 socket 取口令，
    /// 没有就退回终端提示 + `read`。
    ///
    /// 真 ssh 会关掉回显；这里故意不关，顺手验证「回显出来的口令要被抹掉」。
    const SHIM_SSH: &str = "#!/bin/sh\n\
if [ -n \"$SSH_ASKPASS\" ]; then\n\
  pw=$(\"$SSH_ASKPASS\" \"root@10.0.0.2's password: \")\n\
else\n\
  printf \"root@10.0.0.2's password: \"\n\
  read -r pw\n\
fi\n\
if [ \"$pw\" = \"hunter2\" ]; then echo AUTH_OK; exit 0; fi\n\
echo \"Permission denied\"\n\
exit 255\n";

    /// 老 OpenSSH（< 8.4，不认 `SSH_ASKPASS_REQUIRE`）的行为：**不调 helper**，
    /// 只在 tty 上问口令。守卫照样建起来了，socket 却永远不会有连接。
    const SHIM_SSH_TTY_ONLY: &str = "#!/bin/sh\n\
printf \"root@10.0.0.2's password: \"\n\
read -r pw\n\
if [ \"$pw\" = \"hunter2\" ]; then echo AUTH_OK; exit 0; fi\n\
echo \"Permission denied\"\n\
exit 255\n";

    /// Local 档位环境，并把假 `ssh` 落在工作区根目录（用 `./ssh` 调用，
    /// 不跟 login shell 的 PATH 打架）。
    fn shim_env(tmp: &Path, script: &str) -> Arc<dyn Environment> {
        let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(tmp));
        let path = tmp.join("ssh");
        env.write_file(&path, script.as_bytes()).expect("写假 ssh");
        env.set_executable(&path).expect("假 ssh 可执行");
        env
    }

    /// 真 PTY 句柄：`/bin/sh -c` 直接跑，不经过 login shell。
    fn real_pty(env: &Arc<dyn Environment>, cwd: &Path, script: &str) -> Arc<dyn PtyHandle> {
        let handle = env
            .pty_open(PtySpec {
                argv: vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
                cwd: Some(cwd.to_path_buf()),
                env: Vec::new(),
                cols: 80,
                rows: 24,
            })
            .expect("pty_open");
        Arc::from(handle)
    }

    /// 一对 hooks；`resolution_tx` 留在调用方手里，想应答就 `Submit`。
    fn hooks_pair() -> (
        TerminalInputHooks,
        mpsc::Receiver<TerminalNeedsInputPrompt>,
        mpsc::Sender<TerminalInputResolution>,
    ) {
        let (prompt_tx, prompt_rx) = mpsc::channel();
        let (resolution_tx, resolution_rx) = mpsc::channel();
        (
            TerminalInputHooks {
                prompt_tx,
                resolution_rx,
            },
            prompt_rx,
            resolution_tx,
        )
    }

    /// askpass helper 是 python3 脚本；没有 python3 的机器跳过，不引入新依赖。
    fn python3_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }

    /// Local 档位端到端：真 PTY + 真进程 + 真 socket。
    ///
    /// 链路是：命令被判为交互式 ssh → 启动前建好 askpass 守卫（helper + socket）
    /// → 假 ssh 调 `$SSH_ASKPASS` → helper 回连 socket → 终端循环 `accept` 到连接后
    /// 弹 Secret 框 → 提交的口令写进 socket → 假 ssh 拿到 `hunter2` 打印 `AUTH_OK`。
    ///
    /// 顺带锁「两条通道都在时只弹一次框」：askpass 连接先到，启发式提示不再补一刀。
    #[test]
    fn local_ssh_askpass_round_trips_on_a_real_pty() {
        let name = "local_ssh_askpass_round_trips_on_a_real_pty";
        if crate::env::skip_test_without_posix_shell(name) {
            return;
        }
        if !python3_available() {
            eprintln!("skip {name}: 没有 python3，askpass helper 跑不起来");
            return;
        }
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("临时目录");
        let env = shim_env(tmp.path(), SHIM_SSH);
        let ctx = crate::session_ctx::SessionCtx::new(env, "test", "conv", tmp.path());
        let (hooks, prompt_rx, resolution_tx) = hooks_pair();
        let workspace = tmp.path().to_string_lossy().to_string();

        // 让路窗口调小：真 ssh 走 askpass 时 socket 立刻连上，这条用例不靠窗口兜底。
        let runner = thread::spawn(move || {
            super::set_askpass_grace_ms(Some(120));
            let result = run_terminal_command_streaming(
                &ctx,
                serde_json::json!({ "command": "./ssh root@10.0.0.2" }),
                workspace,
                |_| {},
                None,
                None,
                Some(hooks),
                None,
            );
            super::set_askpass_grace_ms(None);
            result
        });

        // 弹框侧：真 ssh 走 askpass 时不打印提示，弹框由 socket 连接触发。
        let started = Instant::now();
        let prompt = prompt_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("askpass 连接应弹出输入框");
        assert_eq!(prompt.input_class, InputClass::Secret);
        assert_eq!(prompt.input_hint.as_deref(), Some("SSH password"));
        resolution_tx
            .send(TerminalInputResolution::Submit("hunter2".to_string()))
            .expect("回填口令");

        let result = runner.join().expect("终端调用线程").expect("终端调用");

        // 两条通道都在（socket + 终端提示）时只弹一次框。
        assert!(prompt_rx.try_recv().is_err(), "只应弹一次框");
        assert!(result.stdout.contains("AUTH_OK"), "stdout={:?}", result.stdout);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.user_input_provided, "要标记「口令是用户给的」");
        assert!(result.needs_input_likely);
        assert_eq!(result.input_class, InputClass::Secret);
        // 口令是 askpass 拿到的：假 ssh 不该退回终端提示（`printf … password:`）。
        assert!(
            !result.stdout.contains("password:"),
            "应当走 askpass，而不是终端提示：{:?}",
            result.stdout
        );
        // 口令只走 socket，不能出现在终端输出里（回显也要抹掉）。
        assert!(!result.stdout.contains("hunter2"), "stdout={:?}", result.stdout);
        assert!(!result.stderr.contains("hunter2"), "stderr={:?}", result.stderr);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "单条用例要快：{:?}",
            started.elapsed()
        );
    }

    /// 回归：askpass 守卫建起来了，但 ssh **从不调用它**（老 OpenSSH / helper 起不来）。
    ///
    /// 修复前 `open_heuristic_modal` 里的 `ssh_askpass_active` 判断把启发式 Secret 弹框
    /// 永久抑制：用户永远等不到输入框，命令一直挂到超时被杀。
    /// 修复后让路窗口（测试里 120ms）一过就回落启发式弹框，口令经 PTY 写回。
    #[test]
    fn local_ssh_tty_only_shim_still_pops_the_modal() {
        let name = "local_ssh_tty_only_shim_still_pops_the_modal";
        if crate::env::skip_test_without_posix_shell(name) {
            return;
        }
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("临时目录");
        let env = shim_env(tmp.path(), SHIM_SSH_TTY_ONLY);
        let ctx = crate::session_ctx::SessionCtx::new(env, "test", "conv", tmp.path());
        let (hooks, prompt_rx, resolution_tx) = hooks_pair();
        let workspace = tmp.path().to_string_lossy().to_string();

        let runner = thread::spawn(move || {
            super::set_askpass_grace_ms(Some(120));
            let result = run_terminal_command_streaming(
                &ctx,
                serde_json::json!({ "command": "./ssh root@10.0.0.2" }),
                workspace,
                |_| {},
                None,
                None,
                Some(hooks),
                None,
            );
            super::set_askpass_grace_ms(None);
            result
        });

        let started = Instant::now();
        let prompt = prompt_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("老 ssh 也必须弹出输入框（修复前这里会超时）");
        assert_eq!(prompt.input_class, InputClass::Secret);
        resolution_tx
            .send(TerminalInputResolution::Submit("hunter2".to_string()))
            .expect("回填口令");

        let result = runner.join().expect("终端调用线程").expect("终端调用");

        assert!(prompt_rx.try_recv().is_err(), "只应弹一次框");
        assert!(result.stdout.contains("AUTH_OK"), "stdout={:?}", result.stdout);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.user_input_provided);
        assert!(result.needs_input_likely);
        assert_eq!(result.input_class, InputClass::Secret);
        // 口令经 PTY 写回时会回显，输出里必须已经抹掉。
        assert!(!result.stdout.contains("hunter2"), "stdout={:?}", result.stdout);
        // 总耗时远小于 timeoutMs / waitForInputMs：说明是弹框兜住的，不是靠超时结束。
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "单条用例要快：{:?}",
            started.elapsed()
        );
    }

    /// 容器循环跑真 PTY：输出停在 `password:` → 弹 Secret 框 → 口令经
    /// `PtyHandle::write` 写回（行规程补换行）→ 假 ssh 认证成功。
    ///
    /// 这条替代的是 `FakePty` 版：真进程真 PTY，连回显抹除一起验。
    #[test]
    fn sandbox_loop_prompts_and_writes_back_on_a_real_pty() {
        if crate::env::skip_test_without_posix_shell("sandbox_loop_prompts_and_writes_back") {
            return;
        }
        let tmp = tempfile::tempdir().expect("临时目录");
        let env = shim_env(tmp.path(), SHIM_SSH);
        let pty = real_pty(&env, tmp.path(), "./ssh root@10.0.0.2");
        let (hooks, prompt_rx, resolution_tx) = hooks_pair();

        let started = Instant::now();
        let runner = thread::spawn(move || {
            run_sandbox_pty_loop(
                pty.as_ref(),
                "ssh root@10.0.0.2",
                &serde_json::json!({}),
                30_000,
                60_000,
                8192,
                None,
                None,
                &|_: &str| {},
                &hooks,
                10_000,
            )
        });

        let prompt = prompt_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("ssh 口令提示应弹出输入框");
        assert_eq!(prompt.input_class, InputClass::Secret);
        assert!(
            prompt
                .output_context
                .as_deref()
                .is_some_and(|context| context.contains("password")),
            "弹框要带上提示上下文：{:?}",
            prompt.output_context
        );
        resolution_tx
            .send(TerminalInputResolution::Submit("hunter2".to_string()))
            .expect("resolution 通道");

        let result = runner.join().expect("pty loop 线程").expect("pty loop");
        assert!(result.stdout.contains("AUTH_OK"), "stdout={:?}", result.stdout);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.user_input_provided);
        assert!(!result.stdout.contains("hunter2"), "stdout={:?}", result.stdout);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "单条用例要快：{:?}",
            started.elapsed()
        );
    }

    /// 超时：`sleep 30` + 800ms 上限 → 返回 `timed_out`，进程真的被收掉（不留孤儿）。
    #[test]
    fn sandbox_loop_idle_timeout_kills_the_real_pty() {
        if crate::env::skip_test_without_posix_shell("sandbox_loop_idle_timeout") {
            return;
        }
        let tmp = tempfile::tempdir().expect("临时目录");
        let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(tmp.path()));
        let pty = real_pty(&env, tmp.path(), "sleep 30");
        let (hooks, _prompt_rx, _resolution_tx) = hooks_pair();

        let started = Instant::now();
        let result = run_sandbox_pty_loop(
            pty.as_ref(),
            "sleep 30",
            &serde_json::json!({}),
            800,
            60_000,
            4096,
            None,
            None,
            &|_: &str| {},
            &hooks,
            5_000,
        )
        .expect("pty loop");

        assert!(
            result.timed_out,
            "应判超时：exit={:?} idle 上限没生效",
            result.exit_code
        );
        assert!(!result.cancelled);
        assert!(result.exit_code.is_some(), "kill 之后要能取到退出码");
        assert!(
            pty.try_wait().expect("try_wait").is_some(),
            "进程必须已经退出，不能留孤儿"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "单条用例要快：{:?}",
            started.elapsed()
        );
    }

    /// 取消：cancel token 触发 → `cancelled`，PTY 被杀、进程被收掉。
    #[test]
    fn sandbox_loop_cancel_kills_the_real_pty() {
        if crate::env::skip_test_without_posix_shell("sandbox_loop_cancel") {
            return;
        }
        let tmp = tempfile::tempdir().expect("临时目录");
        let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(tmp.path()));
        let pty = real_pty(&env, tmp.path(), "sleep 30");
        let (hooks, _prompt_rx, _resolution_tx) = hooks_pair();

        let token = CancellationToken::new();
        let cancel = token.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        });

        let started = Instant::now();
        let result = run_sandbox_pty_loop(
            pty.as_ref(),
            "sleep 30",
            &serde_json::json!({}),
            60_000,
            60_000,
            4096,
            Some(token),
            None,
            &|_: &str| {},
            &hooks,
            5_000,
        )
        .expect("pty loop");

        assert!(
            result.cancelled,
            "应判取消：exit={:?} cancelled=false",
            result.exit_code
        );
        assert!(result.exit_code.is_some(), "取消后要能取到退出码");
        assert!(
            pty.try_wait().expect("try_wait").is_some(),
            "取消后进程必须已经退出"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "单条用例要快：{:?}",
            started.elapsed()
        );
    }

    /// 弹框没人应答：`wait_for_input_ms=500` 到点就返回，且不影响后续调用。
    #[test]
    fn sandbox_loop_dismissed_prompt_does_not_block_the_next_call() {
        if crate::env::skip_test_without_posix_shell("sandbox_loop_dismissed_prompt") {
            return;
        }
        let tmp = tempfile::tempdir().expect("临时目录");
        let env = shim_env(tmp.path(), SHIM_SSH);
        let pty = real_pty(&env, tmp.path(), "./ssh root@10.0.0.2");
        let (hooks, prompt_rx, _resolution_tx) = hooks_pair();

        let started = Instant::now();
        let result = run_sandbox_pty_loop(
            pty.as_ref(),
            "ssh root@10.0.0.2",
            &serde_json::json!({}),
            60_000,
            60_000,
            4096,
            None,
            None,
            &|_: &str| {},
            &hooks,
            500,
        )
        .expect("pty loop");

        assert!(
            prompt_rx.try_recv().is_ok(),
            "提示框应该已经发出去过（只是没人答）"
        );
        assert!(
            result.input_dismissed,
            "应判「输入被取消/超时」：exit={:?} dismissed=false",
            result.exit_code
        );
        assert!(result.timed_out);
        assert!(
            pty.try_wait().expect("try_wait").is_some(),
            "没人应答时要杀掉进程"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "没人应答不能拖住调用：{:?}",
            started.elapsed()
        );

        // 后续调用照常：换一条普通命令，立刻跑完。
        let pty2 = real_pty(&env, tmp.path(), "echo second-ok");
        let (hooks2, _prompt_rx2, _resolution_tx2) = hooks_pair();
        let second = run_sandbox_pty_loop(
            pty2.as_ref(),
            "echo second-ok",
            &serde_json::json!({}),
            30_000,
            60_000,
            4096,
            None,
            None,
            &|_: &str| {},
            &hooks2,
            5_000,
        )
        .expect("第二条 pty loop");
        assert!(second.stdout.contains("second-ok"), "{:?}", second.stdout);
        assert_eq!(second.exit_code, Some(0));
        assert!(!second.input_dismissed);
    }
}
