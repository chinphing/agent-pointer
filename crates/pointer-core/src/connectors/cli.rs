//! CLI 连接器：平台命令选择、版本检查、状态匹配与执行封装（设计文档 §3）。
//!
//! 只做确定性部分：按 `darwin` / `linux` / `win32` 选命令、解析版本、
//! 用 `statusMatch` / `statusMatchJson` 判定是否已连接、通过 `Environment::exec`
//! 执行命令。真实 `npm install -g` 与登录流程留给用户显式触发（不在这里自动跑）。

use super::manifest::{
    CliAuthSpec, CliAuthStep, CliConfig, PlatformCommand, VersionCheckSpec,
};
use crate::env::{EnvKind, Environment, ExecOptions, SpawnOptions};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 流式输出保留上限（字节）：足够显示授权链接 / ASCII 二维码 / 安装进度，
/// 又不会让长时间运行的进程把内存撑大。
pub const CLI_OUTPUT_CAP: usize = 16 * 1024;

/// 流式读取进程状态 / 取消标志的轮询间隔。
const STREAM_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// CLI 后台动作状态字符串（与前端 `authState` / `installState` 对齐）。
pub const CLI_STATE_IDLE: &str = "idle";
pub const CLI_STATE_RUNNING: &str = "running";
pub const CLI_STATE_SUCCEEDED: &str = "succeeded";
pub const CLI_STATE_FAILED: &str = "failed";
pub const CLI_STATE_CANCELLED: &str = "cancelled";

/// 当前宿主平台键（与 `cli.json` 的 `darwin` / `linux` / `win32` 对应）。
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

/// 解析后的一步 auth 命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAuthStep {
    pub command: String,
    /// 退出码为 0 时跳过本步。
    pub skip_if: Option<String>,
    pub auth_wait_for_exit: bool,
    pub auth_url_domain: Option<String>,
}

/// CLI 连接状态判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliStatus {
    /// 状态命令命中 `statusMatch` / `statusMatchJson`（或未配置匹配且退出码 0）。
    Connected,
    /// 未连接。
    Disconnected,
    /// 没有 status 命令（无法判定）。
    Unknown,
}

/// 一次 CLI 命令执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRunOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl CliRunOutput {
    pub fn success(&self) -> bool {
        self.exit_code == 0 && !self.timed_out
    }
}

impl CliStatus {
    /// 服务端 JSON 用的字符串（`connected` / `disconnected` / `unknown`）。
    pub fn as_str(self) -> &'static str {
        match self {
            CliStatus::Connected => "connected",
            CliStatus::Disconnected => "disconnected",
            CliStatus::Unknown => "unknown",
        }
    }
}

/// 连接器 CLI 状态视图（服务端 `POST /api/connectors/:id/cli/status` 响应）。
///
/// 新增字段全部带 `#[serde(default)]`，兼容旧版本服务端响应（缺少字段时按
/// 未安装 / 空闲处理）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliStatusView {
    /// `connected` / `disconnected` / `unknown`。
    pub status: String,
    /// 版本检查结果；未配置 versionCheck 时为 `None`。
    #[serde(default)]
    pub version_ok: Option<bool>,
    /// CLI 是否已安装可用（版本满足要求，或无 versionCheck 时安装成功 / 已连接）。
    #[serde(default)]
    pub installed: bool,
    /// 登录后台动作状态：`idle` / `running` / `succeeded` / `failed` / `cancelled`。
    #[serde(default)]
    pub auth_state: String,
    /// 从登录输出里提取到的授权链接。
    #[serde(default)]
    pub auth_url: Option<String>,
    /// 登录过程的流式输出（已去 ANSI，含 ASCII 二维码；上限 [`CLI_OUTPUT_CAP`]）。
    #[serde(default)]
    pub auth_output: String,
    /// 登录失败原因（人类可读）。
    #[serde(default)]
    pub auth_error: Option<String>,
    /// 安装后台动作状态（取值同 `auth_state`）。
    #[serde(default)]
    pub install_state: String,
    /// 安装过程的流式输出（上限 [`CLI_OUTPUT_CAP`]）。
    #[serde(default)]
    pub install_output: String,
    /// 安装失败原因。
    #[serde(default)]
    pub install_error: Option<String>,
}

/// 连接器 CLI 后台动作（登录 / 安装）的运行时状态。
///
/// 由 `AppState` 按连接器 id 保存，`CliStatusView` 每次读取快照返回给前端。
#[derive(Debug, Clone)]
pub struct CliActionRuntime {
    pub state: String,
    pub url: Option<String>,
    pub output: String,
    pub error: Option<String>,
    pub cancel: Arc<AtomicBool>,
}

impl Default for CliActionRuntime {
    fn default() -> Self {
        Self {
            state: CLI_STATE_IDLE.to_string(),
            url: None,
            output: String::new(),
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl CliActionRuntime {
    /// 新建「运行中」状态。
    pub fn running() -> Self {
        Self {
            state: CLI_STATE_RUNNING.to_string(),
            ..Default::default()
        }
    }

    pub fn is_running(&self) -> bool {
        self.state == CLI_STATE_RUNNING
    }

    /// 请求取消（实际 kill 由流式执行器在轮询中完成）。
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// 追加流式输出（调用方已去 ANSI）；超过上限的部分丢弃。
    pub fn append_output(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let remaining = CLI_OUTPUT_CAP.saturating_sub(self.output.len());
        if remaining == 0 {
            return;
        }
        if chunk.len() <= remaining {
            self.output.push_str(chunk);
        } else {
            let mut end = remaining;
            while end > 0 && !chunk.is_char_boundary(end) {
                end -= 1;
            }
            self.output.push_str(&chunk[..end]);
        }
    }
}

/// 后台 CLI 动作已启动（服务端 `install` / `auth` 响应）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliActionStarted {
    pub started: bool,
}

/// 同步 CLI 动作结果（服务端 `logout` 响应）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCommandResult {
    pub success: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// 失败时的人类可读错误（优先取 CLI JSON 输出的 `error.message`）。
    #[serde(default)]
    pub message: Option<String>,
}

impl From<CliRunOutput> for CliCommandResult {
    fn from(out: CliRunOutput) -> Self {
        let success = out.success();
        let message = if success {
            None
        } else {
            Some(cli_error_detail(&out))
        };
        Self {
            success,
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
            message,
        }
    }
}

/// 语义化版本（只比较 major.minor.patch）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

/// 从任意文本里提取第一个 `x.y[.z]` 版本号（忽略前缀 v 与预发布后缀）。
pub fn parse_version(text: &str) -> Option<Version> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut parts: Vec<u64> = Vec::new();
        let mut j = start;
        loop {
            let num_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == num_start {
                break;
            }
            let n: u64 = text[num_start..j].parse().ok()?;
            parts.push(n);
            if parts.len() == 3 {
                break;
            }
            if j < bytes.len() && bytes[j] == b'.' {
                j += 1;
                continue;
            }
            break;
        }
        if parts.len() >= 2 {
            return Some(Version {
                major: parts[0],
                minor: parts[1],
                patch: *parts.get(2).unwrap_or(&0),
            });
        }
        i = start + 1;
    }
    None
}

/// `actual >= min`。
pub fn version_satisfies(actual: Version, min: Version) -> bool {
    actual >= min
}

/// 平台命令解析：无该平台命令返回 `None`。
pub fn platform_command(cmd: Option<&PlatformCommand>, platform: &str) -> Option<String> {
    cmd.and_then(|c| c.for_platform(platform))
}

/// `init` 命令。
pub fn init_command(cli: &CliConfig, platform: &str) -> Option<String> {
    platform_command(cli.init.as_ref(), platform)
}

/// `unAuth` 命令。
pub fn un_auth_command(cli: &CliConfig, platform: &str) -> Option<String> {
    platform_command(cli.un_auth.as_ref(), platform)
}

/// `status` 命令。
pub fn status_command(cli: &CliConfig, platform: &str) -> Option<String> {
    platform_command(cli.status.as_ref(), platform)
}

/// `versionCheck` → `(命令, 最低版本)`。
pub fn version_check_spec(cli: &CliConfig, platform: &str) -> Option<(String, Option<String>)> {
    let spec: &VersionCheckSpec = cli.version_check.as_ref()?;
    let cmd = spec.command.for_platform(platform)?;
    Some((cmd, spec.min_version.clone()))
}

fn resolve_auth_step(step: &CliAuthStep, platform: &str) -> Option<ResolvedAuthStep> {
    let command = step.command.for_platform(platform)?;
    Some(ResolvedAuthStep {
        command,
        skip_if: step.skip_if.as_ref().and_then(|c| c.for_platform(platform)),
        auth_wait_for_exit: step.auth_wait_for_exit.unwrap_or(false),
        auth_url_domain: step.auth_url_domain.clone(),
    })
}

/// 解析 `auth` 字段（单条命令或步骤数组）为当前平台的步骤列表。
pub fn auth_steps(cli: &CliConfig, platform: &str) -> Vec<ResolvedAuthStep> {
    let Some(spec) = cli.auth.as_ref() else {
        return Vec::new();
    };
    let steps: Vec<CliAuthStep> = match spec {
        CliAuthSpec::Single(_) => spec.steps(),
        CliAuthSpec::Steps(list) => list.clone(),
    };
    steps
        .iter()
        .filter_map(|s| resolve_auth_step(s, platform))
        .collect()
}

/// JSON 子集匹配：`expected` 里的每个键都存在于 `actual` 且值递归匹配。
pub fn json_subset_matches(expected: &serde_json::Value, actual: &serde_json::Value) -> bool {
    match (expected, actual) {
        (serde_json::Value::Object(exp), serde_json::Value::Object(act)) => {
            exp.iter().all(|(k, v)| {
                act.get(k)
                    .is_some_and(|av| json_subset_matches(v, av))
            })
        }
        _ => expected == actual,
    }
}

/// 用 `statusMatch` / `statusMatchJson` 判定状态输出。
///
/// - 配了 `statusMatch`：正则匹配 stdout（失败时再试 stderr）；
/// - 配了 `statusMatchJson`：stdout 必须是 JSON 且包含期望子集；
/// - 都未配置：退出码 0 即视为已连接。
pub fn status_output_matches(cli: &CliConfig, run: &CliRunOutput) -> bool {
    if let Some(pattern) = cli.status_match.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return match regex::Regex::new(pattern) {
            Ok(re) => re.is_match(&run.stdout) || re.is_match(&run.stderr),
            Err(e) => {
                log::warn!("connector cli: 非法 statusMatch 正则 `{pattern}`: {e}");
                false
            }
        };
    }
    if let Some(expected) = &cli.status_match_json {
        if !run.success() {
            return false;
        }
        let Ok(actual) = serde_json::from_str::<serde_json::Value>(run.stdout.trim()) else {
            return false;
        };
        return json_subset_matches(expected, &actual);
    }
    run.success()
}

fn shell_argv(command: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec!["cmd".to_string(), "/C".to_string(), command.to_string()]
    } else {
        vec!["sh".to_string(), "-c".to_string(), command.to_string()]
    }
}

/// 通过会话/宿主环境执行一条 shell 命令（CLI 连接器命令可含 shell 语法）。
pub fn run_shell_command(
    env: &dyn Environment,
    command: &str,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<CliRunOutput> {
    let mut opts = ExecOptions::new().with_timeout(timeout);
    opts.env = extra_env.clone();
    let out = env
        .exec(&shell_argv(command), opts)
        .map_err(|e| anyhow!("执行 CLI 命令失败（{command}）: {e:#}"))?;
    Ok(CliRunOutput {
        exit_code: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        timed_out: out.timed_out,
    })
}

fn cli_extra_env(cli: &CliConfig) -> BTreeMap<String, String> {
    cli.env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// 非流式命令用：把 env 里的 `$HOME` / `${HOME}` 按当前会话环境展开。
fn cli_extra_env_for(env: &dyn Environment, cli: &CliConfig) -> BTreeMap<String, String> {
    let home = env.home_root().to_string_lossy().to_string();
    cli.env
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.replace("${HOME}", &home).replace("$HOME", &home),
            )
        })
        .collect()
}

/// 合并包内 `cli.env` 与调用方注入的连接器运行环境（`CONNECTOR_DIR` / `POINTER_API_BASE` /
/// `POINTER_ADMIN_TOKEN_FILE`）；注入值优先。
fn merge_extra_env(
    base: BTreeMap<String, String>,
    extra: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = base;
    for (k, v) in extra {
        out.insert(k.clone(), v.clone());
    }
    out
}

/// 运行 `status` 命令并判定连接状态。
pub fn check_status(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
) -> Result<CliStatus> {
    check_status_with_env(env, cli, platform, timeout, &BTreeMap::new())
}

/// 同 [`check_status`]，额外注入连接器运行环境（`CONNECTOR_DIR` 等）。
pub fn check_status_with_env(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    extra_env: &BTreeMap<String, String>,
) -> Result<CliStatus> {
    let Some(cmd) = status_command(cli, platform) else {
        return Ok(CliStatus::Unknown);
    };
    let extra = merge_extra_env(cli_extra_env_for(env, cli), extra_env);
    let out = run_shell_command(env, &cmd, &extra, timeout)?;
    Ok(if status_output_matches(cli, &out) {
        CliStatus::Connected
    } else {
        CliStatus::Disconnected
    })
}

/// 运行 `versionCheck`；未配置返回 `Ok(None)`，否则返回是否满足最低版本。
pub fn check_version(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
) -> Result<Option<bool>> {
    check_version_with_env(env, cli, platform, timeout, &BTreeMap::new())
}

/// 同 [`check_version`]，额外注入连接器运行环境。
pub fn check_version_with_env(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    extra_env: &BTreeMap<String, String>,
) -> Result<Option<bool>> {
    let Some((cmd, min)) = version_check_spec(cli, platform) else {
        return Ok(None);
    };
    let extra = merge_extra_env(cli_extra_env_for(env, cli), extra_env);
    let out = run_shell_command(env, &cmd, &extra, timeout)?;
    let Some(actual) = parse_version(&out.stdout).or_else(|| parse_version(&out.stderr)) else {
        return Ok(Some(false));
    };
    let Some(min) = min.as_deref().and_then(parse_version) else {
        return Ok(Some(true));
    };
    Ok(Some(version_satisfies(actual, min)))
}

/// 执行 `init` 命令（安装 CLI）；返回执行结果。
pub fn run_init(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
) -> Result<CliRunOutput> {
    run_init_with_env(env, cli, platform, timeout, &BTreeMap::new())
}

/// 同 [`run_init`]，额外注入连接器运行环境。
pub fn run_init_with_env(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    extra_env: &BTreeMap<String, String>,
) -> Result<CliRunOutput> {
    let cmd = init_command(cli, platform)
        .ok_or_else(|| anyhow!("该连接器在平台 `{platform}` 上没有 init 命令"))?;
    let extra = merge_extra_env(cli_extra_env_for(env, cli), extra_env);
    run_shell_command(env, &cmd, &extra, timeout)
}

/// 执行 `unAuth` 命令。
pub fn run_un_auth(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
) -> Result<CliRunOutput> {
    run_un_auth_with_env(env, cli, platform, timeout, &BTreeMap::new())
}

/// 同 [`run_un_auth`]，额外注入连接器运行环境。
pub fn run_un_auth_with_env(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    extra_env: &BTreeMap<String, String>,
) -> Result<CliRunOutput> {
    let cmd = un_auth_command(cli, platform)
        .ok_or_else(|| anyhow!("该连接器在平台 `{platform}` 上没有 unAuth 命令"))?;
    let extra = merge_extra_env(cli_extra_env_for(env, cli), extra_env);
    run_shell_command(env, &cmd, &extra, timeout)
}

/// 依次执行 `auth` 步骤：`skipIf` 成功则跳过；某步失败即停止并返回错误。
pub fn run_auth_steps(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
) -> Result<Vec<CliRunOutput>> {
    run_auth_steps_with_env(env, cli, platform, timeout, &BTreeMap::new())
}

/// 同 [`run_auth_steps`]，额外注入连接器运行环境。
pub fn run_auth_steps_with_env(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    extra_env: &BTreeMap<String, String>,
) -> Result<Vec<CliRunOutput>> {
    let steps = auth_steps(cli, platform);
    if steps.is_empty() {
        return Err(anyhow!("该连接器在平台 `{platform}` 上没有 auth 命令"));
    }
    let extra = merge_extra_env(cli_extra_env_for(env, cli), extra_env);
    let mut outputs = Vec::new();
    for step in steps {
        if let Some(skip) = &step.skip_if {
            let probe = run_shell_command(env, skip, &extra, timeout)?;
            if probe.success() {
                log::info!("connector cli: 跳过 auth 步骤（skipIf 成功）: {}", step.command);
                continue;
            }
        }
        log::info!("connector cli: 执行 auth 步骤: {}", step.command);
        let out = run_shell_command(env, &step.command, &extra, timeout)?;
        if !out.success() {
            return Err(anyhow!(
                "auth 步骤失败（exit={}）: {}",
                out.exit_code,
                out.stderr.chars().take(300).collect::<String>()
            ));
        }
        outputs.push(out);
    }
    Ok(outputs)
}

/// 去掉 ANSI 转义序列（CSI 颜色 / 光标控制、OSC 标题等）。
///
/// 真实 CLI（lark-cli / wecom-cli）会用颜色和光标控制绘制二维码与提示；
/// 保留原始控制符会让 `<pre>` 里出现乱码，也会干扰授权链接提取。
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                // CSI：参数/中间字节直到终止字节 `@`..=`~`。
                for c2 in chars.by_ref() {
                    if ('@'..='~').contains(&c2) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC：直到 BEL 或 ST（ESC \）。
                for c2 in chars.by_ref() {
                    if c2 == '\u{7}' {
                        break;
                    }
                    if c2 == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// 从文本中提取授权链接；优先命中 `domains` 里的域名，否则退回第一个链接。
///
/// 链接末尾可能紧跟标点（句号 / 引号 / 括号），这里按常见标点裁掉。
pub fn extract_url_preferring(text: &str, domains: &[String]) -> Option<String> {
    let Ok(re) = regex::Regex::new(r#"https?://[^\s"'<>`]+"#) else {
        return None;
    };
    let mut first: Option<String> = None;
    for m in re.find_iter(text) {
        let cleaned = m
            .as_str()
            .trim_end_matches(|c: char| {
                matches!(
                    c,
                    '.' | ',' | ';' | ')' | ']' | '}' | '。' | '，' | '）' | '、'
                )
            })
            .to_string();
        if cleaned.len() < 12 || !cleaned.contains("://") {
            continue;
        }
        if domains
            .iter()
            .map(|d| d.trim())
            .filter(|d| !d.is_empty())
            .any(|d| cleaned.contains(d))
        {
            return Some(cleaned);
        }
        if first.is_none() {
            first = Some(cleaned);
        }
    }
    first
}

/// 从 CLI 输出里提取 JSON 错误消息（`error.message` / `message` / `error.subtype`）。
pub fn extract_json_error_message(text: &str) -> Option<String> {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let msg = v
            .pointer("/error/message")
            .and_then(|x| x.as_str())
            .or_else(|| v.get("message").and_then(|x| x.as_str()))
            .or_else(|| v.pointer("/error/subtype").and_then(|x| x.as_str()));
        if let Some(m) = msg.map(str::trim).filter(|m| !m.is_empty()) {
            return Some(m.to_string());
        }
    }
    None
}

/// 把一次失败命令的输出整理成简短错误描述（优先 JSON 消息，否则取末尾 300 字符）。
pub fn cli_error_detail(out: &CliRunOutput) -> String {
    let text = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    if let Some(msg) = extract_json_error_message(text) {
        return msg;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return format!("exit {}", out.exit_code);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let start = chars.len().saturating_sub(300);
    chars[start..].iter().collect()
}

/// 从登录输出里提取可展示给用户的错误：优先配置的清理文案，其次 JSON 错误，
/// 最后取 `Error:` 行（部分 CLI 失败时仍以 0 退出，只把错误打印到输出里）。
pub fn auth_output_error(cli: &CliConfig, text: &str) -> Option<String> {
    if let Some(msg) = cleanup_error_message(cli, text) {
        return Some(msg);
    }
    if let Some(msg) = extract_json_error_message(text) {
        return Some(msg);
    }
    for line in text.lines().rev() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("Error:")
            .or_else(|| trimmed.strip_prefix("error:"));
        if let Some(rest) = rest {
            let rest = rest.trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

/// 按 `authFailureCleanups` 的 `errorPattern` 匹配失败输出，返回配置好的错误文案。
pub fn cleanup_error_message(cli: &CliConfig, text: &str) -> Option<String> {
    for item in &cli.auth_failure_cleanups {
        let Some(pattern) = item.get("errorPattern").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(re) = regex::Regex::new(pattern) else {
            continue;
        };
        if !re.is_match(text) {
            continue;
        }
        let msg = item
            .get("errorMessage")
            .and_then(|v| v.as_str())
            .or_else(|| item.get("errorMessageEn").and_then(|v| v.as_str()));
        if let Some(m) = msg.map(str::trim).filter(|m| !m.is_empty()) {
            return Some(m.to_string());
        }
    }
    None
}

/// 登出结果是否可视为成功：退出码 0，或输出表明本来就没有配置 / 未登录（幂等）。
///
/// 例如 `lark-cli config remove` 未配置时 exit 3 + `{"ok":false,"error":{...,
/// "subtype":"not_configured"}}`；这属于「已经是登出状态」，不应报错。
pub fn logout_succeeded(out: &CliRunOutput) -> bool {
    if out.success() {
        return true;
    }
    let text = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    const MARKERS: [&str; 6] = [
        "not_configured",
        "not configured",
        "未登录",
        "未配置",
        "not logged in",
        "no login",
    ];
    MARKERS.iter().any(|m| text.contains(m))
}

/// 把 `unAuth` 的执行结果转成登出响应（幂等判定 + 错误消息）。
pub fn logout_result(out: CliRunOutput) -> CliCommandResult {
    let success = logout_succeeded(&out);
    let message = if success {
        None
    } else {
        Some(cli_error_detail(&out))
    };
    CliCommandResult {
        success,
        exit_code: out.exit_code,
        stdout: out.stdout,
        stderr: out.stderr,
        timed_out: out.timed_out,
        message,
    }
}

/// 流式读取一路管道：按块把原始字节发到 channel（不阻塞主循环）。
fn pump_reader<R: std::io::Read>(
    mut reader: R,
    tx: std::sync::mpsc::Sender<(bool, Vec<u8>)>,
    is_err: bool,
) {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send((is_err, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// 流式执行一条 shell 命令（CLI 连接器登录 / 安装用）。
///
/// 登录命令会打印授权 URL / ASCII 二维码后阻塞等待用户操作，`Environment::exec`
/// 只在进程退出后一次性返回输出，前端看不到授权链接也无法取消。因此这里需要
/// 流式执行：
///
/// - **容器 / 远端档位**：在用户会话环境内 `Environment::spawn`，CLI 安装和登录态
///   都落在该用户自己的 home，不共享宿主 HOME；
/// - **local 档位**：会话环境就是宿主，沿用本地子进程（保留进程组终止与 stderr 分流）。
///
/// 容器档位的 `ChildHandle` 只有一路输出流，命令通过 `2>&1` 合并 stderr。
pub fn run_shell_command_streaming(
    env: &dyn Environment,
    command: &str,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &AtomicBool,
    on_output: impl FnMut(&str),
) -> Result<CliRunOutput> {
    if env.kind() == EnvKind::Local {
        run_shell_command_streaming_host(env, command, extra_env, timeout, cancel, on_output)
    } else {
        run_shell_command_streaming_in_env(env, command, extra_env, timeout, cancel, on_output)
    }
}

fn run_shell_command_streaming_host(
    env: &dyn Environment,
    command: &str,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &AtomicBool,
    mut on_output: impl FnMut(&str),
) -> Result<CliRunOutput> {
    let argv = shell_argv(command);
    let mut cmd = crate::env::process::command(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.envs(extra_env);
    // local 档位的 env.home_root 就是该用户的 home（桌面为真实家目录，web local 为
    // 用户树）；显式传入，避免子进程继承到服务端进程的 HOME。
    cmd.env("HOME", env.home_root());
    #[cfg(windows)]
    cmd.env("USERPROFILE", env.home_root());
    crate::env::process::configure_process_group(&mut cmd);
    crate::env::process::suppress_console_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动 CLI 命令失败（{command}）: {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法读取 CLI stdout（{command}）"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("无法读取 CLI stderr（{command}）"))?;
    let (tx, rx) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
    let tx_out = tx.clone();
    std::thread::spawn(move || pump_reader(stdout, tx_out, false));
    let tx_err = tx.clone();
    std::thread::spawn(move || pump_reader(stderr, tx_err, true));
    drop(tx);

    let mut stdout_buf: Vec<u8> = Vec::new();
    let mut stderr_buf: Vec<u8> = Vec::new();
    let started = Instant::now();
    let mut timed_out = false;
    let exit_code;

    let drain = |rx: &std::sync::mpsc::Receiver<(bool, Vec<u8>)>,
                     stdout_buf: &mut Vec<u8>,
                     stderr_buf: &mut Vec<u8>,
                     on_output: &mut dyn FnMut(&str)| {
        while let Ok((is_err, bytes)) = rx.try_recv() {
            let text = strip_ansi(&String::from_utf8_lossy(&bytes));
            if is_err {
                stderr_buf.extend_from_slice(&bytes);
            } else {
                stdout_buf.extend_from_slice(&bytes);
            }
            if !text.is_empty() {
                on_output(&text);
            }
        }
    };

    loop {
        drain(&rx, &mut stdout_buf, &mut stderr_buf, &mut on_output);
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {}
            Err(e) => return Err(anyhow!("等待 CLI 进程失败（{command}）: {e}")),
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        if cancelled || started.elapsed() >= timeout {
            timed_out = !cancelled;
            crate::env::process::kill_tree(&mut child);
            let _ = child.wait();
            exit_code = -1;
            break;
        }
        std::thread::sleep(STREAM_POLL_INTERVAL);
    }

    // 进程结束后再把管道里剩余的输出读干净（读取线程随 EOF 自行退出，不 join，
    // 避免孙进程意外持有管道时阻塞调用方）。
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((is_err, bytes)) => {
                let text = strip_ansi(&String::from_utf8_lossy(&bytes));
                if is_err {
                    stderr_buf.extend_from_slice(&bytes);
                } else {
                    stdout_buf.extend_from_slice(&bytes);
                }
                if !text.is_empty() {
                    on_output(&text);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    Ok(CliRunOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
        timed_out,
    })
}

/// 在会话环境内流式执行（容器 / 远端档位）。`ChildHandle` 只暴露 stdout，
/// 因此把 stderr 合并进 stdout；输出仍按块实时回调。
fn run_shell_command_streaming_in_env(
    env: &dyn Environment,
    command: &str,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &AtomicBool,
    mut on_output: impl FnMut(&str),
) -> Result<CliRunOutput> {
    let wrapped = if cfg!(target_os = "windows") {
        format!("({command}) 2>&1")
    } else {
        format!("{{ {command}; }} 2>&1")
    };
    let argv = shell_argv(&wrapped);
    let mut opts = SpawnOptions::default();
    opts.env = extra_env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // 显式固定 HOME 到该用户会话环境的 home，避免容器默认环境缺失时回落到别的目录。
    opts.env.push((
        "HOME".to_string(),
        env.home_root().to_string_lossy().into_owned(),
    ));
    let mut child = env
        .spawn(&argv, opts)
        .map_err(|e| anyhow!("在会话环境启动 CLI 命令失败（{command}）: {e:#}"))?;
    let _ = child.close_stdin();
    let reader = child
        .reader()
        .map_err(|e| anyhow!("无法读取 CLI 输出（{command}）: {e:#}"))?;
    let (tx, rx) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
    std::thread::spawn(move || pump_reader(reader, tx, false));

    let mut output_buf: Vec<u8> = Vec::new();
    let started = Instant::now();
    let mut timed_out = false;
    let exit_code;

    let drain = |rx: &std::sync::mpsc::Receiver<(bool, Vec<u8>)>,
                     output_buf: &mut Vec<u8>,
                     on_output: &mut dyn FnMut(&str)| {
        while let Ok((_, bytes)) = rx.try_recv() {
            let text = strip_ansi(&String::from_utf8_lossy(&bytes));
            output_buf.extend_from_slice(&bytes);
            if !text.is_empty() {
                on_output(&text);
            }
        }
    };

    loop {
        drain(&rx, &mut output_buf, &mut on_output);
        match child.try_wait() {
            Ok(Some(code)) => {
                exit_code = code;
                break;
            }
            Ok(None) => {}
            Err(e) => return Err(anyhow!("等待 CLI 进程失败（{command}）: {e}")),
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        if cancelled || started.elapsed() >= timeout {
            timed_out = !cancelled;
            let _ = child.kill();
            exit_code = -1;
            break;
        }
        std::thread::sleep(STREAM_POLL_INTERVAL);
    }

    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, bytes)) => {
                let text = strip_ansi(&String::from_utf8_lossy(&bytes));
                output_buf.extend_from_slice(&bytes);
                if !text.is_empty() {
                    on_output(&text);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    Ok(CliRunOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&output_buf).into_owned(),
        stderr: String::new(),
        timed_out,
    })
}

/// 流式执行 `auth` 步骤：`skipIf` 成功则跳过；某步失败 / 超时 / 被取消即停止。
///
/// `extra_env` 为连接器运行环境（`CONNECTOR_DIR` / `POINTER_API_BASE` /
/// `POINTER_ADMIN_TOKEN_FILE`，容器档位为环境内路径，local 档位为宿主路径），
/// 覆盖包内 `cli.env` 同名键。
pub fn run_auth_steps_streaming(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    cancel: &AtomicBool,
    extra_env: &BTreeMap<String, String>,
    on_output: &mut dyn FnMut(&str),
) -> Result<Vec<CliRunOutput>> {
    let steps = auth_steps(cli, platform);
    if steps.is_empty() {
        return Err(anyhow!("该连接器在平台 `{platform}` 上没有 auth 命令"));
    }
    let extra = merge_extra_env(cli_extra_env(cli), extra_env);
    let mut outputs = Vec::new();
    for step in steps {
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("已取消"));
        }
        if let Some(skip) = &step.skip_if {
            let probe = run_shell_command_streaming(
                env,
                skip,
                &extra,
                timeout,
                cancel,
                |_| {},
            )?;
            if cancel.load(Ordering::Relaxed) {
                return Err(anyhow!("已取消"));
            }
            if probe.success() {
                log::info!(
                    "connector cli: 跳过 auth 步骤（skipIf 成功）: {}",
                    step.command
                );
                continue;
            }
        }
        log::info!("connector cli: 执行 auth 步骤: {}", step.command);
        let out = run_shell_command_streaming(env, &step.command, &extra, timeout, cancel, |chunk| {
            on_output(chunk)
        })?;
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("已取消"));
        }
        if out.timed_out {
            return Err(anyhow!("auth 步骤超时（{}s）: {}", timeout.as_secs(), step.command));
        }
        if !out.success() {
            return Err(anyhow!(
                "auth 步骤失败（exit={}）: {}",
                out.exit_code,
                cli_error_detail(&out)
            ));
        }
        outputs.push(out);
    }
    Ok(outputs)
}

/// 流式执行 `init` 命令（安装 CLI），实时回传安装进度。
///
/// `extra_env` 为连接器运行环境（`CONNECTOR_DIR` / `POINTER_API_BASE` /
/// `POINTER_ADMIN_TOKEN_FILE`，容器档位为环境内路径，local 档位为宿主路径），
/// 覆盖包内 `cli.env` 同名键。
pub fn run_init_streaming(
    env: &dyn Environment,
    cli: &CliConfig,
    platform: &str,
    timeout: Duration,
    cancel: &AtomicBool,
    extra_env: &BTreeMap<String, String>,
    on_output: &mut dyn FnMut(&str),
) -> Result<CliRunOutput> {
    let cmd = init_command(cli, platform)
        .ok_or_else(|| anyhow!("该连接器在平台 `{platform}` 上没有 init 命令"))?;
    let extra = merge_extra_env(cli_extra_env(cli), extra_env);
    run_shell_command_streaming(env, &cmd, &extra, timeout, cancel, on_output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::manifest::parse_cli_config;

    fn zspace_cli() -> CliConfig {
        parse_cli_config(
            r#"{
                "init": {"darwin":"echo init","linux":"echo init","win32":"echo init"},
                "auth": {"darwin":"echo auth","linux":"echo auth","win32":"echo auth"},
                "status": {"darwin":"echo status","linux":"echo status","win32":"echo status"},
                "unAuth": {"darwin":"echo out","linux":"echo out","win32":"echo out"},
                "statusMatch": "Authenticated",
                "authUrlDomain": "oauth.zconnect.cn"
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn platform_selection_and_aliases() {
        let cli = zspace_cli();
        assert_eq!(init_command(&cli, "darwin").as_deref(), Some("echo init"));
        assert_eq!(un_auth_command(&cli, "win32").as_deref(), Some("echo out"));
        assert_eq!(status_command(&cli, "linux").as_deref(), Some("echo status"));
        let mut cmd = PlatformCommand::default();
        cmd.by_platform.insert(
            "windows".into(),
            super::super::manifest::CommandLines::One("echo win".into()),
        );
        assert_eq!(cmd.for_platform("win32").as_deref(), Some("echo win"));
        assert_eq!(platform_command(Some(&cmd), "darwin"), None);
    }

    #[test]
    fn parses_and_compares_versions() {
        assert_eq!(
            parse_version("lark-cli version 1.2.3"),
            Some(Version { major: 1, minor: 2, patch: 3 })
        );
        assert_eq!(
            parse_version("v3.8.7-beta.1"),
            Some(Version { major: 3, minor: 8, patch: 7 })
        );
        assert_eq!(parse_version("3.9"), Some(Version { major: 3, minor: 9, patch: 0 }));
        assert_eq!(parse_version("no version here"), None);
        assert!(version_satisfies(
            Version { major: 1, minor: 0, patch: 98 },
            Version { major: 1, minor: 0, patch: 98 }
        ));
        assert!(!version_satisfies(
            Version { major: 1, minor: 0, patch: 97 },
            Version { major: 1, minor: 0, patch: 98 }
        ));
    }

    #[test]
    fn status_match_regex_and_json() {
        let cli = zspace_cli();
        let ok = CliRunOutput {
            exit_code: 0,
            stdout: "Status: Authenticated as alice".into(),
            stderr: String::new(),
            timed_out: false,
        };
        assert!(status_output_matches(&cli, &ok));
        let bad = CliRunOutput {
            exit_code: 0,
            stdout: "Not authenticated".into(),
            stderr: String::new(),
            timed_out: false,
        };
        assert!(!status_output_matches(&cli, &bad));

        let wecom = parse_cli_config(r#"{"statusMatch":"\\bauthorized\\b"}"#).unwrap();
        assert!(status_output_matches(
            &wecom,
            &CliRunOutput {
                exit_code: 0,
                stdout: "ok: authorized user".into(),
                stderr: String::new(),
                timed_out: false,
            }
        ));
        assert!(!status_output_matches(
            &wecom,
            &CliRunOutput {
                exit_code: 0,
                stdout: "unauthorized".into(),
                stderr: String::new(),
                timed_out: false,
            }
        ));

        let feishu = parse_cli_config(r#"{"statusMatchJson":{"identity":"user"}}"#).unwrap();
        assert!(status_output_matches(
            &feishu,
            &CliRunOutput {
                exit_code: 0,
                stdout: r#"{"identity":"user","name":"alice"}"#.into(),
                stderr: String::new(),
                timed_out: false,
            }
        ));
        assert!(!status_output_matches(
            &feishu,
            &CliRunOutput {
                exit_code: 0,
                stdout: r#"{"identity":"bot"}"#.into(),
                stderr: String::new(),
                timed_out: false,
            }
        ));
        // 无匹配配置：看退出码。
        let cloudbase = parse_cli_config(r#"{"status":{"darwin":"echo ok"}}"#).unwrap();
        assert!(status_output_matches(
            &cloudbase,
            &CliRunOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
            }
        ));
        assert!(!status_output_matches(
            &cloudbase,
            &CliRunOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "boom".into(),
                timed_out: false,
            }
        ));
    }

    #[test]
    fn auth_steps_single_and_array() {
        let cli = zspace_cli();
        let steps = auth_steps(&cli, "darwin");
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].command, "echo auth");
        assert!(!steps[0].auth_wait_for_exit);

        let feishu = parse_cli_config(
            r#"{
                "auth": [
                  {"command":{"darwin":"echo init"},"skipIf":{"darwin":"echo skip"},"authWaitForExit":true,"authUrlDomain":"open.feishu.cn"},
                  {"command":{"darwin":"echo login"},"authWaitForExit":true,"authUrlDomain":"accounts.feishu.cn"}
                ]
            }"#,
        )
        .unwrap();
        let steps = auth_steps(&feishu, "darwin");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].skip_if.as_deref(), Some("echo skip"));
        assert_eq!(steps[0].auth_url_domain.as_deref(), Some("open.feishu.cn"));
        assert!(steps[1].auth_wait_for_exit);
        assert!(auth_steps(&feishu, "linux").is_empty());
    }

    #[test]
    fn runs_mock_scripts_for_status_version_and_auth() {
        if crate::env::skip_test_without_posix_shell("connector cli runs_mock_scripts") {
            return;
        }
        let env = crate::env::process_io();
        let cli = parse_cli_config(
            r#"{
                "init": {"darwin":"echo installed","linux":"echo installed"},
                "versionCheck": {"command":{"darwin":"echo 1.2.3","linux":"echo 1.2.3"},"minVersion":"1.0.0"},
                "auth": [
                  {"command":{"darwin":"echo logged-in","linux":"echo logged-in"},"skipIf":{"darwin":"exit 1","linux":"exit 1"}},
                  {"command":{"darwin":"echo second","linux":"echo second"}}
                ],
                "status": {"darwin":"echo Authenticated","linux":"echo Authenticated"},
                "statusMatch": "Authenticated",
                "unAuth": {"darwin":"echo removed","linux":"echo removed"}
            }"#,
        )
        .unwrap();
        let platform = if cfg!(target_os = "windows") { "win32" } else { "linux" };
        let timeout = Duration::from_secs(5);
        assert_eq!(
            check_status(env.as_ref(), &cli, platform, timeout).unwrap(),
            CliStatus::Connected
        );
        assert_eq!(
            check_version(env.as_ref(), &cli, platform, timeout).unwrap(),
            Some(true)
        );
        assert!(run_init(env.as_ref(), &cli, platform, timeout).unwrap().success());
        assert!(run_un_auth(env.as_ref(), &cli, platform, timeout).unwrap().success());
        let outputs = run_auth_steps(env.as_ref(), &cli, platform, timeout).unwrap();
        assert_eq!(outputs.len(), 2);
        assert!(outputs[0].stdout.contains("logged-in"));
        assert!(outputs[1].stdout.contains("second"));
    }

    #[test]
    fn status_unknown_when_no_status_command() {
        let cli = parse_cli_config(r#"{"init":{"darwin":"echo x"}}"#).unwrap();
        let env = crate::env::process_io();
        assert_eq!(
            check_status(env.as_ref(), &cli, "darwin", Duration::from_secs(1)).unwrap(),
            CliStatus::Unknown
        );
    }

    #[test]
    fn view_structs_serialize_camel_case() {
        assert_eq!(CliStatus::Connected.as_str(), "connected");
        assert_eq!(CliStatus::Disconnected.as_str(), "disconnected");
        assert_eq!(CliStatus::Unknown.as_str(), "unknown");

        let view = CliStatusView {
            status: CliStatus::Connected.as_str().to_string(),
            version_ok: Some(true),
            ..Default::default()
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["status"], "connected");
        assert_eq!(json["versionOk"], true);
        assert!(json.get("version_ok").is_none(), "{json}");

        let none = CliStatusView {
            status: CliStatus::Unknown.as_str().to_string(),
            version_ok: None,
            ..Default::default()
        };
        let json = serde_json::to_value(&none).unwrap();
        assert!(json["versionOk"].is_null(), "{json}");

        let started = serde_json::to_value(CliActionStarted { started: true }).unwrap();
        assert_eq!(started["started"], true);

        let result: CliCommandResult = CliRunOutput {
            exit_code: 3,
            stdout: "out".into(),
            stderr: "err".into(),
            timed_out: true,
        }
        .into();
        assert!(!result.success);
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["exitCode"], 3);
        assert_eq!(json["timedOut"], true);
        assert_eq!(json["success"], false);
        assert_eq!(json["stdout"], "out");
        assert_eq!(json["stderr"], "err");
        // 新增字段带 serde default，旧响应反序列化仍可用。
        let old: CliStatusView = serde_json::from_str(r#"{"status":"connected","versionOk":true}"#).unwrap();
        assert_eq!(old.status, "connected");
        assert!(!old.installed);
        assert_eq!(old.auth_state, "");
        assert!(old.auth_url.is_none());
    }

    #[test]
    fn strips_ansi_and_extracts_auth_url() {
        let raw = "\u{1b}[36mhttps://open.feishu.cn/page/cli?user_code=ABC-123\u{1b}[0m\n等待配置应用...\n";
        let plain = strip_ansi(raw);
        assert!(plain.starts_with("https://open.feishu.cn/page/cli?user_code=ABC-123"));
        assert!(!plain.contains('\u{1b}'));
        let domains = vec!["open.feishu.cn".to_string()];
        assert_eq!(
            extract_url_preferring(&plain, &domains).as_deref(),
            Some("https://open.feishu.cn/page/cli?user_code=ABC-123")
        );

        // 域名优先：先出现的其他链接不抢占授权链接。
        let mixed = "docs: https://example.com/help\n请访问 https://work.weixin.qq.com/ai/qc/gen?code=xyz。";
        assert_eq!(
            extract_url_preferring(mixed, &["work.weixin.qq.com".to_string()]).as_deref(),
            Some("https://work.weixin.qq.com/ai/qc/gen?code=xyz")
        );
        // 没有匹配域名时退回第一个链接。
        assert_eq!(
            extract_url_preferring(mixed, &["other.test".to_string()]).as_deref(),
            Some("https://example.com/help")
        );
        assert!(extract_url_preferring("no url here", &[]).is_none());
    }

    #[test]
    fn runtime_output_is_capped() {
        let mut rt = CliActionRuntime::running();
        assert!(rt.is_running());
        let chunk = "a".repeat(4096);
        for _ in 0..8 {
            rt.append_output(&chunk);
        }
        assert_eq!(rt.output.len(), CLI_OUTPUT_CAP);
        rt.append_output("more");
        assert_eq!(rt.output.len(), CLI_OUTPUT_CAP);
        rt.request_cancel();
        assert!(rt.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn logout_treats_not_configured_as_success() {
        let not_configured = CliRunOutput {
            exit_code: 3,
            stdout: r#"{"ok":false,"error":{"type":"config","subtype":"not_configured","message":"no config"}}"#.into(),
            stderr: String::new(),
            timed_out: false,
        };
        assert!(logout_succeeded(&not_configured));
        let result = logout_result(not_configured);
        assert!(result.success);
        assert!(result.message.is_none());

        let failed = CliRunOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: r#"{"ok":false,"error":{"type":"network","message":"cannot reach server"}}"#.into(),
            timed_out: false,
        };
        assert!(!logout_succeeded(&failed));
        let result = logout_result(failed);
        assert!(!result.success);
        assert_eq!(result.message.as_deref(), Some("cannot reach server"));
    }

    #[test]
    fn auth_output_error_prefers_configured_then_json_then_error_line() {
        let cli = parse_cli_config(
            r#"{"auth":{"darwin":"echo auth","linux":"echo auth","win32":"echo auth"}}"#,
        )
        .unwrap();
        assert_eq!(
            auth_output_error(&cli, "URL will expire\nError: rpc error: bad token\n").as_deref(),
            Some("rpc error: bad token")
        );
        assert_eq!(
            auth_output_error(&cli, r#"{"error":"parameter/error","message":"State parameter error"}"#)
                .as_deref(),
            Some("State parameter error")
        );
        assert_eq!(auth_output_error(&cli, "Logged in as user\n"), None);
    }

    #[test]
    fn cleanup_error_message_matches_policy_pattern() {
        let cli = parse_cli_config(
            r#"{"authFailureCleanups":[{"errorPattern":"\"type\"\\s*:\\s*\"policy\"[\\s\\S]*\"code\"\\s*:\\s*21001","errorMessage":"仅支持飞书/Lark 账号登录"}]}"#,
        )
        .unwrap();
        let text = r#"{"type":"policy","code":21001}"#;
        assert_eq!(
            cleanup_error_message(&cli, text).as_deref(),
            Some("仅支持飞书/Lark 账号登录")
        );
        assert!(cleanup_error_message(&cli, "other error").is_none());
    }

    #[test]
    fn streaming_command_streams_output_and_url() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming") {
            return;
        }
        let env = crate::env::process_io();
        let cancel = AtomicBool::new(false);
        let mut chunks = String::new();
        let out = run_shell_command_streaming(
            env.as_ref(),
            "echo 'visit https://open.feishu.cn/page/cli?x=1'; echo progress >&2",
            &BTreeMap::new(),
            Duration::from_secs(5),
            &cancel,
            |c| chunks.push_str(c),
        )
        .unwrap();
        assert!(out.success(), "{out:?}");
        assert!(out.stdout.contains("open.feishu.cn"));
        assert!(out.stderr.contains("progress"));
        assert!(chunks.contains("open.feishu.cn"), "on_output 应实时收到输出: {chunks:?}");
        assert!(extract_url_preferring(&chunks, &[]).is_some());
    }

    #[test]
    fn streaming_cancel_kills_process_group() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming cancel") {
            return;
        }
        let env = crate::env::process_io();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run_shell_command_streaming(
            env.as_ref(),
            "echo started; sleep 30",
            &BTreeMap::new(),
            Duration::from_secs(20),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert!(!out.success(), "被取消的命令不应算成功: {out:?}");
        assert!(!out.timed_out, "取消不应标记为超时: {out:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "取消应尽快终止进程，实际耗时 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn streaming_timeout_kills_process() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming timeout") {
            return;
        }
        let env = crate::env::process_io();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let out = run_shell_command_streaming(
            env.as_ref(),
            "sleep 30",
            &BTreeMap::new(),
            Duration::from_millis(300),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert!(out.timed_out, "{out:?}");
        assert!(!out.success());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn streaming_in_env_merges_stderr_and_preserves_exit_code() {
        if crate::env::skip_test_without_posix_shell("connector cli env streaming") {
            return;
        }
        let env = crate::env::process_io();
        let cancel = AtomicBool::new(false);
        let mut chunks = String::new();
        let out = run_shell_command_streaming_in_env(
            env.as_ref(),
            "echo out; echo err >&2; exit 3",
            &BTreeMap::new(),
            Duration::from_secs(5),
            &cancel,
            |c| chunks.push_str(c),
        )
        .unwrap();
        assert_eq!(out.exit_code, 3, "{out:?}");
        assert!(out.stdout.contains("out"), "{out:?}");
        assert!(out.stdout.contains("err"), "{out:?}");
        assert!(chunks.contains("err"), "{chunks:?}");
    }

    #[test]
    fn auth_steps_streaming_captures_url_and_failure() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming auth") {
            return;
        }
        let env = crate::env::process_io();
        let platform = if cfg!(target_os = "windows") { "win32" } else { "linux" };
        let ok_cmd = "echo 'https://accounts.feishu.cn/login?code=42'";
        let ok_cli = parse_cli_config(&format!(
            r#"{{"auth":{{"{platform}":{}}},"authUrlDomain":"accounts.feishu.cn"}}"#,
            serde_json::to_string(ok_cmd).unwrap()
        ))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let mut output = String::new();
        let outs = run_auth_steps_streaming(
            env.as_ref(),
            &ok_cli,
            platform,
            Duration::from_secs(5),
            &cancel,
            &BTreeMap::new(),
            &mut |c| output.push_str(c),
        )
        .unwrap();
        assert_eq!(outs.len(), 1);
        let domains = vec!["accounts.feishu.cn".to_string()];
        assert_eq!(
            extract_url_preferring(&output, &domains).as_deref(),
            Some("https://accounts.feishu.cn/login?code=42")
        );

        let bad_cmd = r#"echo '{"ok":false,"error":{"message":"denied"}}' >&2; exit 2"#;
        let bad_cli = parse_cli_config(&format!(
            r#"{{"auth":{{"{platform}":{}}}}}"#,
            serde_json::to_string(bad_cmd).unwrap()
        ))
        .unwrap();
        let err = run_auth_steps_streaming(
            env.as_ref(),
            &bad_cli,
            platform,
            Duration::from_secs(5),
            &cancel,
            &BTreeMap::new(),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("denied"), "{err:#}");
    }

    #[test]
    fn env_injection_reaches_status_un_auth_and_streaming_auth() {
        if crate::env::skip_test_without_posix_shell("connector cli env injection") {
            return;
        }
        let env = crate::env::process_io();
        let platform = if cfg!(target_os = "windows") { "win32" } else { "linux" };
        let cli = parse_cli_config(&format!(
            r#"{{
                "status": {{"{platform}":"echo $CONNECTOR_DIR"}},
                "statusMatch": "system-connectors/pointer-admin",
                "unAuth": {{"{platform}":"echo $POINTER_ADMIN_TOKEN_FILE"}}
            }}"#
        ))
        .unwrap();
        let mut extra = BTreeMap::new();
        extra.insert(
            "CONNECTOR_DIR".to_string(),
            "/data/system-connectors/pointer-admin".to_string(),
        );
        extra.insert(
            "POINTER_ADMIN_TOKEN_FILE".to_string(),
            "/data/pointer-admin/auth.json".to_string(),
        );

        let status = check_status_with_env(
            env.as_ref(),
            &cli,
            platform,
            Duration::from_secs(5),
            &extra,
        )
        .unwrap();
        assert_eq!(status, CliStatus::Connected);

        let out = run_un_auth_with_env(
            env.as_ref(),
            &cli,
            platform,
            Duration::from_secs(5),
            &extra,
        )
        .unwrap();
        assert!(out.success(), "{out:?}");
        assert!(out.stdout.contains("/data/pointer-admin/auth.json"), "{out:?}");

        let auth_cli = parse_cli_config(&format!(
            r#"{{"auth":{{"{platform}":"echo $CONNECTOR_DIR"}}}}"#
        ))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let mut output = String::new();
        run_auth_steps_streaming(
            env.as_ref(),
            &auth_cli,
            platform,
            Duration::from_secs(5),
            &cancel,
            &extra,
            &mut |c| output.push_str(c),
        )
        .unwrap();
        assert!(
            output.contains("/data/system-connectors/pointer-admin"),
            "{output:?}"
        );
    }

    #[test]
    fn init_streaming_streams_install_progress() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming init") {
            return;
        }
        let env = crate::env::process_io();
        let platform = if cfg!(target_os = "windows") { "win32" } else { "linux" };
        let init_cmd = "echo installing; echo done";
        let cli = parse_cli_config(&format!(
            r#"{{"init":{{"{platform}":{}}}}}"#,
            serde_json::to_string(init_cmd).unwrap()
        ))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let mut output = String::new();
        let out = run_init_streaming(
            env.as_ref(),
            &cli,
            platform,
            Duration::from_secs(5),
            &cancel,
            &BTreeMap::new(),
            &mut |c| output.push_str(c),
        )
        .unwrap();
        assert!(out.success(), "{out:?}");
        assert!(output.contains("installing"), "{output:?}");
        assert!(output.contains("done"), "{output:?}");
    }

    #[test]
    fn init_streaming_injects_connector_runtime_env() {
        if crate::env::skip_test_without_posix_shell("connector cli streaming init env") {
            return;
        }
        let env = crate::env::process_io();
        let platform = if cfg!(target_os = "windows") { "win32" } else { "linux" };
        let cli = parse_cli_config(&format!(
            r#"{{"init":{{"{platform}":"echo $CONNECTOR_DIR"}}}}"#
        ))
        .unwrap();
        let mut extra = BTreeMap::new();
        extra.insert(
            "CONNECTOR_DIR".to_string(),
            "/data/system-connectors/pointer-admin".to_string(),
        );
        let cancel = AtomicBool::new(false);
        let mut output = String::new();
        let out = run_init_streaming(
            env.as_ref(),
            &cli,
            platform,
            Duration::from_secs(5),
            &cancel,
            &extra,
            &mut |c| output.push_str(c),
        )
        .unwrap();
        assert!(out.success(), "{out:?}");
        assert!(
            output.contains("/data/system-connectors/pointer-admin"),
            "{output:?}"
        );
    }
}
