//! 登录后异步钩子：`PostUserLogin`（服务端作用域插件的扩展点）。
//!
//! 为什么需要这个模块：登录成功是「这台机器上一个新用户开始存在」的唯一时刻，
//! 而用户级插件此时还没有任何会话环境（沙箱没绑、用户树刚建），工具 hooks 那条
//! 链路完全走不通。所以登录后钩子刻意做成**宿主进程**执行、**不阻塞登录**：
//!
//! ```text
//! issue_session（cookie 已写）
//!   └─ dispatch_post_user_login(uid)      ← 立即返回
//!        └─ tokio::spawn
//!             └─ Semaphore(8)              ← 超出排队，不丢
//!                  └─ 每个 server 插件 × 每条 PostUserLogin
//!                       └─ cwd=用户默认工作区，env=POINTER_*
//! ```
//!
//! 三条硬约束（设计上的取舍，不是遗漏）：
//!
//! 1. **只认服务端作用域插件**（`{app_data}/server-plugins`）。用户级插件声明了
//!    也忽略并 warn——登录时它既没被授权，也没有可解析的用户树。
//! 2. **失败绝不影响登录**：脚本非零退出、超时、解析失败都只记日志（审计行）。
//! 3. **热重载但不崩**：每次派发前 `stat` `hooks/hooks.json` 与命令脚本的
//!    mtime/len；变了就重新解析，解析失败保留上一份可用配置并 warn。
//! 4. **两个身份不混用**：`SESSION_USER_ID` 覆盖只改「登录外部系统用的身份」
//!    （`POINTER_USER_ID` / `--user-id`）；`POINTER_USER_KEY`、`POINTER_WORKSPACE`
//!    与进程 cwd 始终是**真实登录用户**的。否则管理员设了覆盖后，钩子会把 token
//!    写进被覆盖者的工作区，管理员自己的容器里读不到。
//!
//! 进程执行复用 [`crate::plugins::hooks::run_script_with_timeout`]：同一套
//! 「相对插件根目录解析命令 → 限时执行 → 超时 kill → 捕获 stdout/stderr」语义，
//! 只是宿主进程而不是沙箱内进程（登录时还没有会话环境）。

use crate::plugins::hooks::{post_user_login_entries, run_script_with_timeout, HookEntry};
use crate::plugins::PluginScope;
use anyhow::{bail, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// 同时执行的登录后 hook 上限（超出的排队，不丢弃）。
pub const MAX_CONCURRENT_LOGIN_HOOKS: usize = 8;

/// 调试用的会话用户覆盖变量（只有管理员能用，见 [`resolve_session_user_id`]）。
pub const SESSION_USER_ID_ENV: &str = "SESSION_USER_ID";

/// 单条 hook 的执行结果（审计 / 单测观察用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginHookOutcome {
    pub plugin_id: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
}

impl LoginHookOutcome {
    fn failed(&self) -> bool {
        self.timed_out || self.exit_code != Some(0)
    }
}

/// 主动触发（`trigger_plugin_hooks`）的单条 hook 执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHookOutcome {
    pub plugin_id: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub stdout: String,
    pub stderr: String,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// 派发
// ---------------------------------------------------------------------------

/// 登录成功后派发 `PostUserLogin`（**不 await**：登录立即返回）。
///
/// `login_user_id` 是真实登录用户（工作区来源）；`SESSION_USER_ID` 覆盖只影响
/// 钩子看到的登录身份，见 [`run_post_user_login_hooks`]。
/// 目录取 `[plugins] server_dir` 或 `{app_data}/server-plugins`；没有 tokio
/// runtime 时只 warn（不会把登录搞挂）。
pub fn dispatch_post_user_login(login_user_id: &str) {
    let server_dir = match crate::plugins::server_plugins_dir() {
        Ok(dir) => dir,
        Err(error) => {
            log::warn!("login_hooks: 服务端插件目录不可用，跳过派发: {error:#}");
            return;
        }
    };
    dispatch_post_user_login_in(&server_dir, login_user_id);
}

/// [`dispatch_post_user_login`] 的可注入目录版本（单测用）。
pub fn dispatch_post_user_login_in(server_dir: &Path, login_user_id: &str) {
    let login_user = login_user_id.trim().to_string();
    let server_dir = server_dir.to_path_buf();
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        log::warn!(
            "login_hooks: 没有 tokio runtime，跳过 PostUserLogin 派发 login_user={login_user}"
        );
        return;
    };
    handle.spawn(async move {
        let outcomes = run_post_user_login_hooks(&server_dir, &login_user).await;
        log::info!(
            "login_hooks: 派发完成 login_user={} hooks={}",
            login_user,
            outcomes.len()
        );
    });
}

/// 同步执行一轮 `PostUserLogin`（`dispatch_*` 的后台任务本体；单测直接 await）。
///
/// 每个 hook 一个 tokio 任务，用全局 [`Semaphore`] 把并发压在
/// [`MAX_CONCURRENT_LOGIN_HOOKS`]，超出部分排队而不是丢弃。
///
/// `login_user_id` 是**真实登录用户**：工作区 / cwd / `POINTER_USER_KEY` 都取它。
/// 只有「登录外部系统用的身份」（`POINTER_USER_ID` 与 `--user-id`）才允许被
/// [`SESSION_USER_ID_ENV`] 覆盖成 [`effective_session_user_id`] 的结果。
pub async fn run_post_user_login_hooks(
    server_dir: &Path,
    login_user_id: &str,
) -> Vec<LoginHookOutcome> {
    let login_user = login_user_id.trim().to_string();
    let user_id = effective_session_user_id(&login_user);
    let plugin_dirs = match crate::plugins::discover_server_plugin_dirs(server_dir) {
        Ok(dirs) => dirs,
        Err(error) => {
            log::warn!(
                "login_hooks: 扫描服务端插件目录 {} 失败: {error:#}",
                server_dir.display()
            );
            return Vec::new();
        }
    };
    if plugin_dirs.is_empty() {
        return Vec::new();
    }
    // 工作区永远属于真实登录用户：覆盖身份只是「登录外部系统用谁」。
    let workspace = match default_user_workspace(&login_user) {
        Ok(dir) => dir,
        Err(error) => {
            log::warn!("login_hooks: 用户 {login_user} 默认工作区不可用: {error:#}");
            return Vec::new();
        }
    };
    let env = hook_env(&user_id, &login_user, &workspace);
    let workspace_arg = workspace.to_string_lossy().to_string();

    let mut jobs = Vec::new();
    for plugin_dir in plugin_dirs {
        let plugin_id = plugin_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("unknown")
            .to_string();
        for entry in cached_login_hooks(&plugin_dir) {
            jobs.push(LoginHookJob {
                plugin_id: plugin_id.clone(),
                command: entry.command.clone(),
                plugin_dir: plugin_dir.clone(),
                timeout_ms: entry.timeout(),
                login_user_id: login_user.clone(),
                user_id: user_id.clone(),
                args: vec![
                    "--user-id".to_string(),
                    user_id.clone(),
                    "--workspace".to_string(),
                    workspace_arg.clone(),
                ],
                cwd: workspace.clone(),
                env: env.clone(),
            });
        }
    }
    if jobs.is_empty() {
        return Vec::new();
    }
    log::info!(
        "login_hooks: 派发 login_user={login_user} effective_user={user_id} jobs={} (cap={MAX_CONCURRENT_LOGIN_HOOKS})",
        jobs.len()
    );

    let mut tasks = Vec::with_capacity(jobs.len());
    for job in jobs {
        tasks.push(tokio::spawn(execute_login_hook(job)));
    }
    let mut outcomes = Vec::with_capacity(tasks.len());
    for task in tasks {
        match task.await {
            Ok(Some(outcome)) => outcomes.push(outcome),
            Ok(None) => {}
            Err(error) => log::warn!("login_hooks: hook 任务异常: {error}"),
        }
    }
    outcomes
}

struct LoginHookJob {
    plugin_id: String,
    command: String,
    plugin_dir: PathBuf,
    timeout_ms: u64,
    /// 真实登录用户（工作区 / cwd / `POINTER_USER_KEY` 的来源）。
    login_user_id: String,
    /// 登录外部系统用的身份（可能被 `SESSION_USER_ID` 覆盖）。
    user_id: String,
    args: Vec<String>,
    cwd: PathBuf,
    env: Vec<(String, String)>,
}

struct HookRunResult {
    exit_code: Option<i32>,
    timed_out: bool,
    duration_ms: u128,
    stdout: String,
    stderr: String,
    error: Option<String>,
}

async fn run_hook_job(job: &LoginHookJob) -> Option<HookRunResult> {
    let semaphore = login_hook_semaphore();
    // 信号量只在进程退出时关闭，拿不到许可意味着运行时正在收尾。
    let Ok(_permit) = semaphore.acquire().await else {
        log::warn!("login_hooks: 并发信号量已关闭，跳过 plugin={}", job.plugin_id);
        return None;
    };
    // 测试专用并发探针：拿到许可后才算「在跑」，守卫在函数返回时自动离场。
    // `cfg(test)` 之外这一行不存在，生产构建零影响。
    #[cfg(test)]
    let _probe_guard = probe::EnterGuard::new();
    let started = Instant::now();
    // 登录后 hook 跑在宿主进程上（登录发生在任何用户会话绑定之前），插件目录在
    // `{app_data}/server-plugins`，按宿主环境解析命令路径与执行。
    let host_io = crate::env::process_io();
    let result = run_script_with_timeout(crate::plugins::hooks::ScriptRunSpec {
        io: host_io.as_ref(),
        plugin_dir: &job.plugin_dir,
        command: &job.command,
        args: job.args.clone(),
        cwd: Some(&job.cwd),
        env: job.env.clone(),
        timeout_ms: job.timeout_ms,
    })
    .await;
    let duration_ms = started.elapsed().as_millis();
    Some(match result {
        Ok(out) => HookRunResult {
            exit_code: out.code,
            timed_out: out.timed_out,
            duration_ms,
            stdout: out.stdout,
            stderr: out.stderr,
            error: None,
        },
        Err(error) => HookRunResult {
            exit_code: None,
            timed_out: false,
            duration_ms,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(format!("{error:#}")),
        },
    })
}

async fn execute_login_hook(job: LoginHookJob) -> Option<LoginHookOutcome> {
    let run = run_hook_job(&job).await?;
    // 日志里两个身份同时出现：真实登录用户决定工作区，effective 只是登录身份。
    let login_user = job.login_user_id.as_str();
    let effective_user = job.user_id.as_str();
    let stdout = run.stdout.trim();
    let stderr = run.stderr.trim();
    if !stdout.is_empty() {
        log::info!(
            "login_hooks: plugin={} login_user={login_user} effective_user={effective_user} stdout: {stdout}",
            job.plugin_id
        );
    }
    if !stderr.is_empty() {
        log::warn!(
            "login_hooks: plugin={} login_user={login_user} effective_user={effective_user} stderr: {stderr}",
            job.plugin_id
        );
    }
    if let Some(error) = &run.error {
        log::warn!(
            "login_hooks: plugin={} login_user={login_user} effective_user={effective_user} 执行失败（不影响登录）: {error}",
            job.plugin_id
        );
    }
    let outcome = LoginHookOutcome {
        plugin_id: job.plugin_id.clone(),
        command: job.command.clone(),
        exit_code: run.exit_code,
        timed_out: run.timed_out,
        duration_ms: run.duration_ms,
    };
    if outcome.failed() {
        log::warn!(
            "login_hooks: plugin={} login_user={login_user} effective_user={effective_user} 失败（不影响登录）exit={:?} timed_out={} duration_ms={}",
            job.plugin_id,
            run.exit_code,
            run.timed_out,
            run.duration_ms
        );
    }
    // 审计：每次执行一条（两个身份 / 插件 / 退出码 / 耗时）。
    log::info!(
        "login_hooks: audit login_user={login_user} effective_user={effective_user} plugin={} command={} exit={:?} timed_out={} duration_ms={}",
        job.plugin_id,
        job.command,
        run.exit_code,
        run.timed_out,
        run.duration_ms
    );
    Some(outcome)
}

async fn execute_ondemand_hook(job: LoginHookJob) -> Option<PluginHookOutcome> {
    let run = run_hook_job(&job).await?;
    let login_user = job.login_user_id.as_str();
    let effective_user = job.user_id.as_str();
    if let Some(error) = &run.error {
        log::warn!(
            "trigger_plugin_hooks: plugin={} login_user={login_user} effective_user={effective_user} 执行失败: {error}",
            job.plugin_id
        );
    }
    log::info!(
        "trigger_plugin_hooks: audit login_user={login_user} effective_user={effective_user} plugin={} command={} exit={:?} timed_out={} duration_ms={}",
        job.plugin_id,
        job.command,
        run.exit_code,
        run.timed_out,
        run.duration_ms
    );
    Some(PluginHookOutcome {
        plugin_id: job.plugin_id,
        command: job.command,
        exit_code: run.exit_code,
        timed_out: run.timed_out,
        duration_ms: run.duration_ms,
        stdout: run.stdout,
        stderr: run.stderr,
        error: run.error,
    })
}

/// 通过 `trigger_plugin_hooks` 主动触发服务端插件中 `ondemand: true` 的
/// `PostUserLogin` hook。只匹配 server scope，按 manifest id 或目录名匹配。
pub async fn trigger_plugin_hooks(
    plugin: &str,
    login_user_id: &str,
) -> Result<Vec<PluginHookOutcome>> {
    let server_dir = crate::plugins::server_plugins_dir()?;
    trigger_plugin_hooks_in(&server_dir, plugin, login_user_id).await
}

/// 主动触发审批判定：目标插件的 ondemand 条目里只要有一条
/// `requires_approval: true` 就需要审批；解析失败 / 插件不存在返回 false，
/// 交给实际工具调用返回正常错误。
pub fn plugin_ondemand_requires_approval(plugin: &str) -> bool {
    let Ok(server_dir) = crate::plugins::server_plugins_dir() else {
        return false;
    };
    plugin_ondemand_requires_approval_in(&server_dir, plugin)
}

/// [`plugin_ondemand_requires_approval`] 的可注入目录版本（单测用）。
pub fn plugin_ondemand_requires_approval_in(server_dir: &Path, plugin: &str) -> bool {
    match resolve_ondemand_plugin(server_dir, plugin) {
        Ok((_, _, entries)) => entries.iter().any(|entry| entry.requires_approval),
        Err(_) => false,
    }
}

fn resolve_ondemand_plugin(
    server_dir: &Path,
    plugin: &str,
) -> Result<(PathBuf, String, Vec<HookEntry>)> {
    let plugin = plugin.trim();
    if plugin.is_empty() {
        bail!("插件名不能为空");
    }
    let host = crate::env::process_io();
    let mut matches: Vec<(PathBuf, String)> = Vec::new();
    for dir in crate::plugins::discover_server_plugin_dirs(server_dir)? {
        let dir_name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("unknown")
            .to_string();
        let manifest = match crate::plugins::load_manifest(host.as_ref(), &dir) {
            Ok((manifest, _)) => manifest,
            Err(error) => {
                log::warn!(
                    "trigger_plugin_hooks: 跳过解析失败的插件 {}: {error:#}",
                    dir.display()
                );
                continue;
            }
        };
        if dir_name == plugin || manifest.plugin.id == plugin {
            matches.push((dir, manifest.plugin.id));
        }
    }
    if matches.is_empty() {
        bail!("未找到服务端插件 `{plugin}`（仅支持 server scope 插件）");
    }
    if matches.len() > 1 {
        let ids: Vec<String> = matches.iter().map(|(_, id)| id.clone()).collect();
        bail!("插件名 `{plugin}` 匹配到多个服务端插件: {}", ids.join(", "));
    }
    let (plugin_dir, plugin_id) = matches.remove(0);
    let entries: Vec<HookEntry> = cached_login_hooks(&plugin_dir)
        .into_iter()
        .filter(|entry| entry.ondemand)
        .collect();
    if entries.is_empty() {
        bail!(
            "服务端插件 `{plugin_id}` 没有允许主动触发的 hook（PostUserLogin 条目需设置 ondemand: true）"
        );
    }
    Ok((plugin_dir, plugin_id, entries))
}

/// [`trigger_plugin_hooks`] 的可注入目录版本（单测用）。
pub async fn trigger_plugin_hooks_in(
    server_dir: &Path,
    plugin: &str,
    login_user_id: &str,
) -> Result<Vec<PluginHookOutcome>> {
    let plugin = plugin.trim();
    if plugin.is_empty() {
        bail!("插件名不能为空");
    }
    let login_user = login_user_id.trim().to_string();
    if login_user.is_empty() {
        bail!("当前会话没有用户身份，无法触发服务端插件 hook");
    }

    let (plugin_dir, plugin_id, entries) = resolve_ondemand_plugin(server_dir, plugin)?;

    let user_id = effective_session_user_id(&login_user);
    let workspace = default_user_workspace(&login_user)?;
    let env = hook_env(&user_id, &login_user, &workspace);
    let workspace_arg = workspace.to_string_lossy().to_string();
    let mut outcomes = Vec::with_capacity(entries.len());
    for entry in entries {
        let job = LoginHookJob {
            plugin_id: plugin_id.clone(),
            command: entry.command.clone(),
            plugin_dir: plugin_dir.clone(),
            timeout_ms: entry.timeout(),
            login_user_id: login_user.clone(),
            user_id: user_id.clone(),
            args: vec![
                "--user-id".to_string(),
                user_id.clone(),
                "--workspace".to_string(),
                workspace_arg.clone(),
            ],
            cwd: workspace.clone(),
            env: env.clone(),
        };
        if let Some(outcome) = execute_ondemand_hook(job).await {
            outcomes.push(outcome);
        }
    }
    Ok(outcomes)
}

fn login_hook_semaphore() -> &'static Arc<tokio::sync::Semaphore> {
    static SEM: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_LOGIN_HOOKS)))
}

// ---------------------------------------------------------------------------
// 并发探针（只在 `cfg(test)` 下存在，生产产物里连符号都没有）
// ---------------------------------------------------------------------------

/// 进程内并发探针：统计「持有许可的临界区」里同时有多少个 hook。
///
/// 为什么不用子进程日志：那套测量依赖每个子进程都成功写下结束行、且写序严格
/// 反映真实时序。机器 fork 压力大时丢一条结束行，计数就只增不减，峰值虚高。
/// 进程内原子计数不受子进程调度影响，测的是 `execute_login_hook` 自己看到的并发。
#[cfg(test)]
mod probe {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 当前在临界区内的 hook 数。
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    /// 观察到的并发峰值。
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    /// 进入临界区的守卫：`Drop` 负责 `leave()`，因此任何提前 `return`、
    /// `?` 传播或 panic 展开都不会漏减。
    pub(super) struct EnterGuard(());

    impl EnterGuard {
        pub(super) fn new() -> Self {
            let running = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
            PEAK.fetch_max(running, Ordering::SeqCst);
            Self(())
        }
    }

    impl Drop for EnterGuard {
        fn drop(&mut self) {
            // `saturating_sub` 形式：`reset()` 若与其他测试的残留守卫交错，
            // 也不会下溢成一个巨大的数。
            let _ = RUNNING.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |running| {
                Some(running.saturating_sub(1))
            });
        }
    }

    pub(super) fn reset() {
        RUNNING.store(0, Ordering::SeqCst);
        PEAK.store(0, Ordering::SeqCst);
    }

    pub(super) fn peak() -> usize {
        PEAK.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// 用户 / 环境
// ---------------------------------------------------------------------------

/// 生效的会话用户 id：`SESSION_USER_ID` 覆盖**只对管理员生效**。
///
/// 覆盖来源只有该用户自己在设置界面的 `terminalEnvOverrides`（用户级）；
/// 不读取宿主进程环境变量。非管理员固定忽略。
pub fn effective_session_user_id(login_user_id: &str) -> String {
    let admin = is_admin_user(login_user_id);
    // 覆盖只来自该用户自己的设置（用户级），不读取宿主进程环境里的
    // `SESSION_USER_ID`：它是按会话/用户注入的，不能变成进程级全局状态。
    let override_uid = if admin {
        session_user_id_from_settings(login_user_id)
    } else {
        None
    };
    resolve_session_user_id(login_user_id, override_uid.as_deref(), admin)
}

fn session_user_id_from_settings(login_user_id: &str) -> Option<String> {
    crate::dotenv::terminal_env_overrides_for(Some(login_user_id))
        .into_iter()
        .find(|(key, _)| key == SESSION_USER_ID_ENV)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// [`effective_session_user_id`] 的纯函数形态（便于矩阵单测）。
pub(crate) fn resolve_session_user_id(
    login_user_id: &str,
    override_uid: Option<&str>,
    admin: bool,
) -> String {
    let login = login_user_id.trim();
    let Some(override_uid) = override_uid.map(str::trim).filter(|v| !v.is_empty()) else {
        return login.to_string();
    };
    if !admin {
        log::warn!(
            "login_hooks: 忽略 {SESSION_USER_ID_ENV} 覆盖（当前用户不是管理员）user={login}"
        );
        return login.to_string();
    }
    log::info!(
        "login_hooks: {SESSION_USER_ID_ENV} 覆盖生效 login={login} effective={override_uid}（工作区仍用 {login}）"
    );
    override_uid.to_string()
}

/// 当前登录用户是不是这台机器的管理员（与设置入口 / 会话列表同一判定）。
fn is_admin_user(session_user_id: &str) -> bool {
    crate::platform_auth::is_admin_session(
        false,
        crate::deployment_mode::is_standalone(),
        Some(session_user_id),
    )
}

/// 用户默认工作区：`{app_data}/users/{user_key}/home/.pointer/workspaces/default`（不存在则建）。
///
/// 路径的唯一来源是 [`crate::user_data_paths::default_user_workspace`]——默认项目、
/// 会话回退、子代理委派都走同一处。
pub fn default_user_workspace(session_user_id: &str) -> Result<PathBuf> {
    crate::user_data_paths::default_user_workspace(session_user_id)
}

/// 追加给 hook 进程的环境变量（`POINTER_*`）。
///
/// 只给用户维度的三项：uid、可读目录名、工作区。安装根与应用数据目录**不**下发——
/// 登录钩子是服务端作用域插件，拿到宿主目录只会鼓励它去读写别人的树。
///
/// uid 与 key / 工作区**可以不是同一个人**：`SESSION_USER_ID` 覆盖时
/// `effective_user_id` 是登录外部系统用的身份（如 `fanwei1`），而
/// `POINTER_USER_KEY` / `POINTER_WORKSPACE` 仍取真实登录用户（如 `local-admin`），
/// 这样钩子写进去的东西管理员自己的容器才读得到。
fn hook_env(
    effective_user_id: &str,
    login_user_id: &str,
    workspace: &Path,
) -> Vec<(String, String)> {
    // 管理员在设置界面配置的环境变量（terminalEnvOverrides）同样适用于服务端
    // 插件 hook；`POINTER_*` 由宿主覆盖在最后，插件不能伪造这三个身份变量。
    let mut env = if is_admin_user(login_user_id) {
        crate::dotenv::terminal_env_overrides_for(Some(login_user_id))
    } else {
        Vec::new()
    };
    env.push(("POINTER_USER_ID".to_string(), effective_user_id.to_string()));
    env.push((
        "POINTER_USER_KEY".to_string(),
        crate::user_key::user_key(login_user_id),
    ));
    env.push((
        "POINTER_WORKSPACE".to_string(),
        workspace.to_string_lossy().to_string(),
    ));
    env
}

// ---------------------------------------------------------------------------
// 热重载（方案 B：stat + 重新解析，失败保留上一份）
// ---------------------------------------------------------------------------

/// 一次解析结果 + 它的「指纹」（hooks.json 与命令脚本的 mtime/len）。
struct CachedHooks {
    signature: Vec<(String, u64, u64)>,
    hooks: Vec<HookEntry>,
}

fn hook_cache() -> &'static Mutex<HashMap<PathBuf, CachedHooks>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedHooks>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取某个服务端插件的 `PostUserLogin` 声明（带 mtime 热重载）。
fn cached_login_hooks(plugin_dir: &Path) -> Vec<HookEntry> {
    let cache = hook_cache();
    let known_commands: Vec<String> = cache
        .lock()
        .get(plugin_dir)
        .map(|cached| cached.hooks.iter().map(|h| h.command.clone()).collect())
        .unwrap_or_default();
    let signature = hooks_signature(plugin_dir, &known_commands);
    if let Some(cached) = cache.lock().get(plugin_dir) {
        if cached.signature == signature {
            return cached.hooks.clone();
        }
    }
    match post_user_login_entries(plugin_dir, PluginScope::Server) {
        Ok(hooks) => {
            let commands: Vec<String> = hooks.iter().map(|h| h.command.clone()).collect();
            let signature = hooks_signature(plugin_dir, &commands);
            cache.lock().insert(
                plugin_dir.to_path_buf(),
                CachedHooks {
                    signature,
                    hooks: hooks.clone(),
                },
            );
            hooks
        }
        Err(error) => {
            // 改错一次 hooks.json 不能把登录流程搞挂：沿用上一份可用配置。
            log::warn!(
                "login_hooks: {} 解析失败，沿用上一份可用配置: {error:#}",
                plugin_dir.display()
            );
            cache
                .lock()
                .get(plugin_dir)
                .map(|cached| cached.hooks.clone())
                .unwrap_or_default()
        }
    }
}

/// `hooks/hooks.json` + 每个命令脚本的 `(相对标识, mtime_ns, len)`。
fn hooks_signature(plugin_dir: &Path, commands: &[String]) -> Vec<(String, u64, u64)> {
    let mut out = Vec::with_capacity(commands.len() + 1);
    let mut push = |path: PathBuf, label: String| {
        if let Ok(meta) = std::fs::metadata(&path) {
            out.push((label, mtime_ns(&meta), meta.len()));
        }
    };
    push(
        plugin_dir.join("hooks/hooks.json"),
        "hooks/hooks.json".to_string(),
    );
    for command in commands {
        let path = Path::new(command);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            plugin_dir.join(path)
        };
        push(path, command.clone());
    }
    out
}

fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 启动校验
// ---------------------------------------------------------------------------

/// 启动时校验服务端插件目录（失败即启动失败）。
///
/// - 必须是**绝对路径**；
/// - 不能落在任何用户树（`{app_data}/users/**`）或它的软链目标里；
/// - 目录权限不是 `0700` 时只 warn（运维可能故意放宽给多账户）；
/// - 每个插件的 `PostUserLogin` 命令脚本必须存在（unix 下还要求可执行）。
pub fn validate_server_plugins_dir(server_dir: &Path) -> Result<()> {
    if !server_dir.is_absolute() {
        bail!(
            "[plugins] server_dir 必须是绝对路径（当前: {}）",
            server_dir.display()
        );
    }
    let users_root = crate::user_data_paths::users_root()?;
    let users_root = users_root.canonicalize().unwrap_or(users_root);
    let resolved = canonicalize_lenient(server_dir);
    if resolved.starts_with(&users_root) {
        bail!(
            "[plugins] server_dir 不能位于用户树内（{} 在 {} 之下）：服务端插件不属于任何用户",
            server_dir.display(),
            users_root.display()
        );
    }
    if !server_dir.is_dir() {
        log::info!(
            "plugins: server scope dir {} 不存在，跳过服务端插件",
            server_dir.display()
        );
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(server_dir) {
            let mode = meta.permissions().mode() & 0o777;
            if mode != 0o700 {
                log::warn!(
                    "plugins: server scope dir {} 权限是 {:o}，建议 0700",
                    server_dir.display(),
                    mode
                );
            }
        }
    }
    for plugin_dir in crate::plugins::discover_server_plugin_dirs(server_dir)? {
        validate_plugin_login_scripts(&plugin_dir)?;
    }
    log::info!(
        "plugins: server scope dir {} 校验通过",
        server_dir.display()
    );
    Ok(())
}

/// 单个服务端插件的 `PostUserLogin` 脚本校验（不存在 / 不可执行 → 启动失败）。
fn validate_plugin_login_scripts(plugin_dir: &Path) -> Result<()> {
    let plugin_id = plugin_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let entries = post_user_login_entries(plugin_dir, PluginScope::Server)?;
    for entry in entries {
        let path = crate::plugins::hooks::resolve_hook_command(
            crate::env::process_io().as_ref(),
            plugin_dir,
            &entry.command,
        )?;
        if !path.is_file() {
            bail!(
                "服务端插件 {plugin_id} 的 PostUserLogin 命令不是文件: {}",
                path.display()
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .map(|meta| meta.permissions().mode())
                .unwrap_or(0);
            if mode & 0o111 == 0 {
                bail!(
                    "服务端插件 {plugin_id} 的 PostUserLogin 命令不可执行: {}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// `canonicalize` 的宽松版：路径还不存在时解析最近的已存在祖先再拼回剩余段。
fn canonicalize_lenient(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let mut current = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Some(name) = current.file_name() {
            tail.push(name.to_os_string());
        }
        let Some(parent) = current.parent() else {
            break;
        };
        let parent = parent.to_path_buf();
        if let Ok(canon) = parent.canonicalize() {
            let mut out = canon;
            for name in tail.iter().rev() {
                out.push(name);
            }
            return out;
        }
        if parent.parent().is_none() {
            break;
        }
        current = parent;
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::registry::PluginRegistry;
    use std::fs;
    use std::sync::MutexGuard;

    /// 这些用例都动进程级状态（app data / 环境变量 / 全局信号量），串行跑。
    fn test_lock() -> MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 隔离 `{app_data}` 与 `~/.pointer`，避免污染真实用户目录。
    struct Iso {
        // 字段按声明顺序 drop：home 先于 data lock 撤销。
        _home: crate::storage::TestPointerHome,
        _data_lock: MutexGuard<'static, ()>,
        _serial: MutexGuard<'static, ()>,
        app_data: tempfile::TempDir,
        plugins_home: tempfile::TempDir,
    }

    /// 注册表要显式作用域：测试从当前线程绑定里取（与原 `current_plugin_scope` 同源）。
    fn scope() -> String {
        crate::env::current_session()
            .map(|session| session.scope().id.clone())
            .unwrap_or_default()
    }

    fn isolate() -> Iso {
        let serial = test_lock();
        let data_lock = crate::storage::test_app_data_dir_lock();
        let app_data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());
        let plugins_home = tempfile::tempdir().unwrap();
        // `TestPointerHome` 是 `~/.pointer` 本身：`host_home_dir()` 取它的父目录，
        // 所以必须放在自己的临时 home 里，否则 local 档位的数据根会落到共享的
        // 系统临时目录上（跨用例互相污染）。
        let home = crate::storage::TestPointerHome::set(plugins_home.path().join(".pointer"));
        Iso {
            _home: home,
            _data_lock: data_lock,
            _serial: serial,
            app_data,
            plugins_home,
        }
    }

    fn write_script(dir: &Path, rel: &str, body: &str) -> PathBuf {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn write_plugin(root: &Path, id: &str, hooks_json: &str) -> PathBuf {
        let dir = root.join(id);
        fs::create_dir_all(dir.join("hooks")).unwrap();
        fs::write(
            dir.join("pointer-plugin.toml"),
            format!(
                "[plugin]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\napi_version = \"v1\"\n"
            ),
        )
        .unwrap();
        fs::write(dir.join("hooks/hooks.json"), hooks_json).unwrap();
        dir
    }

    /// 服务端作用域插件不被用户级扫描命中，用户列表里也看不到，且只读。
    #[test]
    fn server_scope_plugin_not_hit_by_user_scan() {
        let iso = isolate();
        let user_home = iso.plugins_home.path();
        let user_bucket = user_home.join(".pointer/plugins/user");
        fs::create_dir_all(&user_bucket).unwrap();
        let user_plugin = write_plugin(&user_bucket, "com.example.user", r#"{"hooks":{}}"#);
        let server_root = tempfile::tempdir().unwrap();
        write_plugin(server_root.path(), "com.example.server", r#"{"hooks":{}}"#);

        let reg = PluginRegistry::with_auth_path(iso.plugins_home.path().join("auth.json"))
            .with_server_dir(server_root.path().to_path_buf());
        let _guard = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots(
                "login-hook-test",
                user_home,
                iso.app_data.path(),
                iso.app_data.path(),
            )
            .expect("session"),
        );

        // 用户级扫描：只看用户 home，服务端目录不在其中。
        reg.scan_roots(&scope(), &[(user_plugin, PluginScope::User)]).unwrap();
        assert!(reg.get(&scope(), "com.example.user").is_some());
        assert!(
            reg.get(&scope(), "com.example.server").is_none(),
            "服务端插件不应出现在用户级扫描结果里"
        );
        assert!(reg.list(&scope()).iter().all(|r| r.scope != PluginScope::Server));

        // 服务端扫描：只进 server 桶，用户列表仍然看不到。
        assert_eq!(reg.scan_server_plugins_in(server_root.path()).unwrap(), 1);
        assert_eq!(reg.list_server().len(), 1);
        assert_eq!(reg.list_server()[0].id, "com.example.server");
        assert_eq!(reg.list_server()[0].scope, PluginScope::Server);
        assert_eq!(reg.list(&scope()).len(), 1, "普通用户列表不应出现服务端插件");
        assert!(reg.get(&scope(), "com.example.server").is_none());

        // 只读：授权 / 启停 / 卸载一律拒绝。
        assert!(reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.server").is_err());
        assert!(reg.disable(crate::env::process_io().as_ref(), &scope(), "com.example.server").is_err());
        assert!(reg.uninstall(crate::env::process_io().as_ref(), &scope(), "com.example.server").is_err());
    }

    /// `PostUserLogin` 只在服务端作用域生效。
    #[test]
    fn post_user_login_only_applies_to_server_scope() {
        let iso = isolate();
        let server_root = tempfile::tempdir().unwrap();
        let server_plugin = write_plugin(
            server_root.path(),
            "com.example.login",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/run.sh"}]}}"#,
        );
        write_script(&server_plugin, "bin/run.sh", "#!/bin/sh\necho ok\n");

        let user_root = tempfile::tempdir().unwrap();
        let user_plugin = write_plugin(
            user_root.path(),
            "com.example.userlogin",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/run.sh"}]}}"#,
        );
        write_script(&user_plugin, "bin/run.sh", "#!/bin/sh\necho ok\n");

        let server_entries =
            crate::plugins::hooks::post_user_login_entries(&server_plugin, PluginScope::Server)
                .unwrap();
        assert_eq!(server_entries.len(), 1);
        assert_eq!(server_entries[0].command, "bin/run.sh");
        assert_eq!(server_entries[0].timeout(), 30_000);

        for scope in [PluginScope::User, PluginScope::Workspace] {
            let entries =
                crate::plugins::hooks::post_user_login_entries(&user_plugin, scope).unwrap();
            assert!(entries.is_empty(), "scope={} 不应拿到 PostUserLogin", scope.as_str());
        }
        // 注册工具 hooks 时同样忽略（warn，不报错）。
        let hook_registry = crate::dispatcher::HookRegistry::new();
        let reg = PluginRegistry::with_auth_path(iso.plugins_home.path().join("auth.json"));
        let _guard = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots(
                "login-hook-test",
                iso.plugins_home.path(),
                iso.app_data.path(),
                iso.app_data.path(),
            )
            .expect("session"),
        );
        reg.scan_roots(&scope(), &[(user_plugin, PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.userlogin").unwrap();
        crate::plugins::hooks::register_plugin_hooks(Some(crate::env::process_io().as_ref()), &hook_registry, &record).unwrap();
    }

    /// 派发不阻塞：登录立即返回，脚本在后台跑完。
    #[cfg(unix)]
    #[tokio::test]
    async fn dispatch_does_not_block_login() {
        let iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "com.example.slow",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/slow.sh"}]}}"#,
        );
        write_script(
            &plugin,
            "bin/slow.sh",
            "#!/bin/sh\nsleep 1\necho done > \"$POINTER_WORKSPACE/ran.txt\"\n",
        );

        let started = Instant::now();
        dispatch_post_user_login_in(root.path(), "test-user");
        let elapsed = started.elapsed().as_millis();
        assert!(
            elapsed < 300,
            "派发必须立即返回（实测 {elapsed}ms），不能等脚本"
        );

        let marker = default_user_workspace("test-user").unwrap().join("ran.txt");
        for _ in 0..60 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(marker.exists(), "后台 hook 应写入 {marker:?}");
        let _ = &iso;
    }

    /// 并发上限：10 条 hook 同时派发，同时在跑的不会超过 8 条。
    ///
    /// 用进程内探针测「持有许可的临界区」并发，而不是子进程日志顺序——
    /// 后者在 fork 压力大时丢一条结束行就会把峰值算高。
    #[cfg(unix)]
    #[tokio::test]
    async fn concurrency_is_capped() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let entries: Vec<String> = (0..10)
            .map(|i| format!(r#"{{"matcher":"{i}","command":"bin/step.sh"}}"#))
            .collect();
        let plugin = write_plugin(
            root.path(),
            "com.example.conc",
            &format!(r#"{{"hooks":{{"PostUserLogin":[{}]}}}}"#, entries.join(",")),
        );
        // 脚本只负责制造真实耗时，让多个 hook 真的重叠；不再写任何日志文件。
        write_script(&plugin, "bin/step.sh", "#!/bin/sh\nsleep 0.3\n");

        super::probe::reset();
        let outcomes = run_post_user_login_hooks(root.path(), "conc-user").await;

        // 语义断言：10 条都执行，超出上限的排队而不是丢弃。
        assert_eq!(outcomes.len(), 10, "10 条 hook 都应执行（排队不丢弃）");

        let peak = super::probe::peak();
        assert!(
            peak <= MAX_CONCURRENT_LOGIN_HOOKS,
            "并发峰值 {peak} 超过上限 {MAX_CONCURRENT_LOGIN_HOOKS}"
        );
        assert!(peak >= 2, "并发峰值 {peak}：没有真正并行执行");
    }

    /// 回归：hook 进程只拿到用户维度的三个 `POINTER_*`。
    ///
    /// 安装根（`POINTER_APP_ROOT`）与应用数据目录（`POINTER_APP_DATA`）不再下发——
    /// 服务端作用域插件拿到宿主目录只会去读写别人的树。
    #[cfg(unix)]
    #[tokio::test]
    async fn hook_env_exposes_only_user_scoped_pointer_vars() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "com.example.env",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/env.sh"}]}}"#,
        );
        write_script(
            &plugin,
            "bin/env.sh",
            "#!/bin/sh\nenv | grep '^POINTER_' > \"$POINTER_WORKSPACE/hook-env.txt\"\n",
        );

        let outcomes = run_post_user_login_hooks(root.path(), "env-user").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let dump = default_user_workspace("env-user")
            .unwrap()
            .join("hook-env.txt");
        let text = fs::read_to_string(&dump).unwrap();
        let keys: Vec<&str> = text
            .lines()
            .filter_map(|line| line.split_once('=').map(|(key, _)| key))
            .collect();
        for expected in ["POINTER_USER_ID", "POINTER_USER_KEY", "POINTER_WORKSPACE"] {
            assert!(
                keys.contains(&expected),
                "缺少 {expected}，实际环境: {text:?}"
            );
        }
        // 父进程可能自带别的 POINTER_*（CI / 本机），只断言这三项没有下发。
        for forbidden in [
            "POINTER_APP_ROOT",
            "POINTER_APP_DATA",
            "POINTER_SERVER_APP_ROOT",
        ] {
            assert!(
                !keys.contains(&forbidden),
                "{forbidden} 不应下发给登录钩子，实际环境: {text:?}"
            );
        }
    }

    /// 环境变量守卫：`SESSION_USER_ID` / 管理员名单都是进程级状态，用完恢复。
    struct EnvGuard {
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl EnvGuard {
        fn set(pairs: &[(&'static str, &str)]) -> Self {
            let saved = pairs
                .iter()
                .map(|(key, _)| (*key, std::env::var(key).ok()))
                .collect();
            for (key, value) in pairs {
                std::env::set_var(key, value);
            }
            Self { saved }
        }

        fn unset(keys: &[&'static str]) -> Self {
            let saved = keys
                .iter()
                .map(|key| (*key, std::env::var(key).ok()))
                .collect();
            for key in keys {
                std::env::remove_var(key);
            }
            Self { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// 钩子把「看到的身份」写进 `$POINTER_WORKSPACE/identity.txt`：
    /// 三个 `POINTER_*` + `--user-id` / `--workspace` 参数 + cwd。
    const IDENTITY_SCRIPT: &str = "#!/bin/sh\n{\n  echo \"user_id=$POINTER_USER_ID\"\n  echo \"user_key=$POINTER_USER_KEY\"\n  echo \"workspace=$POINTER_WORKSPACE\"\n  echo \"session_user_id=${SESSION_USER_ID-}\"\n  echo \"test_flag=${CWPT_TEST_FLAG-}\"\n  echo \"arg1=$1\"\n  echo \"arg2=$2\"\n  echo \"arg3=$3\"\n  echo \"arg4=$4\"\n  echo \"cwd=$(pwd)\"\n} > \"$POINTER_WORKSPACE/identity.txt\"\n";

    fn identity_plugin_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "com.example.identity",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/id.sh"}]}}"#,
        );
        write_script(&plugin, "bin/id.sh", IDENTITY_SCRIPT);
        root
    }

    fn read_identity(path: &Path) -> HashMap<String, String> {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("读 {} 失败: {error}", path.display()));
        text.lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(key, value)| (key.to_string(), value.to_string()))
            })
            .collect()
    }

    fn field(identity: &HashMap<String, String>, key: &str) -> String {
        identity
            .get(key)
            .cloned()
            .unwrap_or_else(|| panic!("identity.txt 缺少 {key}: {identity:?}"))
    }

    /// 管理员 + 用户级 `SESSION_USER_ID`：覆盖只改登录身份。
    ///
    /// `POINTER_USER_ID` / `--user-id` 是覆盖值；`POINTER_USER_KEY` /
    /// `POINTER_WORKSPACE` / `--workspace` / cwd 仍是真实登录用户（`local-admin`）
    /// 的——钩子写进 `local-admin` 的树，管理员自己的容器才读得到。
    #[cfg(unix)]
    #[tokio::test]
    async fn session_user_id_override_keeps_login_user_workspace() {
        let _settings = crate::platform_config::settings_test_lock();
        let _iso = isolate();
        // 「钩子写进谁的树」只有在 per-user 树（容器档位）下才可区分：
        // local 档位按单机单用户共用宿主目录，被覆盖者与登录者是同一棵。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        // 同时设置进程级环境变量，验证它不会被全局加载/覆盖用户级设置。
        let _env = EnvGuard::set(&[
            ("POINTER_SERVER_ADMIN_ACCOUNTS", "local-admin"),
            (SESSION_USER_ID_ENV, "global-uid"),
        ]);
        let mut overrides = std::collections::HashMap::new();
        overrides.insert(SESSION_USER_ID_ENV.to_string(), "fanwei1".to_string());
        crate::storage::save_user_runtime_overlay(
            "local-admin",
            &crate::models::UserRuntimeOverlay {
                terminal_env_overrides: Some(overrides),
                ..Default::default()
            },
        )
        .unwrap();
        let root = identity_plugin_root();

        let outcomes = run_post_user_login_hooks(root.path(), "local-admin").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let login_ws = default_user_workspace("local-admin").unwrap();
        let login_ws_str = login_ws.to_string_lossy().to_string();
        let identity = read_identity(&login_ws.join("identity.txt"));

        assert_eq!(field(&identity, "user_id"), "fanwei1", "登录身份应被覆盖");
        assert_eq!(
            field(&identity, "session_user_id"),
            "fanwei1",
            "hook 子进程只拿到该用户自己的 SESSION_USER_ID"
        );
        assert_eq!(
            field(&identity, "user_key"),
            "local-admin",
            "目录名必须还是真实登录用户"
        );
        assert_eq!(
            field(&identity, "workspace"),
            login_ws_str,
            "工作区必须还是真实登录用户"
        );
        assert_eq!(field(&identity, "arg1"), "--user-id");
        assert_eq!(field(&identity, "arg2"), "fanwei1", "--user-id 跟随覆盖值");
        assert_eq!(field(&identity, "arg3"), "--workspace");
        assert_eq!(
            field(&identity, "arg4"),
            login_ws_str,
            "--workspace 跟随真实登录用户"
        );
        assert_eq!(
            fs::canonicalize(field(&identity, "cwd")).unwrap(),
            fs::canonicalize(&login_ws).unwrap(),
            "cwd 应跟随真实登录用户的工作区"
        );

        // 回归：覆盖生效时也不能把文件写进被覆盖者（fanwei1）的树。
        let overridden_ws = default_user_workspace("fanwei1").unwrap();
        assert!(
            !overridden_ws.join("identity.txt").exists(),
            "钩子不应写进被覆盖者的工作区 {}",
            overridden_ws.display()
        );
    }

    /// 进程级 `SESSION_USER_ID` 不是全局加载：管理员没有用户级设置时也不生效，
    /// 且不会通过宿主环境泄漏进 hook 子进程。
    #[cfg(unix)]
    #[tokio::test]
    async fn process_session_user_id_env_is_not_loaded_globally() {
        let _settings = crate::platform_config::settings_test_lock();
        let _iso = isolate();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let _env = EnvGuard::set(&[
            ("POINTER_SERVER_ADMIN_ACCOUNTS", "local-admin"),
            (SESSION_USER_ID_ENV, "fanwei1"),
        ]);
        let root = identity_plugin_root();

        let outcomes = run_post_user_login_hooks(root.path(), "local-admin").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let own_ws = default_user_workspace("local-admin").unwrap();
        let own_ws_str = own_ws.to_string_lossy().to_string();
        let identity = read_identity(&own_ws.join("identity.txt"));

        assert_eq!(field(&identity, "user_id"), "local-admin");
        assert_eq!(field(&identity, "session_user_id"), "");
        assert_eq!(field(&identity, "user_key"), "local-admin");
        assert_eq!(field(&identity, "workspace"), own_ws_str);
        assert_eq!(field(&identity, "arg2"), "local-admin");
        assert_eq!(field(&identity, "arg4"), own_ws_str);
    }

    /// 管理员在设置界面配置的 `terminalEnvOverrides` 会进入 hook：
    /// `SESSION_USER_ID` 生效为登录身份，其他键也下发给插件脚本。
    #[cfg(unix)]
    #[tokio::test]
    async fn settings_terminal_env_applies_to_admin_hook() {
        let _settings = crate::platform_config::settings_test_lock();
        let _iso = isolate();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let _env = EnvGuard::set(&[("POINTER_SERVER_ADMIN_ACCOUNTS", "local-admin")]);
        let _unset = EnvGuard::unset(&[SESSION_USER_ID_ENV]);

        let mut overrides = std::collections::HashMap::new();
        overrides.insert(SESSION_USER_ID_ENV.to_string(), "fanwei1".to_string());
        overrides.insert("CWPT_TEST_FLAG".to_string(), "from-settings".to_string());
        crate::storage::save_user_runtime_overlay(
            "local-admin",
            &crate::models::UserRuntimeOverlay {
                terminal_env_overrides: Some(overrides),
                ..Default::default()
            },
        )
        .unwrap();

        let root = identity_plugin_root();
        let outcomes = run_post_user_login_hooks(root.path(), "local-admin").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let login_ws = default_user_workspace("local-admin").unwrap();
        let login_ws_str = login_ws.to_string_lossy().to_string();
        let identity = read_identity(&login_ws.join("identity.txt"));
        assert_eq!(field(&identity, "user_id"), "fanwei1");
        assert_eq!(field(&identity, "session_user_id"), "fanwei1");
        assert_eq!(field(&identity, "test_flag"), "from-settings");
        assert_eq!(field(&identity, "user_key"), "local-admin");
        assert_eq!(field(&identity, "workspace"), login_ws_str);
        assert_eq!(field(&identity, "arg2"), "fanwei1");
    }

    /// 非管理员即使设置文件里写了 `SESSION_USER_ID`，hook 也固定使用自己的身份，
    /// 且不会把管理员环境变量带进 hook。
    #[cfg(unix)]
    #[tokio::test]
    async fn settings_terminal_env_ignored_for_non_admin_hook() {
        let _settings = crate::platform_config::settings_test_lock();
        let _iso = isolate();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let _env = EnvGuard::set(&[("POINTER_SERVER_ADMIN_ACCOUNTS", "local-admin")]);
        let _unset = EnvGuard::unset(&[SESSION_USER_ID_ENV]);

        let mut overrides = std::collections::HashMap::new();
        overrides.insert(SESSION_USER_ID_ENV.to_string(), "fanwei1".to_string());
        overrides.insert("CWPT_TEST_FLAG".to_string(), "from-settings".to_string());
        crate::storage::save_user_runtime_overlay(
            "plain-user",
            &crate::models::UserRuntimeOverlay {
                terminal_env_overrides: Some(overrides),
                ..Default::default()
            },
        )
        .unwrap();

        let root = identity_plugin_root();
        let outcomes = run_post_user_login_hooks(root.path(), "plain-user").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let own_ws = default_user_workspace("plain-user").unwrap();
        let identity = read_identity(&own_ws.join("identity.txt"));
        assert_eq!(field(&identity, "user_id"), "plain-user");
        assert_eq!(field(&identity, "session_user_id"), "");
        assert_eq!(field(&identity, "test_flag"), "");
        assert_eq!(field(&identity, "user_key"), "plain-user");
    }

    /// 没设覆盖：三项都是真实登录用户自己的（与改动前行为一致）。
    #[cfg(unix)]
    #[tokio::test]
    async fn hook_env_without_override_uses_login_user() {
        let _iso = isolate();
        let _env = EnvGuard::unset(&[SESSION_USER_ID_ENV]);
        let root = identity_plugin_root();

        let outcomes = run_post_user_login_hooks(root.path(), "solo-user").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].exit_code, Some(0));

        let own_ws = default_user_workspace("solo-user").unwrap();
        let own_ws_str = own_ws.to_string_lossy().to_string();
        let identity = read_identity(&own_ws.join("identity.txt"));

        assert_eq!(field(&identity, "user_id"), "solo-user");
        assert_eq!(field(&identity, "user_key"), "solo-user");
        assert_eq!(field(&identity, "workspace"), own_ws_str);
        assert_eq!(field(&identity, "arg2"), "solo-user");
        assert_eq!(field(&identity, "arg4"), own_ws_str);
    }

    /// 热重载：改 hooks.json 后下一次派发读到新命令。
    #[cfg(unix)]
    #[tokio::test]
    async fn hot_reload_reads_new_hooks_json() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "com.example.reload",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/a.sh"}]}}"#,
        );
        write_script(
            &plugin,
            "bin/a.sh",
            "#!/bin/sh\necho A >> \"$POINTER_WORKSPACE/steps.txt\"\n",
        );
        write_script(
            &plugin,
            "bin/b.sh",
            "#!/bin/sh\necho B >> \"$POINTER_WORKSPACE/steps.txt\"\n",
        );

        run_post_user_login_hooks(root.path(), "reload-user").await;
        let steps = default_user_workspace("reload-user")
            .unwrap()
            .join("steps.txt");
        assert_eq!(fs::read_to_string(&steps).unwrap().trim(), "A");

        fs::write(
            plugin.join("hooks/hooks.json"),
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/b.sh"}]}}"#,
        )
        .unwrap();
        run_post_user_login_hooks(root.path(), "reload-user").await;
        let text = fs::read_to_string(&steps).unwrap();
        assert!(
            text.lines().any(|line| line.trim() == "B"),
            "热重载后应执行新脚本，实际: {text:?}"
        );
    }

    /// `SESSION_USER_ID` 覆盖只对管理员生效（纯函数矩阵）。
    #[test]
    fn session_user_id_override_matrix() {
        let _iso = isolate();
        assert_eq!(
            resolve_session_user_id("admin-uid", Some("other-uid"), true),
            "other-uid"
        );
        assert_eq!(
            resolve_session_user_id("plain-uid", Some("other-uid"), false),
            "plain-uid"
        );
        assert_eq!(
            resolve_session_user_id("plain-uid", Some("   "), true),
            "plain-uid"
        );
        assert_eq!(resolve_session_user_id("plain-uid", None, true), "plain-uid");
    }

    /// `SESSION_USER_ID` 覆盖是用户级设置：只影响配置它的管理员本人，不影响其他管理员；
    /// 非管理员的设置固定忽略；进程级环境变量不参与。
    #[test]
    fn session_user_id_override_is_user_scoped_settings() {
        let _settings = crate::platform_config::settings_test_lock();
        let _iso = isolate();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let _env = EnvGuard::set(&[
            ("POINTER_SERVER_ADMIN_ACCOUNTS", "admin-uid,admin2-uid"),
            (SESSION_USER_ID_ENV, "global-uid"),
        ]);

        let mut admin_overrides = std::collections::HashMap::new();
        admin_overrides.insert(SESSION_USER_ID_ENV.to_string(), "other-uid".to_string());
        crate::storage::save_user_runtime_overlay(
            "admin-uid",
            &crate::models::UserRuntimeOverlay {
                terminal_env_overrides: Some(admin_overrides.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        crate::storage::save_user_runtime_overlay(
            "plain-uid",
            &crate::models::UserRuntimeOverlay {
                terminal_env_overrides: Some(admin_overrides),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(effective_session_user_id("admin-uid"), "other-uid");
        assert_eq!(
            effective_session_user_id("admin2-uid"),
            "admin2-uid",
            "其他管理员不能读到 admin-uid 的用户级设置"
        );
        assert_eq!(effective_session_user_id("plain-uid"), "plain-uid");
    }

    /// `server_dir` 落在用户树内 / 不是绝对路径 → 启动校验失败。
    #[test]
    fn server_dir_inside_user_tree_is_rejected() {
        let _iso = isolate();
        let users = crate::user_data_paths::users_root().unwrap();
        let inside = users.join("someone").join("server-plugins");
        fs::create_dir_all(&inside).unwrap();
        let err = validate_server_plugins_dir(&inside).unwrap_err();
        assert!(
            format!("{err:#}").contains("用户树"),
            "错误应点明用户树: {err:#}"
        );
        assert!(
            validate_server_plugins_dir(Path::new("server-plugins")).is_err(),
            "相对路径必须被拒绝"
        );

        let ok = tempfile::tempdir().unwrap();
        validate_server_plugins_dir(ok.path()).unwrap();
    }

    /// 服务端插件的 `PostUserLogin` 脚本不存在 → 启动校验失败。
    #[test]
    fn missing_login_script_fails_startup_validation() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        write_plugin(
            root.path(),
            "com.example.broken",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/missing.sh"}]}}"#,
        );
        let err = validate_server_plugins_dir(root.path()).unwrap_err();
        assert!(
            format!("{err:#}").contains("missing.sh"),
            "错误应点明缺失的脚本: {err:#}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn trigger_plugin_hooks_runs_only_ondemand_entries_with_login_env() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "cwpt-login",
            r#"{"hooks":{"PostUserLogin":[
                {"command":"bin/ondemand.sh","ondemand":true},
                {"command":"bin/login-only.sh"}
            ]}}"#,
        );
        write_script(
            &plugin,
            "bin/ondemand.sh",
            "#!/bin/sh\nprintf '%s\\n%s\\n%s\\n%s\\n' \"$POINTER_USER_ID\" \"$POINTER_USER_KEY\" \"$POINTER_WORKSPACE\" \"$1\" > \"$POINTER_WORKSPACE/ondemand.txt\"\necho ondemand-ok\n",
        );
        write_script(
            &plugin,
            "bin/login-only.sh",
            "#!/bin/sh\necho bad > \"$POINTER_WORKSPACE/login-only.txt\"\n",
        );

        let outcomes = trigger_plugin_hooks_in(root.path(), "cwpt-login", "user-1")
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].plugin_id, "cwpt-login");
        assert_eq!(outcomes[0].command, "bin/ondemand.sh");
        assert_eq!(outcomes[0].exit_code, Some(0));
        assert!(!outcomes[0].timed_out);
        assert!(outcomes[0].stdout.contains("ondemand-ok"));

        let workspace = default_user_workspace("user-1").unwrap();
        let content = fs::read_to_string(workspace.join("ondemand.txt")).unwrap();
        assert!(content.contains("user-1"), "content={content}");
        assert!(content.contains("--user-id"), "content={content}");
        assert!(!workspace.join("login-only.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn trigger_plugin_hooks_rejects_plugin_without_ondemand() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "cwpt-login",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/login.sh"}]}}"#,
        );
        write_script(&plugin, "bin/login.sh", "#!/bin/sh\necho ok\n");

        let err = trigger_plugin_hooks_in(root.path(), "cwpt-login", "user-1")
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("ondemand"),
            "错误应提示需要 ondemand: true: {err:#}"
        );

        let err = trigger_plugin_hooks_in(root.path(), "missing", "user-1")
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("未找到服务端插件"),
            "错误应提示插件不存在: {err:#}"
        );
    }

    #[test]
    fn plugin_ondemand_requires_approval_reads_only_ondemand_entries() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        write_plugin(
            root.path(),
            "cwpt-login",
            r#"{"hooks":{"PostUserLogin":[
                {"command":"bin/on.sh","ondemand":true,"requires_approval":true},
                {"command":"bin/login.sh","requires_approval":true}
            ]}}"#,
        );
        assert!(plugin_ondemand_requires_approval_in(
            root.path(),
            "cwpt-login"
        ));

        write_plugin(
            root.path(),
            "safe-plugin",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/on.sh","ondemand":true}]}}"#,
        );
        assert!(!plugin_ondemand_requires_approval_in(
            root.path(),
            "safe-plugin"
        ));
        assert!(!plugin_ondemand_requires_approval_in(
            root.path(),
            "missing"
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn post_user_login_still_runs_ondemand_entries() {
        let _iso = isolate();
        let root = tempfile::tempdir().unwrap();
        let plugin = write_plugin(
            root.path(),
            "cwpt-login",
            r#"{"hooks":{"PostUserLogin":[{"command":"bin/run.sh","ondemand":true}]}}"#,
        );
        write_script(&plugin, "bin/run.sh", "#!/bin/sh\necho login-ok\n");

        let outcomes = run_post_user_login_hooks(root.path(), "user-1").await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].command, "bin/run.sh");
        assert_eq!(outcomes[0].exit_code, Some(0));
    }
}

