//! 执行环境抽象层（P1：只实现 `local`）。
//!
//! 设计来源：`docs/zh-CN/design/environment-sandbox.md` §3（总体架构）/ §4（阶段一）。
//!
//! 分层约定：
//!
//! - `Environment` 是**唯一**的 IO / exec 出口。工具层不允许直接 `std::fs` 或
//!   `Command::new`（验收见设计文档 §4.4）。
//! - 路径策略留在 `tools::file::path`，`env` 只提供根与映射，不反向依赖工具层。
//! - 会话在创建时绑定一个 `Environment`；**会话中途不允许切换 provider**。
//!
//! 为什么用 thread-local 句柄而不是给每个工具加参数：`ToolHandler` 的类型是
//! `Arc<dyn Fn(Value) -> Result<String>>`（见 `tools/mod.rs`），注册只在启动时发生一次，
//! 无法按会话注入参数。这与既有的 `scoped_env_slot!`（`SESSION_USER_ID` / `WORKING_DIR` /
//! `POINTER_ACCESS_HOST`）同一套模式：绑定在分发点重放，见
//! `chat_service/agent_tool_pass/dispatch/registry.rs`。

pub(crate) mod bind_retry;
pub mod clipboard;
pub mod desktop_size;
pub mod docker;
mod envd_backed;
mod envd_env;
mod envd_fs;
mod local;
/// 容器创建前的挂载属主修正（只有 unix 有 uid/gid；非 Linux 宿主由 docker 侧跳过）。
#[cfg(unix)]
pub(crate) mod mount_perms;
pub mod mounts;
pub mod pathmap;
pub mod process;
pub mod provider;
/// 交互式终端（PTY）能力探测：Windows < 10 1809 没有 ConPTY，开终端前必须先问。
pub mod pty_support;
pub mod remote;
pub mod sandbox_registry;
pub(crate) mod sandbox_last_used;
/// 沙箱自愈：连接级失败后的「探活 → 重试 / 重建重试」。
pub(crate) mod self_heal;
pub mod session;
pub mod session_env;
pub mod session_snapshot;

pub use local::LocalEnv;
/// 测试用：非 POSIX 平台跳过需要真跑 shell 脚本的用例（Windows 没有 `/bin/sh`）。
#[cfg(test)]
pub(crate) fn skip_test_without_posix_shell(test_name: &str) -> bool {
    if cfg!(windows) {
        eprintln!("skip {test_name}: Windows 上没有 POSIX shell，无法真跑外部脚本");
        return true;
    }
    false
}
pub use pathmap::{Mount, MountSpec, PathMap};
pub use session::{SessionEnv, SessionScope};
/// 共享技能桶在用户树里的形态（软链 / 容器挂载点）。定义在 `user_data_paths`，
/// 环境层在这里转出，调用方只认 [`skill_bucket_mode_for_user`] 这一个判据。
pub use crate::user_data_paths::SkillBucketMode;

use anyhow::{bail, Result};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// 隔离档位。P1 只落地 `Local`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvKind {
    /// 宿主真实桌面，无隔离。
    Local,
    /// namespace + uid + 挂载，无 GUI。
    Headless,
    /// 完整运行时 + GUI（Xvfb + WM）。
    Desktop,
}

impl EnvKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Headless => "headless",
            Self::Desktop => "desktop",
        }
    }
}

/// 读权限范围。非 local 后端下 `resolve_accessible_path` 的绝对路径直通必须由它收口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
    /// 整台宿主可读（local 现状）。
    Host,
    /// 仅当前用户目录。
    User,
    /// 仅工作区。
    Workspace,
    /// 不可读。
    None,
}

/// 写权限范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteScope {
    /// 宿主可写（local 现状：workspace / home / temp / 用户数据目录）。
    Host,
    /// 仅当前用户目录。
    User,
    /// 仅工作区。
    Workspace,
    /// 不可写。
    None,
}

/// 出网策略。沙箱**默认允许出网**（联网搜索、装包、API 调用都依赖它）；
/// 用户间隔离靠 net namespace，不是断网。需要禁网的离线场景由配置显式关闭。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    Allow,
    Deny,
}

/// 交互式终端的启动参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySpec {
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

impl PtySpec {
    pub fn new(argv: Vec<String>) -> Self {
        Self {
            argv,
            cwd: None,
            env: Vec::new(),
            cols: 80,
            rows: 24,
        }
    }
}

/// 交互式终端句柄：pty 由**环境**分配（宿主用 portable_pty，沙箱用 envd 的
/// `StartRequest.pty`），上层只做读写与 resize，不关心后端。
pub trait PtyHandle: Send + Sync {
    fn id(&self) -> u32;
    fn write(&self, data: &[u8]) -> Result<()>;
    fn resize(&self, cols: u16, rows: u16) -> Result<()>;
    /// 取一次输出流（只能取一次：底层是单消费者通道/文件句柄）。
    fn take_reader(&self) -> Result<Box<dyn std::io::Read + Send>>;
    fn try_wait(&self) -> Result<Option<i32>>;
    fn kill(&self) -> Result<()>;
}

/// 能力集：决定工具列表裁剪（如 `desktop == false` 时不下发 screenshot / click）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub desktop: bool,
    pub read_scope: ReadScope,
    pub write_scope: WriteScope,
    pub snapshot: bool,
    pub network: NetworkPolicy,
}

impl Capabilities {
    /// 宿主本机：可读可写整机，桌面能力取决于是否编入 `computer` feature。
    pub fn local() -> Self {
        Self {
            desktop: cfg!(feature = "computer"),
            read_scope: ReadScope::Host,
            write_scope: WriteScope::Host,
            snapshot: false,
            network: NetworkPolicy::Allow,
        }
    }

    /// headless：无桌面、无快照；出网默认允许（隔离靠 net namespace）。
    pub fn headless() -> Self {
        Self {
            desktop: false,
            read_scope: ReadScope::User,
            write_scope: WriteScope::User,
            snapshot: false,
            network: NetworkPolicy::Allow,
        }
    }

    /// desktop：headless + 桌面。
    ///
    /// `snapshot` 目前是 `false`——快照还没实现（设计文档 §6 列在后续）。
    /// 这里不能写 `true`：能力位是给上层做决策用的，声明了却做不到会让人
    /// 以为"跑完能回滚"。
    pub fn desktop() -> Self {
        Self {
            desktop: true,
            read_scope: ReadScope::User,
            write_scope: WriteScope::User,
            snapshot: false,
            network: NetworkPolicy::Allow,
        }
    }
}

/// 一次 exec 的可选参数。`Default` = 继承宿主 cwd / env，无 stdin，无超时，可自愈重试。
#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    /// 需要从子进程环境中**删除**的键（例如 git 的 `GIT_DIR` 加固）。
    pub env_remove: Vec<String>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    /// 每条流的字节上限；超出部分丢弃并置 `*_truncated`。
    pub max_output_bytes: Option<usize>,
    /// Cooperative cancel for blocking exec (`LocalEnv` wait loops; envd 仅在启动前检查）。
    /// When set and true, the child is killed and `timed_out`/`cancelled` semantics apply.
    pub cancel_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// 数据面自愈可否**重放**这次调用（默认 `true`）。
    ///
    /// `false` = 连「请求根本没送达」也不重放。给**桌面写操作**用：连接级失败本来
    /// 没执行过，重放没有副作用问题；但重建后桌面是**新的**，把点击重放到空白桌面
    /// 等于对着空气乱点——用户看到的是「点了没反应」，比报错更难查。
    ///
    /// 只关重放，**不关恢复**：连接级失败后仍会探测 envd、判死仍会剔缓存 + 重建，
    /// 否则缓存继续指着死 envd，之后每次写操作都失败。
    pub retryable: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            cwd: None,
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            stdin: None,
            timeout: None,
            max_output_bytes: None,
            cancel_flag: None,
            retryable: true,
        }
    }
}

impl ExecOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn without_env(mut self, key: impl Into<String>) -> Self {
        self.env_remove.push(key.into());
        self
    }

    pub fn with_stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_max_output_bytes(mut self, max: usize) -> Self {
        self.max_output_bytes = Some(max);
        self
    }

    pub fn with_cancel_flag(
        mut self,
        flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.cancel_flag = Some(flag);
        self
    }

    /// 关掉数据面自愈的**重放**（桌面写操作用；见 [`ExecOptions::retryable`]）。
    /// 探测与重建不受影响。
    pub fn without_retry(mut self) -> Self {
        self.retryable = false;
        self
    }
}

/// exec 结果。`status` 在无退出码（被信号杀死 / 超时终止）时为 `-1`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// 超时被终止（此时 `status == -1`，已捕获的输出保留）。
    pub timed_out: bool,
    /// Cooperative cancel (`cancel_flag`) killed the child.
    pub cancelled: bool,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.status == 0
    }

    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// 目录项。`path` 是**环境内**路径（非宿主路径），调用方输出给模型前要走反向翻译。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// 文件元数据（只暴露工具层真正用到的字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadata {
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub len: u64,
    /// 最后修改时间。环境拿不到时是 `None`（调用方按「未知」处理，不要当纪元）。
    pub modified: Option<std::time::SystemTime>,
}

/// 目录遍历选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkOptions {
    /// 深度上限，1 = 只看直接子项。
    pub max_depth: usize,
    /// 是否包含 `.` 开头的隐藏项。
    pub include_hidden: bool,
    /// 是否遵循 `.gitignore` / `.ignore`（grep 需要，glob 不需要）。
    pub respect_gitignore: bool,
    /// 是否跳过 `.git` 元数据目录（grep / glob 需要，`file_list` 不需要）。
    pub exclude_git_metadata: bool,
}

impl WalkOptions {
    pub fn new(max_depth: usize) -> Self {
        Self {
            max_depth: max_depth.max(1),
            include_hidden: false,
            respect_gitignore: false,
            exclude_git_metadata: true,
        }
    }

    pub fn with_hidden(mut self, include_hidden: bool) -> Self {
        self.include_hidden = include_hidden;
        self
    }

    pub fn with_gitignore(mut self, respect_gitignore: bool) -> Self {
        self.respect_gitignore = respect_gitignore;
        self
    }

    pub fn with_git_metadata(mut self, exclude_git_metadata: bool) -> Self {
        self.exclude_git_metadata = exclude_git_metadata;
        self
    }
}

/// 遍历结果项。`is_dir == false` 时一定是常规文件（符号链接等已过滤）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// agent 可见的一切 IO / 执行都经过它。
///
/// 约定：
/// - 入参 `path` 是**宿主路径**（工具层已解析完成），provider 内部做 `to_host` / `to_agent`。
/// - 返回错误用 `anyhow`，映射失败统一带 `PATH_NOT_MAPPED`。
///   常驻子进程的启动参数。
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// 常驻子进程句柄（MCP server / hook 脚本这类要 stdin/stdout 双向流的场景）。
///
/// 设计文档 §3.3：agent 可触发的进程一律在环境内跑。`exec` 是一次性的，
/// 常驻进程必须经 [`Environment::spawn`]。
pub trait ChildHandle: Send {
    fn id(&self) -> u32;
    /// 写 stdin（换行由调用方负责）。
    fn write_all(&mut self, data: &[u8]) -> Result<()>;
    /// 关闭 stdin（子进程读到 EOF 才会退出——一次性脚本必须调）。
    fn close_stdin(&mut self) -> Result<()>;
    /// 取 stdout 读端（每个句柄只能取一次）。
    fn reader(&mut self) -> Result<Box<dyn std::io::BufRead + Send>>;
    /// 已退出则返回退出码。
    fn try_wait(&mut self) -> Result<Option<i32>>;
    /// 阻塞等待退出并返回退出码。
    fn wait(&mut self) -> Result<i32>;
    /// 强杀并回收。
    fn kill(&mut self) -> Result<()>;
}

/// 桌面接管入口。容器档位才有。
#[derive(Debug, Clone)]
pub struct DesktopEndpoint {
    /// `vnc://127.0.0.1:<port>`，交给系统屏幕共享（`open_sandbox_desktop`）。
    pub vnc_url: String,
    /// `ws://127.0.0.1:<port>/websockify`，面板内 noVNC 直连。
    ///
    /// 老镜像（无 websockify）或端口没映射出来时是 `None`——面板据此退回「用系统
    /// 屏幕共享打开」，而不是给用户一个连不上的画面。
    pub ws_url: Option<String>,
    pub password: Option<String>,
}

/// 宿主侧用户树里共享技能桶（`skills/system`、`skills/org`）的形态，按**该用户实际
/// 生效的档位**判定。
///
/// - `Tier::Local`：桶是指向 `{app_data}` 共享树的软链，字节共享、宿主侧看得见。
/// - 其余档位（headless / desktop）：桶是**容器挂载点**，宿主侧是空目录；内容由挂载 +
///   `PathMap` 覆盖提供，不能靠宿主目录判「有没有落盘」。
///
/// 不能按部署全局判：配了沙箱档位的部署里 admin 仍走 local，桶若被建成实体空目录，
/// 去沙箱后终端就看不到 system / org 的内容（文件工具靠 `PathMap` overlay 还看得见）。
///
/// 拿不到配置 / 解析失败 → 按软链处理：软链在任何平台都能读，最坏是多一次复制兜底。
/// 布局函数（`user_data_paths::ensure_user_layout`）自己不读配置，由调用方把这个判据
/// 传进去。
pub fn skill_bucket_mode_for_user(session_user_id: &str) -> SkillBucketMode {
    match tier_for_user(session_user_id) {
        Some(crate::env::provider::Tier::Local) | None => SkillBucketMode::Symlink,
        Some(_) => SkillBucketMode::MountPoint,
    }
}

/// 该用户**实际生效**的执行档位；拿不到配置 / 解析失败 → `None`。
///
/// 档位只在这里解析一次：`skill_bucket_mode_for_user` 与
/// [`user_tier_is_local`] 都复用它，别处不要自己再拼一套判据
/// （`env::tests::sandbox_tier_call_sites_are_whitelisted` 守着
/// `sandbox_tier_configured()` 的调用点）。
pub fn tier_for_user(session_user_id: &str) -> Option<crate::env::provider::Tier> {
    // 单测要在同一进程里同时覆盖 local 与 container 两种口径：override 只作用在
    // 这个唯一解析点上，不碰 `ProviderConfig::from_env()`（那里还决定后端）。
    #[cfg(test)]
    if let Some(tier) = test_tier_override() {
        return Some(tier);
    }
    let uid = session_user_id.trim();
    let resolved = crate::env::provider::ProviderConfig::from_env()
        .and_then(|config| config.resolve((!uid.is_empty()).then_some(uid)));
    match resolved {
        Ok(env) => Some(env.tier),
        Err(err) => {
            log::warn!("resolve tier for user failed ({err:#})");
            None
        }
    }
}

/// 单测用：把「该用户实际生效的档位」强制成某个值。
///
/// local 与 container 两种口径在同一个 lib 测试进程里都要覆盖（隔离断言是
/// container 的语义，共用目录是 local 的语义），而 `ProviderConfig::from_env()`
/// 读的是进程级部署配置。override 只影响 [`tier_for_user`] 这一个判据，
/// **不改** `ProviderConfig`（后端选择 / docker 决策照旧）。
///
/// 与 `storage::TestPointerHome` 同一约定：**先取 `storage::test_app_data_dir_lock()`**
/// （两者都是进程级全局，靠那把锁串行化）。
#[cfg(test)]
pub(crate) struct TestTierOverride {
    previous: Option<crate::env::provider::Tier>,
}

#[cfg(test)]
static TEST_TIER_OVERRIDE: std::sync::Mutex<Option<crate::env::provider::Tier>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
impl TestTierOverride {
    pub(crate) fn set(tier: crate::env::provider::Tier) -> Self {
        let mut slot = TEST_TIER_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = slot.replace(tier);
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestTierOverride {
    fn drop(&mut self) {
        let mut slot = TEST_TIER_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = self.previous.take();
    }
}

#[cfg(test)]
fn test_tier_override() -> Option<crate::env::provider::Tier> {
    *TEST_TIER_OVERRIDE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 该用户是否走**宿主直跑**（`Tier::Local`）：没有沙箱，用户看见的就是宿主目录。
///
/// local 档位按**单机单用户**处理：多个账号共用同一套宿主 home / data，不建
/// `users/<uid>` 树。解析失败按 `false`（保守：仍按 per-user 树，不把宿主家目录
/// 当成某个账号的数据卷）。
pub fn user_tier_is_local(session_user_id: &str) -> bool {
    matches!(
        tier_for_user(session_user_id),
        Some(crate::env::provider::Tier::Local)
    )
}

pub trait Environment: Send + Sync {
    fn kind(&self) -> EnvKind;

    /// 后端默认进程环境里是否已有某个变量（例如 envd 的 `default_env` 里的
    /// `LANG`）。local / 没有默认环境的后端返回 `false`。
    ///
    /// 控制台 PTY 用它判断是否还需要补 `LANG=C.UTF-8`：容器镜像已经带了
    /// locale 就不要再覆盖；Remote 等默认环境为空的后端仍保留兜底。
    fn has_default_env(&self, _key: &str) -> bool {
        false
    }

    /// **便宜**的存活检查：后端资源还在不在（容器类后端 = 容器还在跑）。
    ///
    /// 只做一次 `docker inspect`（5 秒缓存），**不发任何网络请求**。执行前检查与
    /// 拼提示词路径（`env_for_conversation`）只调这个：自愈的代价不能摊到每条
    /// 消息上，健康环境不为探测付任何时间。
    ///
    /// 默认 `true`——local 档位和测试夹具没有可回收的后端资源。Docker 后端覆写成
    /// `docker inspect {{.State.Running}}`：容器被 `docker stop` / OOM 杀掉后缓存里
    /// 的实例仍然指向它，不校验就会一直把命令打向死容器（`envd exec request failed`），
    /// 而且 `last_used` 被不断刷新，空闲淘汰永远等不到。
    fn is_alive_cheap(&self) -> bool {
        true
    }

    /// **执行路径**用的存活检查：容器还在跑 **且** 数据面（envd）探活成功。
    ///
    /// 比 [`Environment::is_alive_cheap`] 贵（最多 3 次探测 / 1s·3s·10s / 单次 3s），
    /// 只在**已经出现连接级失败**后由数据面出口（`self_heal::with_self_heal`）
    /// 调用，**不在执行前调用**。
    /// 默认等同便宜检查：没有独立数据面的后端（local）没得再探。
    fn is_alive_for_execution(&self) -> bool {
        self.is_alive_cheap()
    }

    /// envd 数据面地址（沙箱后端才有）。
    ///
    /// 自愈要用它探活；local 档位没有可探测的数据面，返回 `None`。
    /// 返回 `String` 而非 `&str`：自愈后环境的数据面端点可原地替换，不能把
    /// 借用绑在旧的内部存储上。
    fn envd_url(&self) -> Option<String> {
        None
    }

    /// 执行环境的操作系统标签（`Linux` / `macOS` / `Windows`）。
    ///
    /// `None` = 与宿主同 OS（local 档位）。沙箱档位返回 **guest** 的 OS：提示词里
    /// 「命令怎么写」跟的是它，不是宿主。Docker 镜像固定，直接给常量；envd 远端
    /// 探测一次后缓存在实例里——每个会话一个实例，不能用全局缓存，多会话可能连
    /// 不同远端。
    fn guest_os(&self) -> Option<&str> {
        None
    }

    /// 这个环境的存储就是宿主文件系统本身（没有第二处）。
    ///
    /// 默认 false；只有 `LocalEnv` 覆写为 true。子类不继承——新增实现默认 false。
    ///
    /// 与 [`Environment::kind`] 是两件事：`kind()` 说档位（Local / Headless /
    /// Desktop），这一位说**存储在哪**。`LocalEnv::for_user` 是 Local 档位，但只挂该
    /// 用户的两棵树（作用域由 `path_map` 收窄），档位相同、存储不同，不能合成一个判断。
    ///
    /// 调用方**不应**用它做分支：文件 IO 一律走 trait 方法，Local 环境内部自己写宿主。
    /// 确实只能靠能力位分支的（宿主 git、ripgrep 快路径、LSP）必须在
    /// `USES_HOST_FILESYSTEM_CALLERS` 里登记，由守卫用例锁住。
    fn uses_host_filesystem(&self) -> bool {
        false
    }

    /// 共享技能桶（`skills/system`、`skills/org`）在**本视图**里是容器挂载点。
    ///
    /// 默认 false（Local 档位：桶是指向 `{app_data}` 共享树的软链，宿主侧看得见内容）。
    /// 沙箱档位下的宿主视图覆写为 true：那两棵目录是容器挂载点，宿主侧是空目录，
    /// 「桶里有没有某个包」必须按共享缓存 `{app_data}/org-skills` 判。
    ///
    /// 与 [`Environment::uses_host_filesystem`] 是两件事：这一位只说**共享桶的可见性**，
    /// 不参与文件 IO 分支（IO 仍走 trait 方法）。
    fn shared_skill_buckets_are_mount_points(&self) -> bool {
        false
    }

    /// Active project/worktree path in this Environment namespace.
    ///
    /// For sandboxes this is a compatibility default (`~/.pointer/workspaces`); the
    /// authoritative per-conversation root lives in `ResolvedWorkspace`.
    fn workspace_root(&self) -> &Path;
    fn skills_root(&self) -> &Path;
    fn home_root(&self) -> &Path;
    /// Persistent user data root (`~/.pointer` in sandbox). Local returns an empty path.
    fn data_root(&self) -> &Path {
        Path::new("")
    }

    /// 一次性暂存目录（scratch）：口令文件、helper 脚本这类「用完就删」的落盘放这里。
    ///
    /// 返回的是**该环境内部**的路径：调用方拿它配 `write_file` / `exec`，不要当宿主
    /// 路径用——容器档位下宿主 `/tmp` 和 guest `/tmp` 是两处，拿错了就是「写得进、
    /// 子进程读不到」或者「写不进、删不掉」。
    ///
    /// 默认落在 `data_root()/tmp`：`data_root` 一定在路径表的可写挂载内，写进去不会
    /// 被越界检查拒。`data_root` 为空的档位（local 整机直通）退到 `/tmp`。
    ///
    /// 容器里**不用** `/dev/shm`：Docker 默认把它挂成 `noexec`，helper 脚本放进去
    /// 执行会 `Permission denied`；tmpfs 省下的那点「口令不落盘」不值得换一个必然
    /// 失败的分支。
    fn scratch_dir(&self) -> PathBuf {
        let data = self.data_root();
        if data.as_os_str().is_empty() {
            PathBuf::from("/tmp")
        } else {
            data.join("tmp")
        }
    }

    fn capabilities(&self) -> Capabilities;

    /// 宿主 ↔ 环境路径翻译表。local 为恒等。
    fn path_map(&self) -> &PathMap;

    /// 桌面接管入口（容器档位才有）。
    ///
    /// 宿主和 headless 档位没有可观察的桌面，返回 `None`。
    fn desktop_endpoint(&self) -> Option<DesktopEndpoint> {
        None
    }

    fn exec(&self, argv: &[String], opts: ExecOptions) -> Result<ExecOutput>;

    /// 起一个常驻子进程（stdin/stdout 双向流）。
    fn spawn(&self, argv: &[String], opts: SpawnOptions) -> Result<Box<dyn ChildHandle>>;

    /// 开一个交互式终端。默认不支持——只有实现了 pty 的环境才能用。
    fn pty_open(&self, _spec: PtySpec) -> Result<Box<dyn PtyHandle>> {
        Err(anyhow::anyhow!(
            "当前执行环境（{:?}）不支持交互式终端",
            self.kind()
        ))
    }
    fn read_file(&self, path: &Path) -> Result<Vec<u8>>;

    /// 复制链路专用：读一个可能**不在挂载表内**的源文件（如容器 `/tmp/...`、`/var/...`）。
    ///
    /// 默认等同 [`Environment::read_file`]；`EnvdEnv` 覆写为跳过挂载表校验、只要求
    /// 绝对路径——把沙箱产物复制进用户卷附件目录时，源文件本来就在挂载点外；容器本身
    /// 是隔离的，读的是容器自己的文件，不涉及宿主。通用 `read_file` / `metadata` 的
    /// 挂载校验保持不变。
    fn read_export_source(&self, path: &Path) -> Result<Vec<u8>> {
        self.read_file(path)
    }

    /// 读文件但限制体积：超过 `max_bytes` 直接报错，而不是把大文件拉进内存。
    ///
    /// 媒体管线必须用它（设计文档 §7.2：5 GB 视频整段读入会撑爆宿主）。
    fn read_file_capped(&self, path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
        let meta = self.metadata(path)?;
        if meta.len > max_bytes {
            anyhow::bail!(
                "{} 有 {} 字节，超过单次读取上限 {} 字节；大文件请走路径模式（沙箱内处理）",
                path.display(),
                meta.len,
                max_bytes
            );
        }
        self.read_file(path)
    }
    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()>;

    /// 写入并 fsync 到稳定存储。用于「写一次必须落地」的数据（用户记忆）。
    ///
    /// 与 [`Environment::write_file`] 的差别只在**耐久性**：`write_file` 只保证字节进了
    /// 内核页缓存，断电 / 进程被 kill 后可能丢。真正落盘的实现（`LocalEnv` / `EnvdEnv`）
    /// 必须覆写；默认实现只给没有「稳定存储」这一层的测试夹具。
    fn write_file_sync(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.write_file(path, data)
    }

    /// 目标不存在时创建并写入；已存在则失败（`O_EXCL` 语义）。
    ///
    /// 与 [`Environment::write_file`] 的区别：`write_file` 会覆盖，这个方法不会。
    /// 用于「只允许一个写者」的元数据落位——两个写者同时到达时只有一个能成功，
    /// 后来者拿到 `ErrorKind::AlreadyExists`（用 [`is_already_exists`] 判定）。
    ///
    /// 没有默认实现：各档位必须给出真正的原子创建，不能退化成「查一次再写」。
    /// 父目录不存在时按 `write_file` 的惯例先创建。
    fn create_new(&self, path: &Path, data: &[u8]) -> Result<()>;

    /// 复制单个文件。默认读 + 写；宿主实现保留权限位（脚本的可执行位不能丢）。
    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        let bytes = self.read_file(from)?;
        self.write_file(to, &bytes)
    }

    /// 把宿主侧文件复制进当前环境，不要求源路径落在环境的挂载表里
    /// （文件选择器给出的路径本来就在用户卷外）。宿主实现走文件级复制，
    /// 不整块读进内存；默认实现退化为宿主读取 + `write_file`。
    fn copy_from_host_file(&self, from: &Path, to: &Path) -> Result<()> {
        let bytes = crate::env::process_io().read_file(from)?;
        self.write_file(to, &bytes)
    }
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>>;

    /// 元数据。不存在 / 无权限时返回 `Err`。
    fn metadata(&self, path: &Path) -> Result<FileMetadata>;

    /// 该路径是否存在（可访问）。
    fn exists(&self, path: &Path) -> bool {
        self.metadata(path).is_ok()
    }

    /// 解析符号链接后的绝对路径。
    fn canonicalize(&self, path: &Path) -> Result<PathBuf>;

    /// 递归创建目录（已存在视为成功）。
    fn create_dir_all(&self, path: &Path) -> Result<()>;

    /// 读全文（要求合法 UTF-8，与 `fs::read_to_string` 语义一致）。
    fn read_to_string(&self, path: &Path) -> Result<String>;

    /// 流式读句柄：大文件按行扫描时必须用它，避免整文件进内存。
    fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>>;

    /// 批量遍历。**一次调用返回整批**，调用方不得逐目录往返（设计文档 §2.2）。
    fn walk(&self, root: &Path, opts: WalkOptions) -> Result<Vec<WalkEntry>>;

    /// 删除单个文件（不存在视为成功）。
    fn remove_file(&self, path: &Path) -> Result<()>;

    /// 递归删除目录（不存在视为成功）。
    fn remove_dir_all(&self, path: &Path) -> Result<()>;

    /// 重命名 / 移动（同侧路径）。默认不支持：需要原子替换的调用方要求真实实现。
    fn rename(&self, _from: &Path, _to: &Path) -> Result<()> {
        Err(anyhow::anyhow!(
            "当前执行环境（{:?}）不支持 rename",
            self.kind()
        ))
    }

    /// 标记为可执行（unix 0o700；其他平台 no-op）。
    fn set_executable(&self, path: &Path) -> Result<()>;
}

/// 当前生效的环境：会话绑定了环境就用它，否则用进程级 local 环境。
///
/// 工具层只通过这里拿 IO 能力，不直接碰 `std::fs` / `Command`。
/// 在异步上下文里安全执行**阻塞**工作。
///
/// `reqwest::blocking` 内部会创建/丢弃 tokio Runtime，直接在 async 线程上跑会 panic：
/// `Cannot drop a runtime in a context where blocking is not allowed`。
/// 异步上下文里一律丢到独立线程执行；同步上下文原地执行（不付线程开销）。
///
/// 必须包住的典型点（registry 工具跑在 tokio worker，**不会**像 terminal 那样
/// `spawn_blocking`）：`EnvdFs::{read,write,fill,wait_ready}`、`EnvdEnv::send_signal`、
/// `EnvdChild`/`EnvdPty` 的 unary、Remote 控制面 HTTP。漏包会出现在 `file_read` /
/// `file_grep` / MCP spawn 收尾，而不是 Local 宿主 fs。
pub(crate) fn run_blocking<T, F>(f: F) -> T
where
    F: FnOnce() -> T + Send,
    T: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| match scope.spawn(f).join() {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        })
    } else {
        f()
    }
}

/// `create_new` 的失败是否由「目标已存在」引起。
///
/// 各档位把这一情形统一报成 `std::io::ErrorKind::AlreadyExists`：宿主是 `O_EXCL`
/// 的真实 errno，容器里是 shell noclobber 失败后 stat 出的结论。调用方据此把
/// 「并发抢占」和真正的写失败分开——两者要给的错误文案不一样。
pub(crate) fn is_already_exists(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
    })
}

/// 测试用的**拒绝执行**环境：`kind = Headless`、恒等映射，但拒绝一切 IO。
///
/// 生产代码没有「未绑定占位」环境：没有会话环境时，入口一律显式失败
/// （`require_session` / `ctx_for_entry` / `Option<&dyn Environment>`），不存在
/// 「按部署档位兜底」这一档。这里留一份夹具，给需要「当前没有绑定执行环境」
/// 这一形态的用例**显式**使用：IO 一律报错，碰不到宿主。
#[cfg(test)]
struct TestDeniedEnv {
    workspace: PathBuf,
    home: PathBuf,
    data: PathBuf,
    skills: PathBuf,
    map: PathMap,
}

#[cfg(test)]
impl TestDeniedEnv {
    fn new() -> Self {
        Self {
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            skills: PathBuf::from("/skills"),
            map: PathMap::identity(),
        }
    }

    fn deny(op: &str) -> anyhow::Error {
        anyhow::anyhow!(
            "执行环境未绑定：当前会话应运行在沙箱里，但该线程上没有绑定（{op} 已拒绝，未在宿主执行）"
        )
    }
}

#[cfg(test)]
impl Environment for TestDeniedEnv {
    fn kind(&self) -> EnvKind {
        EnvKind::Headless
    }
    /// 别让默认实现报「不支持交互式终端」——真正原因是环境没绑定。
    fn pty_open(&self, _spec: PtySpec) -> Result<Box<dyn PtyHandle>> {
        Err(anyhow::anyhow!(
            "执行环境未绑定：当前会话运行在沙箱里，但该线程上没有绑定执行环境（终端已拒绝，未在宿主执行）"
        ))
    }
    fn workspace_root(&self) -> &Path {
        &self.workspace
    }
    fn skills_root(&self) -> &Path {
        &self.skills
    }
    fn home_root(&self) -> &Path {
        &self.home
    }
    fn data_root(&self) -> &Path {
        &self.data
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::headless()
    }
    fn path_map(&self) -> &PathMap {
        &self.map
    }
    fn exec(&self, _argv: &[String], _opts: ExecOptions) -> Result<ExecOutput> {
        Err(Self::deny("exec"))
    }
    fn spawn(&self, _argv: &[String], _opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        Err(Self::deny("spawn"))
    }
    fn read_file(&self, _path: &Path) -> Result<Vec<u8>> {
        Err(Self::deny("read_file"))
    }
    fn write_file(&self, _path: &Path, _data: &[u8]) -> Result<()> {
        Err(Self::deny("write_file"))
    }
    fn create_new(&self, _path: &Path, _data: &[u8]) -> Result<()> {
        Err(Self::deny("create_new"))
    }
    fn list_dir(&self, _path: &Path) -> Result<Vec<DirEntry>> {
        Err(Self::deny("list_dir"))
    }
    fn metadata(&self, _path: &Path) -> Result<FileMetadata> {
        Err(Self::deny("metadata"))
    }
    fn canonicalize(&self, _path: &Path) -> Result<PathBuf> {
        Err(Self::deny("canonicalize"))
    }
    fn create_dir_all(&self, _path: &Path) -> Result<()> {
        Err(Self::deny("create_dir_all"))
    }
    fn read_to_string(&self, _path: &Path) -> Result<String> {
        Err(Self::deny("read_to_string"))
    }
    fn open_reader(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
        Err(Self::deny("open_reader"))
    }
    fn walk(&self, _root: &Path, _opts: WalkOptions) -> Result<Vec<WalkEntry>> {
        Err(Self::deny("walk"))
    }
    fn remove_file(&self, _path: &Path) -> Result<()> {
        Err(Self::deny("remove_file"))
    }
    fn remove_dir_all(&self, _path: &Path) -> Result<()> {
        Err(Self::deny("remove_dir_all"))
    }
    fn rename(&self, _from: &Path, _to: &Path) -> Result<()> {
        Err(Self::deny("rename"))
    }
    fn set_executable(&self, _path: &Path) -> Result<()> {
        Err(Self::deny("set_executable"))
    }
}

/// 测试用：一个 `kind = Headless` 但不触碰宿主的环境（所有 IO 都拒绝）。
///
/// 用它表达「当前没有绑定执行环境」这一形态：需要它的用例**显式传入**，不再靠
/// 线程上碰运气拿一个未绑定占位。
#[cfg(test)]
pub(crate) fn test_denied_env() -> Arc<dyn Environment> {
    Arc::new(TestDeniedEnv::new())
}

/// 宿主 OS 的展示标签（`macOS` / `Windows` / `Linux`，其他原样）。
pub fn host_os_label() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// 原始 OS 名（`uname -s` 的 `Darwin` 之类）→ 展示标签。
pub fn normalize_os_name(raw: &str) -> String {
    match raw.trim() {
        "Darwin" => "macOS".to_string(),
        other => other.to_string(),
    }
}

/// prompt 组装用：本回合 / 本会话的执行环境。
///
/// 回合快照最准；子智能体轮次可能不在快照的 task 上，退回按会话查缓存。
/// 都没有时返回 `None`，调用方按宿主处理（local 档位就是这样）。
pub fn prompt_session_env(conversation_id: &str) -> Option<Arc<dyn Environment>> {
    if let Some(snapshot) = session_snapshot::current() {
        if snapshot.conversation_id() == conversation_id {
            return Some(snapshot.env());
        }
    }
    session_env::env_for_conversation(conversation_id)
}

/// 部署档位是否为 headless/desktop（只读一次环境变量，进程内不变）。
///
/// 解析失败返回 `Err`：把「档位未知」当成 `local` 会让远程部署下未绑定环境的
/// 会话在宿主上执行动作（`decide_host_execution` 的 None 分支）。
fn deployment_is_remote() -> Result<bool> {
    static CACHE: OnceLock<bool> = OnceLock::new();
    if let Some(remote) = CACHE.get() {
        return Ok(*remote);
    }
    let remote = remote_tier_from_config(crate::env::provider::ProviderConfig::from_env())?;
    // 只缓存成功结果：解析失败不能被记住成「local」。
    let _ = CACHE.set(remote);
    Ok(remote)
}

fn remote_tier_from_config(
    cfg: anyhow::Result<crate::env::provider::ProviderConfig>,
) -> Result<bool> {
    Ok(cfg?.resolve(None)?.tier != crate::env::provider::Tier::Local)
}

/// 宿主侧执行准入的纯判定（便于单测，不读全局配置）。
///
/// `bound` 是该会话已记录的执行环境类型，`None` = 找不到该会话的环境记录。
/// - 绑定为 `local`：允许，宿主本身就是它的执行环境。
/// - 绑定为 `headless` / `desktop`：拒绝。沙箱会话的动作不得落到宿主。
/// - 找不到记录：远程部署下拒绝（不知道会话属于哪个档位，宁可失败）；
///   standalone 部署只有宿主一个环境，允许。
pub(crate) fn decide_host_execution(
    bound: Option<EnvKind>,
    remote_deployment: bool,
    what: &str,
) -> Result<()> {
    match bound {
        Some(EnvKind::Local) => Ok(()),
        Some(kind) => {
            log::warn!(
                "host execution refused: {what} bound_kind={}",
                kind.as_str()
            );
            bail!(
                "{what}只能在宿主（local 档位）执行，当前会话运行在 {} 环境，已拒绝在宿主执行",
                kind.as_str()
            )
        }
        None if remote_deployment => {
            log::warn!("host execution refused: {what} no bound environment (remote deployment)");
            bail!("{what}需要会话的执行环境，但该会话没有环境记录，远程部署下已拒绝在宿主执行")
        }
        None => Ok(()),
    }
}

/// 会话即将在**宿主**上执行某个动作时必须先过这一关（computer 桌面 / 剪贴板 / 截屏、
/// MCP 子进程、插件 hook 脚本等）。
///
/// 没有这一关时，沙箱会话的请求会静默回落到宿主（见设计文档 §3.3「不存在宿主侧例外」）。
pub fn ensure_host_execution_allowed(conversation_id: &str, what: &str) -> Result<()> {
    let bound = session_env::env_for_conversation(conversation_id).map(|env| env.kind());
    decide_host_execution(bound, deployment_is_remote()?, what)
}

/// 指定工作区的宿主环境。只用于本地档位：路径就是本机路径。
///
/// 沙箱档位的项目和数据在容器里的 `~/.pointer` 卷上，不是本机目录的 bind mount。
/// 容器路径必须走会话环境，不要用这个函数去打开 `~/.pointer/...`。
pub fn host_env_at(root: &std::path::Path) -> Arc<dyn Environment> {
    Arc::new(local::LocalEnv::new(root.to_path_buf()))
}

/// 宿主本机环境（**固定**，不随部署档位变化）。
///
/// 给本地档位和进程自身的数据整理用。沙箱会话里的 git、文件工具和 stdio MCP
/// 走会话环境，不要用这个去执行容器里的路径。
///
/// **构造只算路径，不读任何设置**：`workspace_root` 固定是宿主 home。
///
/// 读设置会走到用户布局（`UserTree::open` → `ensure_user_layout` → 系统 / 组织
/// 技能桶的共享软链），那条路径又要一个宿主 IO；它要是回头再要 `host_env()`，
/// 同线程对同一个 `OnceLock` 二次 `get_or_init` 就挂死。初始化期本来也没有身份
/// （`load_user_settings` 只会给默认值），读设置拿不到任何有用信息——所以这里直接
/// `LocalEnv::new(home)`。`env::tests::host_env_construction_does_not_read_settings`
/// 在子进程里装「设置加载即 panic」的探针守住这条边界。
pub fn host_env() -> Arc<dyn Environment> {
    static HOST: OnceLock<Arc<dyn Environment>> = OnceLock::new();
    HOST.get_or_init(|| {
        Arc::new(LocalEnv::new(
            dirs::home_dir().unwrap_or_else(std::env::temp_dir),
        )) as Arc<dyn Environment>
    })
    .clone()
}

/// 进程自己的命令和临时文件。不进入会话槽，也不能当作某个用户的文件视图。
///
/// 就是 [`host_env`] 的同一个实例：两个名字只区分语义（宿主资源 / 进程自身），
/// 没有第二套实现。
pub fn process_io() -> Arc<dyn Environment> {
    host_env()
}

/// 进程在宿主上打开伪终端时用的工作目录。不进入会话槽。
pub fn process_io_at(root: &std::path::Path) -> Arc<dyn Environment> {
    host_env_at(root)
}

/// 按**路径侧**选环境（设计稿 4.2a）：guest 路径走会话环境，宿主专属路径走宿主。
///
/// 同一份内容在宿主和容器里各有一个路径，内容相同、路径不通用；拿 guest 路径去问
/// 宿主文件系统（或反过来）必然失败。这里只看**路径落在哪一侧**，不看资源类型：
/// 用户技能库 / 导入源在 guest 侧，app data / 安装目录 / 进程 home 在宿主侧。
///
/// 没有会话绑定：宿主侧照旧给宿主环境（Local 档位下两者是同一条路径），guest 侧在
/// 非 Local 档位直接报错，不回落宿主。
pub(crate) fn io_for_path(path: &Path) -> Result<Arc<dyn Environment>> {
    if let Some(env) = session_io_env() {
        if path_is_guest_side(env.as_ref(), path) {
            return Ok(env);
        }
        if path_is_host_owned(path) || !deployment_is_remote().unwrap_or(true) {
            return Ok(process_io());
        }
        anyhow::bail!(
            "路径既不在会话环境内、也不在宿主资源内：{}（不猜测该用哪个环境）",
            path.display()
        )
    }
    if path_is_host_owned(path) {
        return Ok(process_io());
    }
    match session_io(path, "文件操作")? {
        SessionIo::Bound(env) => Ok(env),
        SessionIo::Host => Ok(process_io()),
    }
}

/// 路径是否落在会话环境这一侧（`home` / `data` / 路径表里的 guest 挂载点）。
fn path_is_guest_side(env: &dyn Environment, path: &Path) -> bool {
    if env.path_map().is_host_passthrough() {
        return false;
    }
    if path.starts_with(env.home_root()) {
        return true;
    }
    let data = env.data_root();
    if !data.as_os_str().is_empty() && path.starts_with(data) {
        return true;
    }
    env.path_map().contains_guest(path)
}

/// 路径是否落在宿主专属根下（app data / 安装目录 / 进程 home）。
fn path_is_host_owned(path: &Path) -> bool {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(app) = crate::host::app_data() {
        roots.push(app);
    }
    if let Ok(install) = crate::host::install() {
        roots.push(install);
    }
    let home = process_io().home_root().to_path_buf();
    if !home.as_os_str().is_empty() {
        roots.push(home);
    }
    roots.iter().any(|root| path.starts_with(root))
}

fn session_io_env() -> Option<Arc<dyn Environment>> {
    current_env()
}

/// 会话 IO 的落点：绑定了环境就问它，只有 Local 档位才允许问宿主。
///
/// 判定路径是否存在**必须**经这里（或它持有的环境），不要再用裸
/// `Path::exists()` / `is_file()` / `is_dir()` 问宿主——容器里那些路径不在宿主上。
pub(crate) enum SessionIo {
    /// 当前线程绑定的会话环境（容器与本地档位都走它）。
    Bound(Arc<dyn Environment>),
    /// 没有绑定，且部署是 Local 档位：路径就是宿主路径。
    Host,
}

impl SessionIo {
    pub(crate) fn is_dir(&self, path: &Path) -> bool {
        match self {
            Self::Bound(env) => env.metadata(path).map(|m| m.is_dir).unwrap_or(false),
            Self::Host => path.is_dir(),
        }
    }

    pub(crate) fn is_file(&self, path: &Path) -> bool {
        match self {
            Self::Bound(env) => env.metadata(path).map(|m| m.is_file).unwrap_or(false),
            Self::Host => path.is_file(),
        }
    }

    pub(crate) fn exists(&self, path: &Path) -> bool {
        match self {
            Self::Bound(env) => env.exists(path),
            Self::Host => path.exists(),
        }
    }

    pub(crate) fn canonicalize(&self, path: &Path) -> PathBuf {
        match self {
            Self::Bound(env) => env.canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
            Self::Host => path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
        }
    }
}

/// 解析「这个路径该问谁」：绑定的环境 → Local 档位的宿主 → 报错。
///
/// 第三档是这次收口的关键：沙箱档位没有绑定时**不再静默回落宿主**，
/// 而是明确告诉调用方「当前没有会话环境」。调用方拿到 [`SessionIo`] 后自己判定
/// （`workspace_delegation::resolve_explicit_workspace_root` / [`io_for_path`]），
/// 需要把原因报给用户的入口直接 `?` 传播。
pub(crate) fn session_io(path: &Path, op: &str) -> Result<SessionIo> {
    // 档位解析失败按非 Local 处理（宁可报错，也不在宿主上猜）。
    let remote_deployment = match deployment_is_remote() {
        Ok(remote) => remote,
        Err(error) => {
            log::warn!("session io: 部署档位解析失败，按非 Local 处理: {error:#}");
            true
        }
    };
    match (session_io_env(), remote_deployment) {
        (Some(env), _) => Ok(SessionIo::Bound(env)),
        (None, false) => Ok(SessionIo::Host),
        (None, true) => {
            log::warn!(
                "session io refused: op={op} path={} (no bound session env, non-local deployment)",
                path.display()
            );
            Err(anyhow::anyhow!(
                "当前没有会话环境：{op} 无法执行（{}），沙箱部署下这个路径在容器里、宿主文件系统上看不到它",
                path.display()
            ))
        }
    }
}

/// 当前线程上的会话环境。没绑定就返回错误，不回落到整机。
///
/// 这是工具执行路径（terminal / file / media …）唯一的取环境方式：分发点已经绑过
/// 环境，兜底只会把漏绑定藏成别处的错误——沙箱部署下报「工作区不存在」，local
/// 部署下把命令跑到宿主上。
///
/// 错误文案刻意**不复用**工作区那套（[`WorkspaceDirState`]）：那是
/// 「工作区不可用」的措辞，这里是「调用方要求显式绑定」的契约问题，指向不同。
pub fn require_session() -> Result<SessionEnv> {
    current_session().ok_or_else(|| {
        anyhow::anyhow!(
            "执行环境未绑定，且调用方要求显式绑定：缺少当前用户的执行环境，该入口不会回落到整机文件视图\
             （请先在该线程上绑定会话环境，见 env::session_env::bind_cached / bind_and_resolve_workspace）"
        )
    })
}

/// 工作区目录的检查结果。
///
/// 以前「环境没绑定」和「沙箱里没有这个路径」都被报成「工作区目录无效或不存在」，
/// 可实际查的是**宿主**路径——报错把人带到完全错误的方向（见 `docs` 里 admin +
/// 沙箱档位部署的排查记录）。现在「没绑定」由调用方显式表达（`env = None`），
/// 这里只剩「在 / 不在」两种结果，`error()` 再按档位选文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceDirState {
    /// 目录可用。
    Present,
    /// 环境里确实没有这个目录。
    Missing,
}

impl WorkspaceDirState {
    /// 失败时给出可直接返回给用户的错误；`Present` 返回 `None`。
    ///
    /// `kind` 只用来选文案：`Local` 的路径是宿主路径，其余是沙箱 guest 路径。
    pub fn error(self, kind: EnvKind, workspace: &Path) -> Option<anyhow::Error> {
        match self {
            Self::Present => None,
            Self::Missing if kind == EnvKind::Local => Some(anyhow::anyhow!(
                "工作区目录无效或不存在: {}",
                workspace.display()
            )),
            Self::Missing => Some(anyhow::anyhow!(
                "沙箱内不存在工作区：{}",
                workspace.display()
            )),
        }
    }
}

/// 判定工作区目录是否可用。
///
/// `env` 传 `None` 表示"本线程没有绑定环境，按宿主判断"——与
/// `tools::file::path::env_is_dir` 同一套约定：调用方明确说出「没有会话环境」，
/// 这里不替它猜一个环境（也就不存在按部署档位兜底的那一档）。
pub fn workspace_dir_state(env: Option<&dyn Environment>, path: &Path) -> WorkspaceDirState {
    let Some(env) = env else {
        return if path.is_dir() {
            WorkspaceDirState::Present
        } else {
            WorkspaceDirState::Missing
        };
    };
    let present = if env.kind() == EnvKind::Local {
        path.is_dir()
    } else {
        env.metadata(path).map(|m| m.is_dir).unwrap_or(false)
    };
    if present {
        WorkspaceDirState::Present
    } else {
        WorkspaceDirState::Missing
    }
}

/// [`workspace_dir_state`] + 对应文案：可用返回 `None`，否则返回要抛的错误。
pub fn workspace_dir_error(env: Option<&dyn Environment>, path: &Path) -> Option<anyhow::Error> {
    let kind = env.map(|e| e.kind()).unwrap_or(EnvKind::Local);
    workspace_dir_state(env, path).error(kind, path)
}

thread_local! {
    // (写入时的回合标记, 环境)：标记与本回合不一致时直接忽略，
    // 不让别的回合留在同一线程上的残留顶掉本回合的快照。
    static CURRENT_ENV: RefCell<Option<(usize, SessionEnv)>> = const { RefCell::new(None) };
}

/// 会话级环境绑定。tokio 任务换线程后 thread-local 不会跟随，每个重新进入的分发点都要重放。
///
/// 槽里只能是 [`SessionEnv`]。整机文件视图放不进来。
pub struct EnvironmentGuard {
    previous: Option<(usize, SessionEnv)>,
}

impl EnvironmentGuard {
    pub fn enter(env: SessionEnv) -> Self {
        let next = (session_snapshot::token(), env);
        let previous = CURRENT_ENV.with(|slot| slot.borrow_mut().replace(next));
        Self { previous }
    }

    /// 清除绑定（会话结束 / 测试收尾），`Drop` 时恢复原值。
    pub fn clear() -> Self {
        let previous = CURRENT_ENV.with(|slot| slot.borrow_mut().take());
        Self { previous }
    }
}

impl Drop for EnvironmentGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_ENV.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// 当前生效的会话环境：**线程紧作用域**优先，其次本回合的快照。
///
/// 两层都是显式的、有明确所有者的绑定：
///
/// - 线程槽只在同步紧作用域里被重放（`ToolContextGuard`、`spawn_blocking` 闭包），
///   调用返回即恢复，不会跨 `await`；
/// - 回合快照挂在 task 上（见 [`session_snapshot`]），跨 `await` / 跨线程都跟着
///   task 走，回合结束由 `scope` 出栈。
///
/// 不再存在「整回合持有一个 thread-local guard」的形态，所以并发回合不会互相
/// 覆盖，也不会把 `previous` 写到别的线程上。
pub fn current_session() -> Option<SessionEnv> {
    let token = session_snapshot::token();
    CURRENT_ENV
        .with(|slot| slot.borrow().clone())
        .filter(|(owner, _)| *owner == token)
        .map(|(_, env)| env)
        .or_else(|| session_snapshot::current().map(|snapshot| snapshot.session().clone()))
}

/// 当前线程绑定的环境；未绑定时返回 `None`。
///
/// 返回值来自会话环境，不会是整机恒等映射。
pub fn current_env() -> Option<Arc<dyn Environment>> {
    current_session().map(|session| session.environment())
}

/// 是否已绑定非默认环境。
pub fn is_bound() -> bool {
    current_session().is_some()
}

/// 提示词 `{{workspace_root}}` 的取值来源。
///
/// 顺序全部是**显式归属**的来源，不再看裸 `current_env()`：
///
/// 1. 当前工具调用的上下文（同步紧作用域，最具体）；
/// 2. 本回合的快照（`session_snapshot`）；
/// 3. 该会话缓存里的环境（后台任务 / 阻塞线程）；
/// 4. 调用方给的值——**按环境能力采信**，见 `client_fallback_workspace`。
///
/// 前三处都是会话内路径（容器里是 `~/.pointer/workspaces`）。第 4 处是客户端存下来的
/// 路径，只有能翻译进本会话环境时才进提示词；翻不过去就返回空串——宁可让提示词
/// 说「未绑定」，也不能把模型指到一个当前环境里不存在的路径上。
pub fn prompt_workspace_root(conversation_id: &str, fallback: &str) -> String {
    if let Some(ctx) = crate::tools::context::current_tool_context() {
        let path = ctx.workspace_root().display().to_string();
        if !path.trim().is_empty() {
            return path;
        }
    }
    if let Some(snapshot) = session_snapshot::current() {
        let path = snapshot.workspace_root().display().to_string();
        if !path.trim().is_empty() {
            return path;
        }
    }
    let conversation_id = conversation_id.trim();
    let env = if conversation_id.is_empty() {
        None
    } else {
        crate::env::session_env::env_for_conversation(conversation_id)
    };
    if let Some(env) = env.as_deref() {
        let path = env.workspace_root().display().to_string();
        if !path.trim().is_empty() {
            log::info!(
                "prompt workspace: session cache conversation={conversation_id} path={path}"
            );
            return path;
        }
    }
    client_fallback_workspace(crate::process_entry::current(), env.as_deref(), fallback)
        .unwrap_or_default()
}

/// 第 4 级兜底的判定：客户端给的 `workspace_root` 能不能进提示词。
///
/// 判据是**当前环境能不能解析这个路径**，不是「客户端说过什么」：
///
/// - **桌面壳**：执行档位固定宿主直跑（`local` + `host`），恒等映射，客户端路径
///   就是宿主路径、也就是本会话环境里的路径，原样采信；
/// - **其他入口**：客户端给的是**宿主**坐标（web 端还是个自由文本框）。只有能翻译
///   进本会话的挂载表才采信，翻不过去返回 `None`——典型场景是容器档位下客户端
///   手打的宿主路径，容器里根本没有这个位置；
/// - **没有会话环境**（`env_for_conversation` 为空）且不是桌面壳：无从校验，`None`。
///
/// 入口作为显式参数传入（不读进程全局），两种入口都能在单测里确定性地覆盖。
fn client_fallback_workspace(
    entry: crate::process_entry::ProcessEntry,
    env: Option<&dyn Environment>,
    fallback: &str,
) -> Option<String> {
    let fallback = fallback.trim();
    if fallback.is_empty() {
        return None;
    }
    if entry == crate::process_entry::ProcessEntry::Desktop {
        return Some(fallback.to_string());
    }
    resolve_client_workspace(env?, fallback)
}

/// 把客户端路径翻译成本会话环境里的路径；翻译不过去返回 `None`。
fn resolve_client_workspace(env: &dyn Environment, fallback: &str) -> Option<String> {
    let path = std::path::Path::new(fallback);
    let map = env.path_map();
    // 客户端存的是**宿主**路径：翻成环境内路径（容器里是 `~/.pointer/workspaces`）才可用。
    if let Ok(mapped) = map.to_agent(path) {
        let mapped = mapped.display().to_string();
        if !mapped.trim().is_empty() {
            return Some(mapped);
        }
    }
    // 已经是环境内路径（客户端回显了容器路径）：原样采信。
    map.to_host(path).ok().map(|_| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `host_env()` 在**进程内第一个**碰宿主环境时也必须能构造完。
    ///
    /// 构造会读生效设置 → 用户布局（`UserTree::open` → `ensure_user_layout` →
    /// 系统 / 组织技能桶），那条路径要一个宿主 IO。它要是回头再要 `host_env()`，
    /// 同线程对同一个 `OnceLock` 二次 `get_or_init` 就挂死——这正是
    /// `console_session::tests::workspace_supports_independent_console_sessions`
    /// 单跑时挂住的原因。父进程里 `host_env` 早被别人初始化过，测不出这个顺序，
    /// 所以起一个子进程、在里面先碰它；看门狗 60s（挂死时整个测试进程会一起卡住，
    /// CI 只会看到超时，这里先自己失败）。
    ///
    /// 子进程里先把四个**技能路径函数**逐个碰一遍，再碰 `host_env()`：`host_env()`
    /// 的构造只算路径（不读设置），路径函数里再要宿主 IO 也不会绕回初始化闭包，
    /// 所以按顺序触碰是安全的。顺序本身仍是回归约束：路径函数一旦被拉进构造闭包，
    /// 同线程 `OnceLock` 二次初始化就会挂死，这条测试会立刻超时变红。
    #[test]
    fn host_env_constructs_as_first_host_touch() {
        const MARKER: &str = "POINTER_HOST_ENV_FIRST_CHILD";
        const CHILD_TEST: &str = "env::tests::host_env_constructs_as_first_host_touch";
        if std::env::var_os(MARKER).is_some() {
            // 有身份才会走到用户布局（没有身份时 `load_user_settings` 直接给默认值）。
            let _uid = crate::session_user_env::SessionUserIdGuard::enter("host-env-first".into());
            let probes: [(&str, fn() -> Result<PathBuf>); 4] = [
                (
                    "pointer_skills_dir",
                    crate::skills::external::pointer_skills_dir,
                ),
                (
                    "pointer_home_dir",
                    crate::skills::external::pointer_home_dir,
                ),
                (
                    "system_skills_dir",
                    crate::skills::external::system_skills_dir,
                ),
                (
                    "org_skills_cache_dir",
                    crate::skills::external::org_skills_cache_dir,
                ),
            ];
            for (name, probe) in probes {
                let path = probe().unwrap_or_else(|err| panic!("{name}() 失败: {err:#}"));
                assert!(
                    !path.as_os_str().is_empty(),
                    "{name}() 返回了空路径"
                );
            }
            let env = host_env();
            assert_eq!(env.kind(), EnvKind::Local);
            return;
        }
        let exe = std::env::current_exe().expect("定位当前测试二进制");
        let mut child = std::process::Command::new(exe)
            .args([CHILD_TEST, "--exact", "--nocapture"])
            .env(MARKER, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("启动子进程");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match child.try_wait().expect("等待子进程") {
                Some(status) => {
                    assert!(
                        status.success(),
                        "子进程里的 host_env() 没构造完（{status}）"
                    );
                    return;
                }
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "host_env() 在空进程里 60s 没返回：初始化路径又绕回 host_env() 了"
                    );
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    /// `host_env()` 的构造**不得读设置**：只算路径。
    ///
    /// 读设置会走到用户布局（`UserTree::open` → `ensure_user_layout` → 系统 / 组织
    /// 技能桶），那条路径又要一个宿主 IO；它要是回头再要 `host_env()`，同线程
    /// `OnceLock` 二次 `get_or_init` 就挂死。父进程里 `host_env` 早被初始化过，
    /// 测不出构造期的读取，所以起子进程、打开「设置加载即 panic」的探针再构造。
    ///
    /// 两条断言：
    /// 1. 探针真的装上了（直接读一次设置会 panic）——否则绿灯是假的；
    /// 2. `host_env()` 构造成功，探针没被触发。
    #[test]
    fn host_env_construction_does_not_read_settings() {
        const MARKER: &str = "POINTER_HOST_ENV_NO_SETTINGS_CHILD";
        const CHILD_TEST: &str = "env::tests::host_env_construction_does_not_read_settings";
        if std::env::var_os(MARKER).is_some() {
            let armed = std::panic::catch_unwind(|| {
                crate::platform_config::effective_settings_global();
            });
            assert!(
                armed.is_err(),
                "设置门禁没装上：子进程里读设置应当 panic（{} 未生效）",
                crate::storage::FORBID_SETTINGS_READ_ENV
            );
            let env = host_env();
            assert_eq!(env.kind(), EnvKind::Local);
            return;
        }
        let exe = std::env::current_exe().expect("定位当前测试二进制");
        let mut child = std::process::Command::new(exe)
            .args([CHILD_TEST, "--exact", "--nocapture"])
            .env(MARKER, "1")
            .env(crate::storage::FORBID_SETTINGS_READ_ENV, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("启动子进程");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match child.try_wait().expect("等待子进程") {
                Some(status) => {
                    assert!(
                        status.success(),
                        "子进程里的 host_env() 构造期读了设置（{status}）"
                    );
                    return;
                }
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "host_env() 在空进程里 60s 没返回：初始化路径又绕回 host_env() 了"
                    );
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    fn temp_env(dir: &Path) -> SessionEnv {
        SessionEnv::open_roots("test", dir, dir, dir).expect("session")
    }

    /// 生产环境实现的档位不变量：**非 Local 档位不得配整机直通**。
    ///
    /// 媒体（`read_chat_media_preview_in_env` / `chat_media_body_in_env`）与出站
    /// （`SessionOrHostIo`）现在按 `kind()` 选读取面，不看路径长相。一旦有人给沙箱
    /// （docker / envd / desktop）配上 `PathMap::identity()`，这两层就会拿 guest
    /// 坐标去问宿主——读到宿主上的同名文件，或者把「容器里没有」说成「文件不存在」。
    /// 这条用例把生产实现逐类过一遍，配错立刻红。
    ///
    /// 两处**刻意**的例外，也在这里锁住：
    ///
    /// - `LocalEnv::for_user`（Local 档位的用户树）不是直通：它只挂该用户的
    ///   home / data。所以「Local ⟺ 直通」并不成立，别为了对称把用户树改成整机视图。
    /// - 测试夹具 [`test_denied_env`] 是 `Headless` + 恒等映射，但它拒绝一切 IO，
    ///   不是「沙箱配了直通」。生产代码不构造它，所以下面的不变量在生产实现上是
    ///   无例外的。
    #[test]
    fn host_passthrough_only_in_local_kind() {
        use super::envd_backed::{EnvdBackedEnv, SandboxControl};
        use super::envd_env::{EnvdEnv, EnvdEnvSpec};

        struct NoopControl;
        impl SandboxControl for NoopControl {
            fn destroy(&self) -> Result<()> {
                Ok(())
            }
        }

        fn sandbox_dataplane(
            tmp: &Path,
            kind: EnvKind,
            capabilities: Capabilities,
        ) -> EnvdEnv {
            EnvdEnv::stub_for_tests(EnvdEnvSpec {
                envd_url: "http://127.0.0.1:9".into(),
                workspace_root: PathBuf::from(crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT),
                skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
                home_root: PathBuf::from(super::mounts::GUEST_HOME),
                data_root: PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT),
                path_map: PathMap::new(vec![Mount::new(tmp, crate::workspace_resolve::SANDBOX_DATA_ROOT, false)]),
                kind,
                capabilities,
                enforce_guest_map: true,
                guest_os_hint: Some("Linux"),
                default_env: std::collections::BTreeMap::new(),
                guest_user: None,
            })
        }

        let tmp = tempfile::tempdir().expect("tmp");

        // 1. 宿主直跑：整机恒等映射，Local 档位。
        let host = LocalEnv::new(tmp.path());
        assert_eq!(host.kind(), EnvKind::Local);
        assert!(host.path_map().is_host_passthrough());

        // 2. Local 档位的用户树：kind 仍是 Local，但不是整机视图。
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        let user_tree = SessionEnv::open_roots("env-invariant-user", tmp.path(), &data, tmp.path())
            .expect("user tree session");
        assert_eq!(user_tree.kind(), EnvKind::Local);
        assert!(
            !user_tree.path_map().is_host_passthrough(),
            "Local 用户树不能是整机直通视图"
        );

        // 3. 沙箱：docker headless / desktop / envd 数据面（enforce_guest_map）。
        let docker_headless = EnvdBackedEnv::new(
            NoopControl,
            sandbox_dataplane(tmp.path(), EnvKind::Headless, Capabilities::headless()),
        );
        let desktop = EnvdBackedEnv::new(
            NoopControl,
            sandbox_dataplane(tmp.path(), EnvKind::Desktop, Capabilities::desktop()),
        );
        let envd = sandbox_dataplane(tmp.path(), EnvKind::Headless, Capabilities::headless());
        let sandboxes: [(&str, &dyn Environment); 3] = [
            ("docker-headless", &docker_headless),
            ("desktop", &desktop),
            ("envd", &envd),
        ];
        for (label, env) in sandboxes {
            assert_ne!(env.kind(), EnvKind::Local, "{label}: 沙箱档位不能报 Local");
            assert!(
                !env.path_map().is_host_passthrough(),
                "{label}: 非 Local 档位不能配整机直通——媒体/出站会拿 guest 坐标去问宿主"
            );
        }

        // 4. 测试夹具：唯一允许「非 Local + 恒等映射」的实现，它拒绝一切 IO。
        //    生产代码不构造它（没有会话环境时入口直接失败），这里只剩夹具。
        let denied = test_denied_env();
        assert_ne!(denied.kind(), EnvKind::Local);
    }

    /// `create_new` 的 AlreadyExists 判定要能穿过 `context` 包装。
    ///
    /// `worktree/metadata.rs` 靠它把「并发抢占」和真正的写失败分成两种文案，
    /// 所以链上任何一层是 `AlreadyExists` 都必须认出来。
    #[test]
    fn already_exists_classifier_walks_the_context_chain() {
        let error = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "exists",
        ))
        .context("cannot write worktree owner");
        assert!(is_already_exists(&error), "{error:#}");
        assert!(!is_already_exists(&anyhow::anyhow!("disk on fire")));
        let denied = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert!(!is_already_exists(&denied));
    }

    /// 只实现「按路径表写宿主」的假环境：用来证明 guest 路径不会被当成宿主路径。
    struct MappedWriteEnv {
        map: PathMap,
        home: PathBuf,
        data: PathBuf,
        workspace: PathBuf,
    }

    impl Environment for MappedWriteEnv {
        fn kind(&self) -> EnvKind {
            EnvKind::Headless
        }
        fn workspace_root(&self) -> &Path {
            &self.workspace
        }
        fn skills_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer/skills")
        }
        fn home_root(&self) -> &Path {
            &self.home
        }
        fn data_root(&self) -> &Path {
            &self.data
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::headless()
        }
        fn path_map(&self) -> &PathMap {
            &self.map
        }
        fn exec(&self, _argv: &[String], _opts: ExecOptions) -> Result<ExecOutput> {
            anyhow::bail!("MappedWriteEnv: exec not used")
        }
        fn spawn(&self, _argv: &[String], _opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
            anyhow::bail!("MappedWriteEnv: spawn not used")
        }
        fn read_file(&self, _path: &Path) -> Result<Vec<u8>> {
            anyhow::bail!("MappedWriteEnv: read_file not used")
        }
        fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
            let host = self.map.to_host(path)?;
            if let Some(parent) = host.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&host, data)?;
            Ok(())
        }
        fn create_new(&self, path: &Path, data: &[u8]) -> Result<()> {
            let host = self.map.to_host(path)?;
            if let Some(parent) = host.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&host)?;
            std::io::Write::write_all(&mut file, data)?;
            Ok(())
        }
        fn list_dir(&self, _path: &Path) -> Result<Vec<DirEntry>> {
            anyhow::bail!("MappedWriteEnv: list_dir not used")
        }
        fn metadata(&self, path: &Path) -> Result<FileMetadata> {
            let host = self.map.to_host(path)?;
            let meta = std::fs::symlink_metadata(&host)?;
            Ok(FileMetadata {
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
        fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
            Ok(path.to_path_buf())
        }
        fn create_dir_all(&self, path: &Path) -> Result<()> {
            std::fs::create_dir_all(self.map.to_host(path)?)?;
            Ok(())
        }
        fn read_to_string(&self, _path: &Path) -> Result<String> {
            anyhow::bail!("MappedWriteEnv: read_to_string not used")
        }
        fn open_reader(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
            anyhow::bail!("MappedWriteEnv: open_reader not used")
        }
        fn walk(&self, _root: &Path, _opts: WalkOptions) -> Result<Vec<WalkEntry>> {
            anyhow::bail!("MappedWriteEnv: walk not used")
        }
        fn remove_file(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedWriteEnv: remove_file not used")
        }
        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            anyhow::bail!("MappedWriteEnv: remove_dir_all not used")
        }
        fn set_executable(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
    }

    /// 按**路径侧**选环境：guest 路径走会话环境，宿主专属路径走进程环境（设计稿 4.2a）。
    ///
    /// 容器档位下 guest 路径（`/home/pointer/...`）在宿主上并不存在：写它必须经过
    /// 会话环境，落到挂载表指向的宿主目录，而不是在宿主上凭空造 `/home/pointer`。
    #[test]
    fn io_for_path_routes_guest_paths_to_the_session_and_host_paths_to_the_process() {
        let tmp = tempfile::tempdir().expect("tmp");
        let host_home = tmp.path().join("home");
        let host_ws = tmp.path().join("ws");
        for dir in [&host_home, &host_ws] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        // 只挂 home：数据根 `/home/pointer/.pointer` 是 home 下的目录，不是独立挂载点。
        let map = PathMap::new(vec![Mount::new(&host_home, "/home/pointer", false)]);
        let inner = Arc::new(MappedWriteEnv {
            map,
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: host_ws,
        });
        let session = SessionEnv::wrap("io-for-path", "conv-io-path", inner).expect("session");
        let _guard = EnvironmentGuard::enter(session);

        let guest = Path::new("/home/pointer/.pointer/skills/user");
        let io = io_for_path(guest).expect("guest path resolves");
        assert!(
            !Arc::ptr_eq(&io, &process_io()),
            "guest 路径必须走会话环境，不能落到宿主"
        );
        io.create_dir_all(guest).expect("mkdir through env");
        assert!(
            host_home.join(".pointer/skills/user").is_dir(),
            "guest 目录要落到挂载表指向的宿主目录"
        );

        // 宿主专属路径（app data）走进程环境。
        let app = crate::host::app_data().expect("app data").join("io-for-path");
        let host_io = io_for_path(&app).expect("host path resolves");
        assert!(
            Arc::ptr_eq(&host_io, &process_io()),
            "宿主专属路径必须走进程环境"
        );
    }

    /// 档位配置解析失败不能被当成 `local`：远程部署下那会放开宿主执行。
    #[test]
    fn remote_tier_from_config_reports_config_failure_instead_of_local() {
        let error = remote_tier_from_config(Err(anyhow::anyhow!("bad environment config")))
            .expect_err("config failure must be an error, not `false` (local)");
        assert!(
            format!("{error:#}").contains("bad environment config"),
            "unexpected error: {error:#}"
        );
    }

    /// 并发回合共用工作线程时，另一个回合留在该线程上的绑定不能顶掉本回合。
    #[tokio::test]
    async fn stale_thread_slot_does_not_override_turn_snapshot() {
        let other_dir = tempfile::tempdir().expect("tempdir");
        let other = SessionEnv::open_roots("other", other_dir.path(), other_dir.path(), other_dir.path())
            .expect("other session");
        // 模拟「另一个回合在这个线程上绑过环境」：没有本回合快照时写入。
        let _stale = EnvironmentGuard::enter(other.clone());

        let mine_dir = tempfile::tempdir().expect("tempdir");
        let mine = SessionEnv::open_roots("mine", mine_dir.path(), mine_dir.path(), mine_dir.path())
            .expect("mine session");
        let snapshot = session_snapshot::SessionSnapshot::new(
            "conv-mine",
            "user-mine",
            mine.clone(),
            mine_dir.path(),
        );
        session_snapshot::run_scoped(snapshot, async {
            let current = current_session().expect("snapshot must answer");
            assert_eq!(
                current.scope().id,
                mine.scope().id,
                "本回合必须读到自己，读到的是 {}",
                current.scope().id
            );
        })
        .await;
    }

    /// 服务端壳 + 没有会话环境：客户端路径无从校验，提示词里**不给**。
    ///
    /// 空串是有意义的答案：`{{workspace_root}}` 会渲染成「未绑定」措辞，
    /// 而不是一个容器里不存在的宿主路径。
    #[test]
    fn prompt_workspace_root_drops_unresolvable_client_path() {
        assert!(!is_bound());
        // 并发用例可能把进程入口短暂切到桌面壳（那期间客户端路径本就该被采信），
        // 所以按当前入口取期望值；第 4 级的判定本身由 `client_fallback_*` 那组
        // 用例确定性地锁住。
        let expected =
            if crate::process_entry::current() == crate::process_entry::ProcessEntry::Desktop {
                "/tmp/ws"
            } else {
                ""
            };
        assert_eq!(prompt_workspace_root("", "  /tmp/ws  "), expected);
    }

    #[test]
    fn prompt_workspace_root_uses_cached_session_when_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let id = format!("prompt-ws-{}", uuid::Uuid::new_v4());
        crate::env::session_env::remember_local_for_test(&id, dir.path());
        assert!(!is_bound());
        let host = "/tmp/pointer-chat-verify/docker-data/session-sandboxes/local-admin";
        let got = prompt_workspace_root(&id, host);
        let expected = dir.path().canonicalize().expect("canonical workspace");
        assert_eq!(std::path::Path::new(&got), expected.as_path());
        assert!(!got.contains("pointer-chat-verify"), "{got}");
    }

    #[test]
    fn prompt_workspace_root_uses_cached_container_workspace() {
        let id = format!("prompt-docker-{}", uuid::Uuid::new_v4());
        let inner = std::sync::Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
            "prompt-docker",
        ));
        crate::env::session_env::remember_env_for_test(&id, inner);
        let host = "/tmp/pointer-chat-verify/docker-data/session-sandboxes/local-admin";
        let got = prompt_workspace_root(&id, host);
        assert_eq!(got, "/home/pointer/.pointer/workspaces");
        assert!(!got.contains("pointer-chat-verify"), "{got}");
    }

    /// 第 4 级兜底：容器档位（非桌面入口）下客户端传宿主路径 → 不采信。
    ///
    /// 容器里的坐标是 guest（`~/.pointer/workspaces`），宿主路径在容器里根本不存在；
    /// 把它写进提示词，模型照着用就会报「路径不存在」。
    #[test]
    fn client_fallback_rejects_host_path_in_container_env() {
        let container = crate::env::docker::DockerEnv::fake_for_tests("prompt-docker");
        assert_eq!(
            client_fallback_workspace(
                crate::process_entry::ProcessEntry::Server,
                Some(&container as &dyn Environment),
                "/tmp/pointer-chat-verify/docker-data/session-sandboxes/local-admin",
            ),
            None
        );
    }

    /// 桌面壳恒等映射：客户端路径就是宿主路径，原样采信（不翻译、不改写）。
    #[test]
    fn client_fallback_trusts_desktop_entry() {
        assert_eq!(
            client_fallback_workspace(
                crate::process_entry::ProcessEntry::Desktop,
                None,
                "  /Users/me/proj  ",
            ),
            Some("/Users/me/proj".to_string())
        );
    }

    /// 服务端壳 + 没有会话环境：无从校验 → 不给（空值留给提示词说「未绑定」）。
    #[test]
    fn client_fallback_without_env_returns_none() {
        for fallback in ["/tmp/ws", "   ", ""] {
            assert_eq!(
                client_fallback_workspace(
                    crate::process_entry::ProcessEntry::Server,
                    None,
                    fallback
                ),
                None,
                "{fallback:?}"
            );
        }
    }

    /// 宿主直跑的会话环境（恒等映射）：客户端宿主路径就是本会话路径，采信。
    #[test]
    fn client_fallback_accepts_host_path_in_local_env() {
        let dir = tempfile::tempdir().unwrap();
        let env = temp_env(dir.path()).environment();
        let ws = dir.path().canonicalize().unwrap().display().to_string();
        assert_eq!(
            client_fallback_workspace(
                crate::process_entry::ProcessEntry::Server,
                Some(env.as_ref()),
                &ws
            ),
            Some(ws.clone())
        );
    }

    #[test]
    fn require_session_refuses_to_fall_back_when_unbound() {
        // 严格入口：没绑定就报错，绝不按部署档位兜底。
        assert!(!is_bound());
        let err = require_session().map(|_| ()).unwrap_err().to_string();
        assert!(err.contains("执行环境未绑定"), "{err}");
        assert!(err.contains("要求显式绑定"), "{err}");
        // 不能复用工作区那套文案：那是「路径不可用」，会把人带偏。
        assert!(!err.contains("工作区"), "{err}");
        assert!(!err.contains("沙箱内不存在"), "{err}");
    }

    #[test]
    fn require_session_returns_the_bound_env() {
        let dir = tempfile::tempdir().unwrap();
        let _g = EnvironmentGuard::enter(temp_env(dir.path()));
        let env = require_session().expect("绑定后必须拿得到").environment();
        assert_eq!(env.kind(), EnvKind::Local);
        // `LocalEnv` 在构造时规范化路径（macOS 上 `/var` → `/private/var`）。
        assert_eq!(env.workspace_root(), dir.path().canonicalize().unwrap());
    }

    /// 线程紧作用域（`EnvironmentGuard`）只服务 `require_session` / `current_env`。
    ///
    /// 提示词的工作区**不再**把裸线程绑定当作归属依据：能决定「这是谁的工作区」的
    /// 只有显式来源（工具上下文 / 回合快照 / 会话缓存）。这里同时锁住两件事：
    /// 绑定期间 `require_session` 拿得到，而提示词工作区的结论不因这次绑定改变。
    #[test]
    fn guard_binds_env_and_restores_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let env = temp_env(dir.path());
        let before = prompt_workspace_root("", "/ignored");
        {
            let _g = EnvironmentGuard::enter(env.clone());
            assert!(is_bound());
            assert_eq!(
                require_session().unwrap().environment().workspace_root(),
                dir.path().canonicalize().unwrap()
            );
            assert_eq!(
                prompt_workspace_root("", "/ignored"),
                before,
                "裸线程绑定不能决定提示词工作区"
            );
        }
        assert!(!is_bound());
        assert_eq!(prompt_workspace_root("", "/ignored"), before);
    }

    /// 回合快照才是提示词工作区的来源（跨 `await` / 跨线程都跟着 task 走）。
    #[tokio::test]
    async fn prompt_workspace_root_uses_the_turn_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let scope = SessionScope::id_for("snapshot-user", "").expect("scope");
        let session = SessionEnv::open_roots(&scope, dir.path(), dir.path(), dir.path())
            .expect("session");
        let snapshot = session_snapshot::SessionSnapshot::from_session(
            "conv-snapshot",
            "snapshot-user",
            session,
        );
        let expected = dir.path().canonicalize().unwrap().display().to_string();
        let got = session_snapshot::run_scoped(snapshot, async {
            tokio::task::yield_now().await;
            prompt_workspace_root("", "/fallback")
        })
        .await;
        assert_eq!(got, expected);
        // 回合结束：快照出栈，不会再给出快照里的路径（之后取什么由入口能力决定）。
        assert_ne!(prompt_workspace_root("", "/fallback"), expected);
    }

    #[test]
    fn nested_guards_restore_outer_binding() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let _outer = EnvironmentGuard::enter(temp_env(a.path()));
        {
            let _inner = EnvironmentGuard::enter(temp_env(b.path()));
            assert_eq!(
                current_env().unwrap().workspace_root(),
                b.path().canonicalize().unwrap()
            );
        }
        assert_eq!(
            current_env().unwrap().workspace_root(),
            a.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn capabilities_match_kind() {
        assert_eq!(Capabilities::local().read_scope, ReadScope::Host);
        assert!(!Capabilities::headless().desktop);
        assert!(Capabilities::desktop().desktop);
        assert_eq!(EnvKind::Local.as_str(), "local");
    }

    /// 宿主准入判定的全部组合：沙箱会话绝不能放行到宿主。
    #[test]
    fn host_execution_decision_matrix() {
        // local 会话：宿主就是它的环境，任何部署都放行。
        assert!(decide_host_execution(Some(EnvKind::Local), true, "x").is_ok());
        assert!(decide_host_execution(Some(EnvKind::Local), false, "x").is_ok());
        // 沙箱会话：无论部署模式都拒绝（headless / desktop 都不允许落宿主）。
        for kind in [EnvKind::Headless, EnvKind::Desktop] {
            for remote in [true, false] {
                let err = decide_host_execution(Some(kind), remote, "屏幕截图")
                    .expect_err("沙箱会话不能落宿主")
                    .to_string();
                assert!(err.contains("已拒绝在宿主执行"), "{err}");
                assert!(err.contains(kind.as_str()), "{err}");
            }
        }
        // 找不到会话环境记录：远程部署拒绝，standalone 放行。
        let err = decide_host_execution(None, true, "插件 hook 脚本")
            .expect_err("远程部署下无记录必须拒绝")
            .to_string();
        assert!(err.contains("没有环境记录"), "{err}");
        assert!(decide_host_execution(None, false, "插件 hook 脚本").is_ok());
    }

    /// 会话登记为 headless 时，宿主准入必须失败（模拟「沙箱会话请求宿主桌面」）。
    #[test]
    fn headless_conversation_cannot_reach_host_desktop() {
        let cid = "env-mod-headless-host-guard";
        session_env::remember_env_for_test(cid, test_denied_env());
        assert!(
            ensure_host_execution_allowed(cid, "键盘操作").is_err(),
            "headless 会话不能被放行到宿主"
        );
        session_env::release(cid);
    }

    /// 会话登记为 local 时，宿主准入放行（admin / standalone 的正常路径）。
    #[test]
    fn local_conversation_may_use_host() {
        let dir = tempfile::tempdir().unwrap();
        let cid = "env-mod-local-host-guard";
        session_env::remember_local_for_test(cid, dir.path());
        assert!(ensure_host_execution_allowed(cid, "键盘操作").is_ok());
        session_env::release(cid);
    }

    #[test]
    fn denied_env_refuses_host_io_instead_of_leaking() {
        // headless 档位下没绑定会话环境时，绝不能静默回落宿主。
        let env = test_denied_env();
        assert_eq!(env.kind(), EnvKind::Headless);
        assert_eq!(env.workspace_root(), Path::new("/home/pointer/.pointer/workspaces"));
        let err = env
            .exec(
                &["/bin/echo".to_string(), "hi".to_string()],
                ExecOptions::default(),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("未绑定"), "错误应说明未绑定：{err}");
        assert!(env.read_file(Path::new("/etc/hostname")).is_err());
        assert!(env.write_file(Path::new("/tmp/x"), b"x").is_err());
    }

    #[test]
    fn workspace_dir_state_matches_host_for_none_and_local() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path();
        let missing = dir.path().join("nope");

        // 没绑定环境：按宿主判断（local 账号的老行为）。
        assert_eq!(
            workspace_dir_state(None, present),
            WorkspaceDirState::Present
        );
        assert_eq!(
            workspace_dir_state(None, &missing),
            WorkspaceDirState::Missing
        );

        // 绑了 local 环境：宿主判断。
        let local = LocalEnv::new(dir.path());
        assert_eq!(
            workspace_dir_state(Some(&local), present),
            WorkspaceDirState::Present
        );
        assert_eq!(
            workspace_dir_state(Some(&local), &missing),
            WorkspaceDirState::Missing
        );
    }

    #[test]
    fn workspace_dir_error_names_the_real_cause() {
        let ws = Path::new("/tmp/pointer-ws-error-text");
        let missing_sandbox = WorkspaceDirState::Missing
            .error(EnvKind::Headless, ws)
            .unwrap()
            .to_string();
        assert!(
            missing_sandbox.contains("沙箱内不存在工作区"),
            "{missing_sandbox}"
        );

        let missing_host = WorkspaceDirState::Missing
            .error(EnvKind::Local, ws)
            .unwrap()
            .to_string();
        assert!(
            missing_host.contains("工作区目录无效或不存在"),
            "{missing_host}"
        );

        assert!(WorkspaceDirState::Present
            .error(EnvKind::Local, ws)
            .is_none());
    }

    /// 守卫匹配的宿主直连模式（正则）。
    ///
    /// 用正则而不是 `contains`：`dirs::` 会被 `super::runtime_dirs::` 这类标识符
    /// 命中，`\b` 词边界能避开；`fs::read` 也要求前后是边界，不会吃到
    /// `tokio_fs::read_all`。
    /// 只冻结 `std::fs::` / `fs::read|write` 是不够的：真正落盘的调用大多不带 `fs::`
    /// 前缀（`File::create`、`OpenOptions::new().create_new(true)`），而 `use std::fs;`
    /// 之后的裸 `fs::` 调用又完全绕开 `std::fs::` 这条。所以下面的清单按「写盘真身」
    /// 补齐，宁可多抓一处，也不留一个静默的空转正则。
    const BYPASS_PATTERNS: &[&str] = &[
        // 模块限定：整条路径直接点名宿主。
        r"\bstd::fs::",
        r"\btokio::fs::",
        r"\bstd::process::Command\b",
        // 裸 `fs::`（`use std::fs;` 之后）：读、写、建删目录、改名、复制全在这里。
        r"\bfs::",
        // 写盘真身：`File::create` / `OpenOptions::new().create_new(true)` 不带 `fs::`。
        r"\bFile::(?:open|create|create_new)\b",
        r"\bOpenOptions::new\b",
        // 字节搬运：`std::io::copy` 是「打开一个、写到另一个」的最短路径。
        r"\bstd::io::copy\b",
        r"\bio::copy\b",
        // 进程与路径探测。
        r"\bCommand::new\b",
        r"\.exists\(\)",
        r"\.is_file\(\)",
        r"\.is_dir\(\)",
        r"\.canonicalize\(\)",
        r"\bdirs::",
        r"\btempfile::",
    ];

    /// 宿主访问的**资源类型**：守卫不只看「碰没碰宿主」，还看碰的是谁的文件。
    ///
    /// 这一维度不是分类癖。上一版豁免表只有「模块 + 处数」，`media/store.rs` 那行写着
    /// 「媒体库落盘在应用数据目录」也照样过——而它实际写的是用户数据卷
    /// `{app_data}/users/{key}/home/.pointer/attachments/{conv}`。写日志和写 500MB 附件
    /// 在旧表里长得一模一样，所以这一列必须是被强制的枚举，不是注释。
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum HostResourceKind {
        /// 系统资源：`{app_data}` 下的配置 / 日志 / 会话库 / 缓存、宿主 OS 探测、
        /// 桌面能力、临时目录。丢了可以重建，不属于任何用户。
        System,
        /// 用户文件：用户数据卷（`{app_data}/users/{key}/home` 及其中的 `.pointer`）、工作区、
        /// 用户技能 / 插件目录（`~/.pointer/skills`、`~/.pointer/plugins`），以及宿主
        /// 文件选择器 / CLI 给出的路径。写错会丢用户数据，所以每条都要写清迁移路径。
        UserVolume,
    }

    // 表里每行都写全路径太长，把两个变体提进来；`kind` 列仍然是被强制的枚举。
    use HostResourceKind::{System, UserVolume};

    /// 豁免表的一行：`(模块路径, 资源类型, 具名资源, 理由, 迁移说明, 登记处数)`。
    ///
    /// - **模块路径**：以 `/` 结尾按**目录前缀**匹配，否则按文件精确匹配。
    /// - **资源类型**：见 [`HostResourceKind`]；`UserVolume` 条目的迁移说明不许为空。
    /// - **具名资源**：必须写出**具体路径形态**（如 `users/{key}/home/.pointer/attachments/{conv}`），
    ///   不许写「媒体库」「应用数据」这类笼统说法——笼统说法正是上一版漏掉用户卷落盘的原因。
    ///   不是文件系统的资源（桌面能力、进程环境）要写明是哪个 API。
    /// - **理由**：这一层为什么需要宿主，不要写「历史原因」。
    /// - **迁移说明**：只对 `UserVolume` 必填——「为什么现在还在宿主、改成走 env 要动什么」。
    /// - **登记处数**：这个模块里**当前**的宿主直连处数。守卫逐模块比对：多一处（新泄漏）
    ///   或少一处（迁移走没改清单）都会失败。所以豁免表冻结的是**存量清单**，不是许可——
    ///   在豁免文件里再加一行 `fs::write` 一样过不了。
    ///
    /// 混合资源的模块（`storage.rs` 同时推 `{app_data}` 与每用户标记）按**主导资源**记一种
    /// 类型，并在资源列写明另一类。哪天用户文件那半变成主导，就要改类型，
    /// [`user_volume_host_access_count`] 的冻结数会跟着变。
    ///
    /// 不在表里的文件必须走 `host::` 具名资源，或持有 `Arc<dyn Environment>` / `&SessionCtx`。
    type HostAccessExemption = (
        &'static str,
        HostResourceKind,
        &'static str,
        &'static str,
        &'static str,
        usize,
    );

    const HOST_ACCESS_EXEMPTIONS: &[HostAccessExemption] = &[
        ("agents/computer/", System, "`{app_data}/computer-captures/locate`、`POINTER_LOCATE_DEBUG_DIR`、宿主桌面（screencapture / CGEvent / osascript）", "屏幕采集、合成输入与 osascript 都是宿主桌面能力，不进会话环境", "", 4),
        ("agents/prompt_profile.rs", System, "`POINTER_SYSTEM_PROMPT_FILE` 指定的绝对路径", "提示词覆盖文件由进程环境变量给出，属于启动配置而不是会话内文件", "", 1),
        ("client_env.rs", System, "宿主 OS（`sw_vers` / `/etc/os-release`）", "描述的是宿主，不是会话", "", 4),
        ("console_session.rs", UserVolume, "运维 / CLI 指定的任意绝对目录（控制台 cwd）", "**保留项**：控制台会话的目录由运维在宿主 CLI / 控制台上指定，是宿主上的任意绝对目录；会话环境只看得见该用户的 `home` / `data`，答不了「宿主上这个目录在哪」——而且它不属于任何用户卷", "保留项：目录来自宿主 UI / CLI 参数，不是用户文件；要迁得先让控制台会话只接受会话内路径（产品口径变更）", 3),
        ("connectors/", System, "`{app_data}/connectors-marketplace/connectors`（org 桶软链目标）、`{app_data}/system-connectors` 与安装源目录（exe 旁 / deb share / 环境变量指定）", "双桶（`{home}/.pointer/connectors/{user,org}`）与状态目录全部走调用方传入的 `&dyn Environment`；共享市场包目录与宿主文件选择器给出的本地导入源统一走 `registry::marketplace_io()`（唯一一处 `host_env()`，见 `HOST_ENV_CALLERS`）。新增 15 处 `std::fs`：系统连接器安装源发现与同步到 `{app_data}/system-connectors`（`sync_system_connector_dirs` / `copy_dir_contents` / `push_unique_source_dir`）——源是进程安装目录与系统共享目录，目标是应用数据共享缓存，均不在任何用户卷内", "", 15),
        ("conversation_snapshot.rs", System, "`{app_data}/token_usage_archives/{conversation_id}_{agent_instance_id}.zip`", "会话快照归档落在应用数据", "", 1),
        ("conversation_store/db.rs", System, "`{app_data}/conversations` 目录", "会话库文件目录", "", 1),
        ("conversation_store/migrate.rs", System, "`{app_data}/conversations/*.json`（+ `.bak` / `.deprecated`）", "旧版 JSON 会话库迁移", "", 11),
        ("dotenv.rs", System, "进程 cwd / 可执行文件旁的 `.env`", "`.env` 查找走进程 cwd / 可执行文件旁；`read_env_file` 在没有会话环境时按宿主读（3F-2）", "", 6),
        ("i18n/mod.rs", System, "宿主界面语言（`defaults read`）", "读宿主语言", "", 1),
        ("license/fingerprint.rs", System, "`/sys/class/dmi/id/product_uuid`、`dmidecode`、`powershell`", "取机器指纹", "", 3),
        ("llm_prompt_dump.rs", System, "`{app_data}/logs/llm_prompts/{conversation_id}`", "提示词调试转储目录", "", 2),
        ("logging.rs", System, "`{app_data}/logs`", "日志目录创建", "", 1),
        ("login_hooks.rs", UserVolume, "`{app_data}/users/**`（服务端插件目录越界校验 + 用户树 mtime / 权限位）", "**保留项**：登录钩子由宿主进程在登录时执行，注入的就是宿主路径；服务端插件目录的越界校验与用户树 mtime / 权限位读取都发生在会话建立之前", "保留项：钩子跑在宿主进程里，此时没有会话环境可取；要迁得先把钩子挪进会话生命周期（产品口径变更）", 11),
        ("marketplace_avatar.rs", System, "`{app_data}/connectors-marketplace/avatars`、`{app_data}/org-skills/avatars`、`{app_data}/org-plugins/avatars` 等共享头像缓存", "企业下发 / 市场资源头像的公共下载缓存：应用数据目录下的共享缓存，所有用户共用，不在任何用户卷内；路径由调用方按资源类型传入", "", 9),
        ("media/exec.rs", System, "`host::temp` 下的暂存文件", "local 档位把附件暂存成临时文件再读回（remote 分支已走 env）", "", 4),
        ("media/ffmpeg.rs", System, "`host::install` 旁 / PATH 上的 ffmpeg", "仅 local 档位走宿主 which；headless 已走 env.exec", "", 5),
        ("platform/app_access/", System, "宿主桌面（`mdfind` / `open` / `wmctrl` / 开始菜单 / `~/Applications` / `~/.local/share/applications`）", "定位并启动宿主桌面应用", "", 54),
        ("platform_auth.rs", System, "`host::temp` 下的历史归档 zip + `open` / `xdg-open` / `rundll32`", "历史归档 zip 读入上传；打开浏览器走宿主命令", "", 4),
        ("plugins/mod.rs", System, "`{app_data}/server-plugins`", "服务端作用域插件目录扫描（该目录不在任何用户挂载点内）", "", 3),
        ("provider.rs", System, "`POINTER_DUMP_STREAM_BODY` 指定的转储文件", "请求体转储（默认关闭）", "", 1),
        ("scoped_env_slot.rs", System, "子进程环境变量（无路径）", "宏展开里给子进程设置环境变量，不碰文件系统", "", 1),
        ("secret_store.rs", UserVolume, "`{app_data}/users/{key}/home/.pointer/{STORE_FILE}`", "**保留项**：密钥库在用户 Home 的 `.pointer` 状态目录，但容器里的 agent 不需要读它——挂进会话环境等于把密钥库暴露给容器，是扩大攻击面而不是收口；写入方是宿主进程", "保留项：迁到 `env.home_root()` 的前提是 `Environment` 的可见范围不含 `.pointer/{STORE_FILE}`；这层隔离补上之前不动", 4),
        ("server_config.rs", System, "`POINTER_SERVER_CONFIG` → 可执行文件旁 → cwd → `{app_data}/pointer-server.toml`", "服务器配置文件读写", "", 7),
        ("server_workspace.rs", System, "`{app_data}/{login_user}`", "服务端作用域工作区，不属于用户卷", "", 3),
        ("session_sandbox.rs", System, "`{app_data}/session-sandboxes`", "沙箱根目录", "", 5),
        ("shell_env.rs", System, "`/etc/shells` + `which`", "探测宿主 shell", "", 3),
        ("skills/org_sync.rs", System, "`{app_data}/org-skills`、`{app_data}/org-plugins`、`{app_data}/user-skills-dist`（共享下发缓存）", "企业包缓存在应用数据目录，所有用户共用，不在任何用户卷内；模块内已无 `std::fs` 直连（处数 0），只剩 `cache_io()` 这一处 `host_env()`，见 `HOST_ENV_CALLERS`。用户树（`{home}/.pointer/skills|plugins/...`）的读写全部走调用方传入的 `&dyn Environment`", "", 0),
        ("skills/shared_link.rs", UserVolume, "`~/.pointer/skills` 下的共享桶链接（Unix 符号链接 / Windows 目录联接 junction）", "**保留项**：共享桶的链接探测与创建；`Environment` 还没有 symlink / read_link / symlink_metadata API（`metadata` / `canonicalize` 会跟出链接，`is_symlink` 恒 false）；Windows junction 还要走 `CreateFileW` + `FSCTL_SET_REPARSE_POINT`，摘链接只能 `RemoveDirectoryW`（`remove_dir_all` 会顺着 junction 删掉共享树的真实内容）。建目录 / 改名 / 递归删除已走 `process_io()`", "保留项：补 symlink / reparse point API 后再迁剩下的 7 处（新增 `ensure_shared_bucket_link_keep_valid`：已有可用链接不重指，local 档位的桶归桌面壳启动管；判「目标还在」走 `Environment::metadata`，不新增宿主调用）；补之前只能用宿主调用", 7),
        ("storage.rs", System, "`{app_data}`（+ 每用户标记 `{app_data}/users/{key}/home/.pointer/legacy_settings_migration.done`、旧版 `~/.pointer`）", "应用数据目录的推导与创建——`host::app_data()` 的实现来源；每用户旧数据迁移标记也落在这里", "2026-12 新增 3 处：share 所有权迁移需要原样读盘（`read_share_settings_file`）、判断共享层是否建立（`share_settings_seeded`）与独立的迁移标记 `{app_data}/share_settings.ownership`——三者都是 `{app_data}` 级资源，与既有 57 处同一实现层；随后平台副本清理再 +2：独立标记 `{app_data}/settings.platform-copies` 与用户设置备份（复用同一套 `backup_settings_file`/`prune_settings_backups`）", 62),
        ("storage_migration.rs", UserVolume, "`{app_data}/users/{key}/home|data`（源是旧 `{app_data}`）", "**保留项**：一次性布局迁移，跑在部署期（应用启动），那时还没有任何会话；迁移的对象本身就是用户卷", "保留项：没有会话就没有 env；要迁得先给部署期一个显式的 `Bootstrap` 环境（设计 §11.4）", 12),
        ("task_board/persistence/sqlite.rs", System, "`{app_data}/task_boards`", "任务看板库目录", "", 1),
        ("token_usage_store.rs", System, "`{app_data}/token_usage.db`、`{app_data}/token_usage_archives`", "用量统计库", "", 6),
        ("tools/file/path.rs", UserVolume, "`~`（宿主主目录兜底）、宿主主目录、`{config}`、`{cache}`、`~/Desktop|Documents|Downloads`", "**保留项**：`~` 与六个宿主标准目录是**宿主概念**——用户的真实主目录 / 桌面 / 文档 / 下载，只有宿主知道它们在哪；工作区相对路径与工作区根的规范化已经全部问 `ctx.io()`（`env_canonicalize` / `env_exists` / `env_is_dir`）", "要迁的话得先让 `Environment` 能回答「宿主标准目录在哪」（`dirs::*` 只能留在 `host::`），或者干脆不再把宿主标准目录列进可写根；工作区相对路径不再走宿主", 8),
        ("tools/terminal_askpass.rs", System, "`std::process::Command`（管道分支注入 askpass 环境变量）", "只剩这一处：socket / helper 都走 `Environment`（`scratch_dir` 落点、`process_io` 回收），不再按宿主 `temp_dir()` 写脚本", "只剩 `try_setup_ssh_askpass` 的 `&mut Command` 形参；命令本身由 `env.spawn` / `pty_open` 拉起", 1),
        ("unix_locale.rs", System, "宿主区域设置（`locale` / `defaults`）", "探测宿主区域设置", "", 2),
        ("user_data_paths.rs", UserVolume, "`{app_data}/users/{key}/home`（数据根是其中的 `.pointer`：`workspaces` / `attachments/{conv}` / `memories` …）", "**保留项**：用户卷路径的**定义处**——`users_root()` / `home` / `data` 的推导、建目录与跨用户拷贝是挂载表的输入，`env.home_root()` / `data_root()` 也由它给；消费方一律从环境取根，定义本身留在这里", "保留项：定义处不迁；迁的是消费方——本轮媒体尾巴（`media/*`、`webhook_attachment`、`media_generation/save`）与 `user_tree` 已全部改走环境（40）；main 的 `install_sources` 要区分「env 配了但目录不存在」（配错，WARN）与「一个都没找到」（正常，降级），目录存在与否只有宿主知道，再 +1 = 41；共享桶链接的摘除已交给 `skills/shared_link::remove_bucket_link`（junction 感知），本文件不再按平台分支；local 档位共用宿主目录（`host_layout` 读 `host_home_dir` / `app_data_dir`）与 `known_users` 补 local 操作者，再 +2 = 43；宿主布局复用启动建好的三桶时用 `symlink_metadata` 判「已存在」（断链也算，避免重指），再 +2 = 45；工作区路径的档位校验（`validate_workspace_for_tier`）必须 `canonicalize` 才能拦下 `..` 逃逸与指向范围外的软链——路径是 `home_root` 拼出来的（宿主档位是宿主家目录、容器档位是 `/home/pointer`），真实落点只有宿主知道，再 +2 = 47；默认工作区 `{home}/.pointer/workspaces/default` 必须由建布局时**真的建出来**（`default_workspace_host_path` 只做路径推导），再 +1 = 48；2026-12 布局初始化日志改动把 4 处 create_dir_all 收敛到 create_dir_all_tracked（symlink_metadata + create_dir_all），并新增 1 处 data 布局存在性检查，净 -2 = 46", 46),
        ("workspace_service.rs", UserVolume, "宿主主目录下的工作区根（本地档位的目录选择器：列目录 / 建目录 / 选择校验）", "**保留项**：本地档位的目录选择器浏览的就是宿主文件系统（用户主目录、任意项目目录），会话环境只看得见该用户的 `home` / `data`，答不了「宿主上有哪些目录」；沙箱档位已全程走 `env`。这一层也不许构造整机环境（`session_layers_do_not_open_the_host_environment` 守着），所以本地分支的宿主访问只能留在这里并写明理由", "本地档位要改成 env 回答，前提是选择器只列会话环境可见的根（产品口径变更）；可选根已改走具名资源 `storage::host_home_dir()`（`dirs::home_dir()` 不再出现在本文件），宿主直连 7 → 6", 6),
    ];

    /// 递归收集 `src/` 里的宿主直连，跳过环境实现、具名资源定义与测试代码。
    fn scan_bypass(
        dir: &Path,
        root: &Path,
        patterns: &[regex::Regex],
        out: &mut Vec<(String, usize)>,
    ) {
        let rel_dir = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        // `env/` 是 Environment 的实现，`host/` 是具名资源的定义：它们就是宿主边界本身。
        if rel_dir == "env" || rel_dir == "host" {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan_bypass(&path, root, patterns, out);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            // 整文件只在 `#[cfg(test)]` 下编译的模块（`#[cfg(test)] mod x;`）：测试代码
            // 直接用宿主临时目录，不进会话环境。
            if is_test_only_module(&rel, root) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            // 只看非测试代码：屏蔽 `#[cfg(test)]` 门控的条目（属性行 + 条目本体）。
            let lines: Vec<&str> = text.lines().collect();
            let structural = structural_lines(&text);
            let masked = cfg_test_mask(&lines, &structural);
            for (idx, line_text) in lines.iter().enumerate() {
                if masked[idx] {
                    continue;
                }
                // 注释里提到 API 名字不算违规
                if line_text.trim_start().starts_with("//") {
                    continue;
                }
                if patterns.iter().any(|p| p.is_match(line_text)) {
                    out.push((rel.clone(), idx + 1));
                }
            }
        }
    }

    /// 标出属于 `#[cfg(test)]` 门控条目的行（属性行 + 条目本体）。
    ///
    /// 不能简单按第一个 `#[cfg(test)]` 截断：`#[cfg(test)] use std::io::Write;`
    /// 常出现在文件开头，按它截断会让守卫对文件后半段永久失明
    /// （`plugins/mcp.rs` 的 1762 行里只会扫到前 20 行）。而 `#[cfg(test)]` 门控的
    /// 函数体是测试夹具，也不能算泄漏。所以按**条目**屏蔽，而不是按位置截断。
    fn cfg_test_mask(lines: &[&str], structural: &[String]) -> Vec<bool> {
        let mut masked = vec![false; lines.len()];
        let mut i = 0;
        while i < lines.len() {
            if !is_cfg_test_attr(lines[i].trim()) {
                i += 1;
                continue;
            }
            let start = i;
            // 跳过属性（含内层 `#![…]`）/ 注释 / 空行，找到条目头。
            let mut j = i + 1;
            while j < lines.len() {
                let t = lines[j].trim();
                if t.is_empty()
                    || t.starts_with("#[")
                    || t.starts_with("#![")
                    || t.starts_with("//")
                    || structural[j].trim().is_empty()
                {
                    j += 1;
                    continue;
                }
                break;
            }
            let mut end = j.min(lines.len().saturating_sub(1));
            if j < lines.len() {
                // `;` 结尾的声明到本行结束；带模块体的一路配到大括号闭合。
                let mut depth = 0i32;
                let mut opened = false;
                let mut k = j;
                loop {
                    let code = structural[k].trim();
                    depth += code.matches('{').count() as i32;
                    depth -= code.matches('}').count() as i32;
                    if code.contains('{') {
                        opened = true;
                    }
                    if opened {
                        if depth <= 0 {
                            break;
                        }
                    } else if code.ends_with(';') {
                        break;
                    }
                    if k + 1 >= lines.len() {
                        break;
                    }
                    k += 1;
                }
                end = k;
            }
            for flag in masked.iter_mut().take(end + 1).skip(start) {
                *flag = true;
            }
            i = end + 1;
        }
        masked
    }

    /// 抽出每个物理行的**结构字符**：字符串、字符字面量与注释都抹掉，只留大括号等。
    ///
    /// 必须**跨行**维持字符串状态：测试夹具里常见多行原始字符串
    /// `r#"{\n  "mcpServers": {\n … }\n}"#`，逐行独立解析会把里面的 `{` `}` 当成
    /// 结构字符，括号计数提前归零，屏蔽范围就断在半路（`plugins/importer.rs`
    /// 的 `mod tests` 会在第 914 行被误判结束）。
    fn structural_lines(text: &str) -> Vec<String> {
        // 0 = 代码，1 = 普通字符串，2 = 原始字符串（`raw_hashes` 个 `#`）。
        // 逐行处理但**状态跨行**：多行字符串里的大括号不能当结构字符。
        let mut state = 0u8;
        let mut raw_hashes = 0usize;
        let mut out: Vec<String> = Vec::new();
        for line in text.lines() {
            let cs: Vec<char> = line.chars().collect();
            let mut cur = String::new();
            let mut i = 0;
            while i < cs.len() {
                let c = cs[i];
                match state {
                    1 => {
                        if c == '\\' {
                            i += 2;
                            continue;
                        }
                        if c == '"' {
                            state = 0;
                        }
                        i += 1;
                        continue;
                    }
                    2 => {
                        if c == '"' {
                            let mut h = 0usize;
                            while h < raw_hashes && cs.get(i + 1 + h) == Some(&'#') {
                                h += 1;
                            }
                            if h == raw_hashes {
                                state = 0;
                                i += 1 + raw_hashes;
                                continue;
                            }
                        }
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
                if c == '/' && cs.get(i + 1) == Some(&'/') {
                    break;
                }
                // 原始字符串起始：`r"…"` / `r#"…"#` / `br#"…"#`
                let raw_at = if c == 'r' {
                    Some(i)
                } else if c == 'b' && cs.get(i + 1) == Some(&'r') {
                    Some(i + 1)
                } else {
                    None
                };
                if let Some(rpos) = raw_at {
                    let mut j = rpos + 1;
                    let mut hashes = 0usize;
                    while cs.get(j) == Some(&'#') {
                        hashes += 1;
                        j += 1;
                    }
                    if cs.get(j) == Some(&'"') {
                        state = 2;
                        raw_hashes = hashes;
                        i = j + 1;
                        continue;
                    }
                }
                if c == '"' {
                    state = 1;
                    i += 1;
                    continue;
                }
                // 字符字面量 `'{'` / `'\''`；生命周期 `'a` 不是字面量，原样保留。
                if c == '\'' {
                    if cs.get(i + 1) == Some(&'\\') {
                        let mut j = i + 2;
                        while j < cs.len() && cs[j] != '\'' {
                            j += 1;
                        }
                        if j < cs.len() {
                            i = j + 1;
                            continue;
                        }
                    } else if cs.get(i + 2) == Some(&'\'') {
                        i += 3;
                        continue;
                    }
                }
                cur.push(c);
                i += 1;
            }
            out.push(cur);
        }
        out
    }

    /// 属性行是不是「测试专用」：`#[cfg(test)]`、`#[cfg(all(test, unix))]` 等。
    ///
    /// 只认 `#[cfg(...)]` 里独立的 `test` 词元：`#[cfg(feature = "test-utils")]`
    /// 不是测试代码，`#[cfg(not(test))]` 恰恰相反。
    fn is_cfg_test_attr(trimmed: &str) -> bool {
        let Some(rest) = trimmed.strip_prefix("#[cfg(") else {
            return false;
        };
        let cs: Vec<char> = rest.chars().collect();
        let needle = ['t', 'e', 's', 't'];
        let mut i = 0;
        while i + needle.len() <= cs.len() {
            if cs[i..i + needle.len()] == needle {
                let before_ok = i == 0 || !is_ident_char(cs[i - 1]);
                let after_ok = cs
                    .get(i + needle.len())
                    .is_none_or(|c| !is_ident_char(*c));
                if before_ok && after_ok {
                    // 前面若是 `not` 词元，说明是「非测试」条件
                    let mut j = i;
                    while j > 0 && (cs[j - 1] == ' ' || cs[j - 1] == '(') {
                        j -= 1;
                    }
                    let mut k = j;
                    while k > 0 && is_ident_char(cs[k - 1]) {
                        k -= 1;
                    }
                    let prev: String = cs[k..j].iter().collect();
                    if prev != "not" {
                        return true;
                    }
                }
            }
            i += 1;
        }
        false
    }

    fn is_ident_char(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    /// 模块路径是否命中豁免条目：以 `/` 结尾按目录前缀，否则按文件精确匹配。
    fn module_matches(module: &str, rel: &str) -> bool {
        match module.strip_suffix('/') {
            Some(prefix) => rel
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/')),
            None => rel == module,
        }
    }

    /// 查豁免表：目录前缀（以 `/` 结尾）或文件精确匹配。
    fn exemption_for(rel: &str) -> Option<&'static HostAccessExemption> {
        HOST_ACCESS_EXEMPTIONS
            .iter()
            .find(|(module, ..)| module_matches(module, rel))
    }

    /// `rel` 这个文件是不是「只在 `#[cfg(test)]` 下编译」的模块。
    ///
    /// 判据是父模块文件里的声明（`#[cfg(test)] mod x;`）——文件自己的内容不可靠：
    /// `plugins/e2e_tests.rs` 通篇是测试代码，但文件里没有 `#[cfg(test)]` 字样。
    fn is_test_only_module(rel: &str, root: &Path) -> bool {
        let rel_path = Path::new(rel);
        let Some(stem) = rel_path.file_stem().and_then(|s| s.to_str()) else {
            return false;
        };
        // `lib.rs` / `mod.rs` 自己就是父模块文件，不是被声明的子模块。
        if stem == "lib" || stem == "mod" {
            return false;
        }
        let parent = rel_path.parent().unwrap_or(Path::new(""));
        let candidates: Vec<std::path::PathBuf> = if parent.as_os_str().is_empty() {
            vec![root.join("lib.rs")]
        } else {
            vec![
                root.join(parent).join("mod.rs"),
                root.join(parent).with_extension("rs"),
            ]
        };
        let declaration = format!("mod {stem};");
        for candidate in candidates {
            let Ok(text) = std::fs::read_to_string(&candidate) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                let trimmed = line.trim();
                let Some(head) = trimmed.strip_suffix(&declaration) else {
                    continue;
                };
                // 声明行必须是 `mod x;` / `pub mod x;` / `pub(crate) mod x;`
                if !(head.is_empty() || head.starts_with("pub")) {
                    continue;
                }
                let mut j = idx;
                while j > 0 {
                    let prev = lines[j - 1].trim();
                    if !prev.starts_with("#[") {
                        break;
                    }
                    if prev == "#[cfg(test)]" {
                        return true;
                    }
                    j -= 1;
                }
            }
        }
        false
    }

    /// 架构守卫：全 `src/` 不得绕过 `Environment` 直连宿主。
    ///
    /// 扫描范围是**整个 `src/`**，只有三类例外：
    /// - `env/`：`Environment` 的实现，宿主访问本来就写在这里；
    /// - `host/`：具名资源的定义，回答「宿主上的这类东西在哪」；
    /// - 测试代码：整文件 `#[cfg(test)]` 的模块，以及文件内第一个 `#[cfg(test)]`
    ///   之后的部分（测试直接在宿主临时目录里造夹具）。
    ///
    /// 存量泄漏（阶段 3 才迁）列在 [`HOST_ACCESS_EXEMPTIONS`]，每条都写明资源类型、
    /// 具名资源、理由、迁移说明与**登记处数**。逐模块比对处数：新增一处泄漏或迁走一处
    /// 没改清单，都会失败。
    #[test]
    fn tool_and_media_layers_do_not_bypass_environment() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let patterns: Vec<regex::Regex> = BYPASS_PATTERNS
            .iter()
            .map(|p| regex::Regex::new(p).expect("守卫正则必须可编译"))
            .collect();
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_bypass(&root, &root, &patterns, &mut hits);

        let mut by_file: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (rel, line) in hits {
            by_file.entry(rel).or_default().push(line);
        }

        let mut problems: Vec<String> = Vec::new();
        // 1) 没登记的模块：一处都不许有。
        for (rel, lines) in &by_file {
            if exemption_for(rel).is_none() {
                problems.push(format!(
                    "{rel} 有 {} 处宿主直连（行 {:?}）：请改走 host:: 具名资源或持有 Environment",
                    lines.len(),
                    lines
                ));
            }
        }
        // 2) 登记过的模块：处数必须与清单一致（多 = 新泄漏，少 = 迁移完没改清单）。
        for (module, kind, resource, _, _, expected) in HOST_ACCESS_EXEMPTIONS {
            let (actual, lines): (usize, Vec<usize>) = by_file
                .iter()
                .filter(|(rel, _)| module_matches(module, rel))
                .fold((0, Vec::new()), |(n, mut acc), (_, ls)| {
                    acc.extend(ls.iter().copied());
                    (n + ls.len(), acc)
                });
            if actual != *expected {
                problems.push(format!(
                    "{module}（{kind:?} · {resource}）：豁免表登记 {expected} 处，实际 {actual} 处（行 {lines:?}）"
                ));
            }
        }

        assert!(
            problems.is_empty(),
            "宿主访问门禁不通过：\n{}\n\n说明：新代码走 host:: 具名资源或 Environment；\
             存量泄漏改了处数就同步改 HOST_ACCESS_EXEMPTIONS 的处数列（每行最后一个数字）并说明原因。",
            problems.join("\n")
        );
    }

    /// 豁免表不许有失效条目：每个模块路径都必须真的存在。
    ///
    /// 迁移走之后忘删条目，守卫就会对那个文件永久失明。
    #[test]
    fn host_access_exemptions_point_at_existing_modules() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stale = Vec::new();
        for (module, ..) in HOST_ACCESS_EXEMPTIONS {
            if let Some(dir) = module.strip_suffix('/') {
                if !root.join(dir).is_dir() {
                    stale.push(format!("{module} 目录不存在"));
                }
                continue;
            }
            if !root.join(module).is_file() {
                stale.push(format!("{module} 文件不存在"));
            }
        }
        assert!(
            stale.is_empty(),
            "豁免表里有失效条目（文件已删或改名，请删掉对应行）：\n{}",
            stale.join("\n")
        );
    }

    /// 当前登记为 `UserVolume` 的模块数。
    ///
    /// 这个数字**故意写死在测试里**：再往用户数据卷上加一处宿主直连，必须同时改它，
    /// 于是「又多了一条用户文件访问留在宿主」这件事会在评审里出现一次显式决定，
    /// 而不是悄悄混进某次重构。
    fn user_volume_host_access_count() -> usize {
        HOST_ACCESS_EXEMPTIONS
            .iter()
            .filter(|(_, kind, ..)| *kind == HostResourceKind::UserVolume)
            .count()
    }

    /// 用户卷直连的**条目数**被冻结。
    ///
    /// 新增 / 迁移 / 改类型都会让这个断言变红——那是要你停下来看一眼，不是要你顺手
    /// 改数字。改之前先回答：这条访问为什么必须留在宿主？它写的是用户文件吗？
    #[test]
    fn user_volume_host_access_count_is_frozen() {
        // 阶段 3 步 5 上半：技能层 6 个模块迁移完成——`skills/mod.rs`、`skills/org_sync.rs`、
        // `skills/curator.rs`、`skills/external_probe.rs`、`skills/runtime_dirs.rs` 已归零删行，
        // 只留 `skills/shared_link.rs`（Environment 缺 symlink / read_link / symlink_metadata），
        // 41 → 36。
        //
        // 阶段 3 步 5 下半：媒体读路径 8 个模块迁完删行——`media/access.rs`、
        // `media/filename.rs`、`media/media_marker.rs`、`media/media_ref.rs`、
        // `media/public_download.rs`、`media/reply_attachments.rs`、`media/resolve.rs`、
        // `tools/media_understand.rs`（存在性 / 规范化 / 去重全部走 `Environment` 或
        // `env::session_io`），36 → 28。
        //
        // 阶段 3 步 5 收尾：插件层 5 个模块迁完删行——`plugins/importer.rs`（导入源按
        // `io_for_path` 选环境、目标走调用方的用户环境、zip 解包到目标插件根下的暂存目录）、
        // `plugins/hooks.rs`、`plugins/agents_md.rs`、`plugins/mcp.rs`、`plugins/registry.rs`
        // （授权状态文件走 `env.home_root()` + `Environment::write`），28 → 23。
        //
        // 阶段 3 步 6：工作区路径解析 9 个模块迁完删行——`worktree/git.rs`（路径判定与
        // 读写全部问绑定的环境，不再按档位分支）、`worktree/metadata.rs`（`pointer-thread.json`
        // 原子写改 `write_file` + `rename`）、`worktree/session.rs`（worktree 根在会话环境里建）、
        // `workspace_read.rs` / `workspace_resolve.rs` / `turn_file_baseline.rs`（规范化与
        // 存在性问 `Environment`）、`chat_service/app_state.rs`（文件写锁键按环境规范化，
        // 同一文件的 `data:...` 与 guest 绝对路径算出同一把锁）、`chat_service/session_inner.rs`、
        // `tools/terminal.rs`，23 → 14。
        // 留两条明确保留项：`tools/file/path.rs`（`~` 与宿主标准目录是宿主概念）13 → 8、
        // `workspace_service.rs`（本地档位目录选择器浏览宿主文件系统，且该模块不许构造整机环境）6。
        //
        // 阶段 3 步 7（收尾）：媒体尾巴与用户树迁完删行——`media/store.rs`（用户卷编码的
        // 读路径改成拿 `user_volume_env` 的 `home_root()` / `data_root()`，宿主口径的
        // `{app_data}` / 沙箱产物 / 选择器路径走 `process_io()`，`register_sandbox_output_file`
        // 改用 `reserve_attachment_file_in` + `write_file`）、`media/apply.rs`、`media/oss.rs`
        // （`run_blocking` + `process_io`）、`media_generation/save.rs`、`webhook_attachment.rs`、
        // `user_tree.rs`（边界校验的根与判定都问用户卷环境），14 → 8。
        // 剩下的 8 条全是**明确保留项**：用户卷定义处（`user_data_paths.rs`）、部署期迁移
        // （`storage_migration.rs`）、宿主进程 / 运维目录（`login_hooks.rs`、`console_session.rs`）、
        // 刻意不进容器的密钥库（`secret_store.rs`）、`Environment` 缺 symlink API
        // （`skills/shared_link.rs`）、宿主概念（`tools/file/path.rs`）、本地档位目录选择器
        // （`workspace_service.rs`）。目标不再是 0：这 8 条按理由长期留在宿主。
        assert_eq!(
            user_volume_host_access_count(),
            8,
            "用户卷（UserVolume）宿主直连的条目数变了：新增请先确认写的是用户文件，\
             并把迁移说明写进 HOST_ACCESS_EXEMPTIONS；迁移走请删行。"
        );
    }

    /// `UserVolume` 条目必须写清迁移路径：空字符串等于没说明。
    ///
    /// 上一版豁免表的问题不是「没写」，而是写了「媒体库落盘在应用数据目录」这种
    /// 与事实不符的笼统说法。所以这里强制：只要动用户文件，就必须写一句
    /// 「为什么现在还在宿主、改成走 env 要动什么」。
    #[test]
    fn user_volume_exemptions_explain_their_migration() {
        let missing: Vec<&str> = HOST_ACCESS_EXEMPTIONS
            .iter()
            .filter(|(_, kind, ..)| *kind == HostResourceKind::UserVolume)
            .filter(|(_, _, _, _, migration, _)| migration.trim().is_empty())
            .map(|(module, ..)| *module)
            .collect();
        assert!(
            missing.is_empty(),
            "这些模块动的是用户文件却没写迁移说明：{missing:?}"
        );
    }

    /// 守卫正则不许空转：真写盘调用必须被至少一条模式抓到。
    ///
    /// 上一版只匹配 `std::fs::` / `fs::read|write`，于是 `OpenOptions::create_new` +
    /// `write_all`、`File::create`、`std::io::copy`、`fs::rename`、`fs::remove_file`
    /// 全部漏网——「冻结处数」冻结的其实是 `use std::fs::{self, OpenOptions}` 那一行。
    /// 这个用例把每条写盘调用钉在正则上：谁把模式改窄，这里先红。
    #[test]
    fn bypass_patterns_catch_real_disk_writes() {
        let patterns: Vec<regex::Regex> = BYPASS_PATTERNS
            .iter()
            .map(|p| regex::Regex::new(p).expect("守卫正则必须可编译"))
            .collect();
        let samples = [
            "let mut f = OpenOptions::new().write(true).create_new(true).open(&p)?;",
            "let f = File::create(&path)?;",
            "let f = File::open(&path)?;",
            "let f = std::fs::File::create(&path)?;",
            "std::io::copy(&mut src, &mut dst)?;",
            "fs::create_dir_all(&dir)?;",
            "fs::rename(&tmp, &path)?;",
            "fs::remove_file(&path)?;",
            "fs::remove_dir_all(&dir)?;",
            "fs::read_to_string(&path)?;",
            "fs::copy(&src, &dst)?;",
            "fs::write(&path, bytes)?;",
            "std::fs::write(&path, bytes)?;",
            "let out = Command::new(\"open\").status()?;",
            "if path.exists() { }",
            "if !path.is_dir() { }",
            "let canon = path.canonicalize()?;",
            "let home = dirs::home_dir();",
            "let tmp = tempfile::tempdir()?;",
        ];
        let missed: Vec<&str> = samples
            .iter()
            .copied()
            .filter(|s| !patterns.iter().any(|p| p.is_match(s)))
            .collect();
        assert!(
            missed.is_empty(),
            "守卫正则抓不到这些宿主直连（别把模式改窄）：{missed:?}"
        );
    }

    /// `uses_host_filesystem()` 的调用点白名单：(模块路径, 为什么只能靠能力位分支)。
    ///
    /// 空表 = 现在 `env/` 外零调用，这是**目标状态**。理由：调用方不该问「是不是宿主」，
    /// 该调 IO 方法——文件 IO 一律走 `env.*`，Local 环境内部自己碰宿主，调用方无感。
    /// 确实只能靠能力位分支的（宿主 git、ripgrep 快路径、LSP）逐条登记并写明理由；
    /// 这条守卫的终态永远是空表。
    const USES_HOST_FILESYSTEM_CALLERS: &[(&str, &str)] = &[];

    /// `sandbox_tier_configured()` 的调用点白名单：(模块路径, 为什么必须问档位)。
    ///
    /// 共享技能桶的形态已改按**该用户**的档位判（[`super::skill_bucket_mode_for_user`]），
    /// 由调用方把形态传进 `ensure_user_layout`。别处再直接读部署级档位开关，就会长出
    /// 第二套「桶形态」判断，UI 与布局迟早对不上。
    const SANDBOX_TIER_CALLERS: &[(&str, &str)] = &[
        (
            "server_config.rs",
            "定义处：`sandbox_tier_configured` 本身（档位开关的唯一解析）",
        ),
        (
            "chat_service/session_inner.rs",
            "guest 工作区路径判定：问的是「这个部署是不是沙箱」，与技能桶形态无关",
        ),
    ];

    /// `EnvUse::Bootstrap` 的调用点白名单：(模块路径, 用途说明)。
    ///
    /// Bootstrap 只给「建环境流程」用——技能物化发生在环境建好之前，先有鸡后有蛋。
    /// 别处拿 Bootstrap 等于把宿主视图当后台任务环境用，卷不在宿主上时就是写到空处。
    const BOOTSTRAP_CALLERS: &[(&str, &str)] = &[
        (
            "env/session.rs",
            "`SessionEnv::open_local`：建环境第一步，物化企业包写用户树；此时还没有会话环境",
        ),
        (
            "chat_service/app_state.rs",
            "`settings_user_env`：设置页/启用动作在容器之前把企业包物化进该用户树",
        ),
        (
            "skills/org_sync.rs",
            "物化 / 反物化 / 按需安装的入口：只有 uid、没有现成会话环境，写的是容器要挂载的宿主用户树",
        ),
    ];

    /// `EnvUse::Volume` 的调用点白名单：(模块路径, 为什么必须在这里落盘)。
    ///
    /// `Volume` 拿到的是宿主上的用户两棵树，和 `Bootstrap` 实现相同，但理由不同：
    /// **必须在容器之前落盘**。新会话的第一条消息就带附件时容器还没建，文件必须先写进
    /// 用户卷（容器建好后 `/home/pointer` 就是这份卷的挂载源，数据根是其中的 `.pointer`）。登记在这里的每一处都要说清
    /// 「为什么不能等容器」；别处拿 Volume 等于绕开容器直接写宿主。
    const VOLUME_CALLERS: &[(&str, &str)] = &[
        (
            "media/store.rs",
            "上传附件 / 生成媒体 / 语音产物的落盘：新会话第一条消息带附件时容器还没建，文件必须先写进用户卷",
        ),
        (
            "media/scope.rs",
            "`MediaScope::write_env`：旧版 `save_attachment_*` 上传落盘入口，同样要在容器建好前把附件写进用户卷",
        ),
    ];

    /// `host_env()` 的调用点白名单：(模块路径, 理由, 登记处数)。
    ///
    /// `host_env()` 是 [`crate::env::LocalEnv::new`]——**整机直通**：路径表恒等，能读写
    /// 宿主任何位置。所以它不是「走环境」，是「换个写法继续直连」。用户文件一律走调用方
    /// 持有的 `&dyn Environment`（`home_root()` / `data_root()` + 该环境的 IO）。
    ///
    /// 只有碰**系统资源**的调用点能登记：`{app_data}` 下的配置 / 日志 / 缓存、宿主 OS
    /// 探测、桌面能力、进程自身上下文。理由必须写明「碰的是哪个路径形态」，写
    /// 「历史原因」不算。
    ///
    /// 模块路径相对 `crates/`（守卫扫整个 workspace）。处数冻结：多一处（新泄漏）或少
    /// 一处（迁移走没改清单）都会红——这样已经登记过的模块里再塞一处用户文件直连也拦得住。
    const HOST_ENV_CALLERS: &[(&str, &str, usize)] = &[
        (
            "pointer-core/src/host/mod.rs",
            "`ProcessCtx::new`：进程级上下文按宿主口径构造一次，给活得比回合久的子系统（`{app_data}` 日志 / 会话库 / 媒体库）",
            1,
        ),
        (
            "pointer-core/src/chat_service/app_state.rs",
            "插件导入源：宿主文件选择器给出的原文件（可能在用户主目录之外），会话环境只看得见该用户 home/data；导入目标仍走 `env`",
            1,
        ),
        (
            "pointer-core/src/connectors/registry.rs",
            "共享连接器市场包目录（`{app_data}/connectors-marketplace/connectors`，org 桶软链源）与宿主文件选择器给出的本地导入源：系统共享资源，不在任何用户卷内；`marketplace_io()` 是模块内唯一入口，双桶与状态目录全部走调用方传的 env",
            1,
        ),
        (
            "pointer-core/src/chat_service/session_inner.rs",
            "默认项目目录存在性：问的是用户数据卷的宿主背面（容器档位挂进 `/home/pointer/.pointer` 的是同一份目录），回合开始处还没有会话环境，不为此拉容器",
            1,
        ),
        (
            "pointer-core/src/media/media_marker.rs",
            "Local 档位 MEDIA 交付：`session_io` 判为 Host 时这条路径本来就是宿主路径，沙箱档位不会走到",
            1,
        ),
        (
            "pointer-core/src/media/store.rs",
            "`{app_data}/conversation_media` 旧附件的在线预览：`resolve_local_media_path` 解析出来的就是宿主应用数据",
            1,
        ),
        (
            "pointer-core/src/skills/external.rs",
            "`~/.pointer/skills` 与 `{app_data}/org-skills`：宿主侧技能库根，用户布局的软链目标",
            2,
        ),
        (
            "pointer-core/src/skills/org_sync.rs",
            "`{app_data}/org-skills`、`{app_data}/org-plugins`、`{app_data}/user-skills-dist`：共享下发缓存（`cache_io()` 是唯一入口）；用户树全部走调用方传的 env",
            1,
        ),
        (
            "pointer-core/src/worktree/session.rs",
            "local 档位的托管 worktree：`{app_data}/worktrees` 上的 git 由入口显式绑宿主环境",
            5,
        ),
        (
            "pointer-core/src/worktree/test_support.rs",
            "worktree 测试夹具：替真实入口显式绑宿主 git（`with_host_git`）",
            1,
        ),
        (
            "pointer-core/src/workspace_resolve.rs",
            "宿主技能目录 → guest 路径映射：realpath 要在宿主视图上做，会话环境看见的是 `/home/pointer/...`，答不了宿主技能目录",
            1,
        ),
        (
            "pointer-channels/src/media/audio_normalize.rs",
            "渠道入站媒体在宿主侧下载落盘（下载器在宿主侧），归一化显式按宿主环境做",
            1,
        ),
    ];

    /// 递归收集 `src/` 里出现某个符号的行，**只跳过 `env/`**。
    ///
    /// 与 [`scan_bypass`] 分开：那个还要跳 `host/` 与测试代码，这里要的是「除定义与
    /// `env/` 内部以外一处都不许有」，跳得越少越严。
    fn scan_symbol(dir: &Path, root: &Path, needle: &str, out: &mut Vec<(String, usize)>) {
        let rel_dir = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        if rel_dir == "env" {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan_symbol(&path, root, needle, out);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            for (idx, line_text) in text.lines().enumerate() {
                // 注释里提到 API 名字不算调用点。
                if line_text.trim_start().starts_with("//") {
                    continue;
                }
                if line_text.contains(needle) {
                    out.push((rel.clone(), idx + 1));
                }
            }
        }
    }

    /// 守卫不许空转：符号必须真的出现在 `env/` 的实现文件里。
    fn assert_symbol_exists_in_env(needle: &str, files: &[&str], min: usize) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let found = files
            .iter()
            .filter(|rel| {
                std::fs::read_to_string(root.join(rel))
                    .map(|text| text.contains(needle))
                    .unwrap_or(false)
            })
            .count();
        assert!(
            found >= min,
            "守卫扫的符号 `{needle}` 在 {files:?} 里只命中 {found} 个文件（期望 ≥{min}）：扫描器已失效"
        );
    }

    /// 能力位：只有 `LocalEnv` 声明「存储就是宿主文件系统」。
    ///
    /// `LocalEnv::for_user` 也是 Local 档位（只挂该用户两棵树），同样为 true——档位说
    /// 「有没有隔离」，能力位说「存储在哪」，两件事不能合成一个判断。子类不继承：
    /// 测试夹具与新增实现都取默认值 false。
    #[test]
    fn only_local_env_uses_host_filesystem() {
        let tmp = tempfile::tempdir().expect("temp");
        let host = crate::env::LocalEnv::new(tmp.path());
        assert!(host.uses_host_filesystem(), "整机 LocalEnv 的存储就是宿主");
        let user = crate::env::LocalEnv::for_user(tmp.path(), tmp.path(), tmp.path());
        assert!(
            user.uses_host_filesystem(),
            "用户 LocalEnv 仍在宿主上（只是范围由 path_map 收窄）"
        );
        assert!(
            !user.path_map().is_host_passthrough(),
            "用户视图不是整机直通"
        );

        let sandbox = crate::env::docker::DockerEnv::fake_for_tests("pointer-sbx-capability");
        assert!(
            !sandbox.uses_host_filesystem(),
            "沙箱档位的存储不在宿主（EnvdBackedEnv 取默认值 false）"
        );
        assert!(
            !test_denied_env().uses_host_filesystem(),
            "测试夹具保持默认值：能力位不继承"
        );
    }

    /// 共享技能桶形态按**该用户**的档位判：local → 软链，容器档位 → 挂载点。
    ///
    /// 这一位决定「桶里有没有某个包」怎么判：挂载点在宿主侧是空目录，只能问共享缓存。
    /// 解析失败（配置非法 / 不完整）时按软链兜底——软链在任何平台都能读，最坏是多一次
    /// 复制兜底。
    #[test]
    fn shared_skill_bucket_mode_follows_the_user_tier() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let prev_provider = std::env::var("POINTER_SERVER_ENVIRONMENT_PROVIDER").ok();
        let prev_url = std::env::var("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL").ok();

        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "local");
        assert_eq!(
            skill_bucket_mode_for_user("local-admin"),
            SkillBucketMode::Symlink,
            "local 档位：桶是指向共享树的软链"
        );

        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "headless");
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL", "http://127.0.0.1:1");
        assert_eq!(
            skill_bucket_mode_for_user("dingtalk:member-1"),
            SkillBucketMode::MountPoint,
            "容器档位：桶是容器挂载点，宿主侧看不见内容"
        );

        // 配置非法：解析失败 → 安全默认（软链）。
        std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "not-a-tier");
        assert_eq!(
            skill_bucket_mode_for_user("dingtalk:member-1"),
            SkillBucketMode::Symlink,
            "拿不到档位时按软链兜底"
        );

        match prev_provider {
            Some(v) => std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", v),
            None => std::env::remove_var("POINTER_SERVER_ENVIRONMENT_PROVIDER"),
        }
        match prev_url {
            Some(v) => std::env::set_var("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL", v),
            None => std::env::remove_var("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL"),
        }
    }

    /// 架构守卫：`uses_host_filesystem()` 的调用点必须在白名单里（现在为空）。
    ///
    /// 调用方不该问「是不是宿主」，该调 IO 方法；能力位只给接口表达不了的事用。
    #[test]
    fn uses_host_filesystem_call_sites_are_whitelisted() {
        const SYMBOL: &str = "uses_host_filesystem";
        assert_symbol_exists_in_env(SYMBOL, &["env/mod.rs", "env/local.rs"], 2);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_symbol(&root, &root, SYMBOL, &mut hits);

        let problems: Vec<String> = hits
            .iter()
            .filter(|(rel, _)| {
                !USES_HOST_FILESYSTEM_CALLERS
                    .iter()
                    .any(|(module, _)| module_matches(module, rel))
            })
            .map(|(rel, line)| {
                format!(
                    "{rel}:{line} 调了 {SYMBOL}()：调用方不该问「是不是宿主」，该调 IO 方法\
                     （read_file / write_file / create_dir_all / walk…）。确实只能靠能力位\
                     分支的，登记进 USES_HOST_FILESYSTEM_CALLERS 并写明理由"
                )
            })
            .collect();
        assert!(
            problems.is_empty(),
            "uses_host_filesystem 调用点门禁不通过：\n{}",
            problems.join("\n")
        );

        let missing: Vec<&str> = USES_HOST_FILESYSTEM_CALLERS
            .iter()
            .filter(|(_, reason)| reason.trim().is_empty())
            .map(|(module, _)| *module)
            .collect();
        assert!(
            missing.is_empty(),
            "这些白名单条目没写理由（白名单只收接口表达不了的场景）：{missing:?}"
        );
    }

    /// 架构守卫：`sandbox_tier_configured()` 的调用点必须在白名单里。
    ///
    /// 桶形态已改按**该用户**的档位判（[`skill_bucket_mode_for_user`]），`env/` 不再读
    /// 部署级档位开关。别处也不许直接问它——第二处判断就是第二套桶形态，布局与 UI
    /// 迟早对不上。
    #[test]
    fn sandbox_tier_call_sites_are_whitelisted() {
        const SYMBOL: &str = "sandbox_tier_configured";
        // 判据本体在 `server_config.rs`（守卫扫 `src/` 时跳过 `env/`，这里单独确认它没被搬走）。
        assert_symbol_exists_in_env(SYMBOL, &["server_config.rs"], 1);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_symbol(&root, &root, SYMBOL, &mut hits);

        let problems: Vec<String> = hits
            .iter()
            .filter(|(rel, _)| {
                !SANDBOX_TIER_CALLERS
                    .iter()
                    .any(|(module, _)| module_matches(module, rel))
            })
            .map(|(rel, line)| {
                format!(
                    "{rel}:{line} 读了档位开关：共享技能桶形态只由 \
                     `env::skill_bucket_mode_for_user()` 判一次，把形态传给 \
                     `ensure_user_layout`；别处再读档位，就是第二套桶形态"
                )
            })
            .collect();
        assert!(
            problems.is_empty(),
            "sandbox_tier_configured 调用点门禁不通过：\n{}",
            problems.join("\n")
        );

        let missing: Vec<&str> = SANDBOX_TIER_CALLERS
            .iter()
            .filter(|(_, reason)| reason.trim().is_empty())
            .map(|(module, _)| *module)
            .collect();
        assert!(missing.is_empty(), "白名单条目必须写理由：{missing:?}");
    }

    /// 架构守卫：`EnvUse::Bootstrap` 的调用点必须在白名单里（现在为空）。
    /// 后台任务用 `EnvUse::Background`（容器档位必须等容器）；Bootstrap 只给建环境期
    /// 的物化用，多一处就是把宿主视图当后台环境用。
    #[test]
    fn bootstrap_call_sites_are_whitelisted() {
        const SYMBOL: &str = "EnvUse::Bootstrap";
        assert_symbol_exists_in_env(SYMBOL, &["env/session_env.rs"], 1);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_symbol(&root, &root, SYMBOL, &mut hits);

        let problems: Vec<String> = hits
            .iter()
            .filter(|(rel, _)| {
                !BOOTSTRAP_CALLERS
                    .iter()
                    .any(|(module, _)| module_matches(module, rel))
            })
            .map(|(rel, line)| {
                format!(
                    "{rel}:{line} 用了 {SYMBOL}：Bootstrap 只给建环境期的物化用（技能物化发生在\
                     环境建好之前）。后台任务用 EnvUse::Background；确实属于建环境流程的，\
                     登记进 BOOTSTRAP_CALLERS 并写明用途"
                )
            })
            .collect();
        assert!(
            problems.is_empty(),
            "EnvUse::Bootstrap 调用点门禁不通过：\n{}",
            problems.join("\n")
        );
    }

    /// 架构守卫：`EnvUse::Volume` 的调用点必须在白名单里。
    ///
    /// `Volume` 与 `Bootstrap` 拿到的是同一个宿主视图，但理由不同：**必须在容器之前
    /// 落盘**（上传附件 / 生成媒体）。多一处就是把「容器还没建」当借口绕开容器写宿主。
    #[test]
    fn volume_call_sites_are_whitelisted() {
        const SYMBOL: &str = "EnvUse::Volume";
        assert_symbol_exists_in_env(SYMBOL, &["env/session_env.rs"], 1);

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_symbol(&root, &root, SYMBOL, &mut hits);

        let problems: Vec<String> = hits
            .iter()
            .filter(|(rel, _)| {
                !VOLUME_CALLERS
                    .iter()
                    .any(|(module, _)| module_matches(module, rel))
            })
            .map(|(rel, line)| {
                format!(
                    "{rel}:{line} 用了 {SYMBOL}：Volume 只给「必须在容器之前落盘」的存储操作用\
                     （上传附件、生成媒体）。后台任务用 EnvUse::Background；确实属于落盘的，\
                     登记进 VOLUME_CALLERS 并写明为什么不能等容器"
                )
            })
            .collect();
        assert!(
            problems.is_empty(),
            "EnvUse::Volume 调用点门禁不通过：\n{}",
            problems.join("\n")
        );

        let missing: Vec<&str> = VOLUME_CALLERS
            .iter()
            .filter(|(_, reason)| reason.trim().is_empty())
            .map(|(module, _)| *module)
            .collect();
        assert!(
            missing.is_empty(),
            "这些 Volume 白名单条目没写「为什么不能等容器」：{missing:?}"
        );
    }

    /// 递归收集 `crates/` 里出现某个符号的行（**生产代码**）。
    ///
    /// 与 [`scan_symbol`] 的区别：根是整个 workspace 的 `crates/`（`host_env()` 不只
    /// pointer-core 在用），跳的是 `env/` 实现与**测试代码**——集成测试（`crates/*/tests`）、
    /// examples、`#[cfg(test)]` 门控的条目都在宿主临时目录里造夹具，本来就要整机视图。
    /// 守卫的对象是生产代码：那里的 `host_env()` 才是「用户文件直连」的入口。
    fn scan_crates_symbol(
        dir: &Path,
        crates_root: &Path,
        needle: &str,
        out: &mut Vec<(String, usize)>,
    ) {
        let rel_dir = dir
            .strip_prefix(crates_root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        // `env/` 是 `Environment` 的实现与 `host_env()` 的定义处：它就是宿主边界本身。
        if rel_dir == "pointer-core/src/env" {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                // 构建产物 / 第三方源码 / 测试夹具目录不是生产代码。
                if matches!(
                    name.as_str(),
                    "target" | "vendor" | "node_modules" | "tmp" | "dist"
                ) {
                    continue;
                }
                scan_crates_symbol(&path, crates_root, needle, out);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(crates_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            // `crates/<crate>/tests/**` 与 `crates/<crate>/examples/**` 都是测试代码。
            let mut parts = rel.split('/');
            let _crate = parts.next();
            if matches!(parts.next(), Some("tests" | "examples")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            let structural = structural_lines(&text);
            let masked = cfg_test_mask(&lines, &structural);
            for (idx, line_text) in lines.iter().enumerate() {
                if masked[idx] {
                    continue;
                }
                // 注释里提到 API 名字不算调用点。
                if line_text.trim_start().starts_with("//") {
                    continue;
                }
                // `host_env()` 只认函数调用：`scope.host_env()` 是 `MediaScope` 的
                // 方法（按 owner 构造用户卷环境），不是整机直通的 `crate::env::host_env()`。
                let hit = line_text.match_indices(needle).any(|(pos, _)| {
                    let prev = line_text[..pos].chars().next_back();
                    let is_method_or_ident = match prev {
                        Some('.') | Some('_') => true,
                        Some(c) => c.is_alphanumeric(),
                        None => false,
                    };
                    !is_method_or_ident
                });
                if hit {
                    out.push((rel.clone(), idx + 1));
                }
            }
        }
    }

    /// 架构守卫：`host_env()` 的调用点必须在白名单里，且处数与登记一致。
    ///
    /// `host_env()` 是整机直通：能读写宿主任何位置。它只允许出现在**碰系统资源**的
    /// 地方（`{app_data}` 下的缓存 / 日志、宿主 OS 探测、桌面能力）。用户文件必须走
    /// 调用方持有的 `&dyn Environment`——否则「改成走环境」只是换了个写法继续直连，
    /// 作用域反而从用户布局放大到整机。
    ///
    /// 三条断言：
    /// 1. 符号真的在实现里（扫描器不空转）；
    /// 2. 每个生产调用点都在 [`HOST_ENV_CALLERS`] 里，且处数与登记一致；
    /// 3. 表里每条都真的命中（迁移走没删行 = 守卫对那个文件失明）。
    #[test]
    fn host_env_call_sites_are_whitelisted() {
        const SYMBOL: &str = "host_env()";
        assert_symbol_exists_in_env(SYMBOL, &["env/mod.rs"], 1);

        let crates_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates 目录")
            .to_path_buf();
        assert!(
            crates_root.join("pointer-core").is_dir(),
            "crates 根不对：{}",
            crates_root.display()
        );
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_crates_symbol(&crates_root, &crates_root, SYMBOL, &mut hits);

        let mut by_module: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (rel, line) in hits {
            by_module.entry(rel).or_default().push(line);
        }

        let mut problems: Vec<String> = Vec::new();
        for (rel, lines) in &by_module {
            match HOST_ENV_CALLERS
                .iter()
                .find(|(module, _, _)| module_matches(module, rel))
            {
                None => problems.push(format!(
                    "{rel}:{lines:?} 调了 {SYMBOL}（整机直通）：用户文件走调用方持有的 \
                     &dyn Environment；只碰系统资源的，登记进 HOST_ENV_CALLERS 并写明是哪个路径形态"
                )),
                Some((module, reason, expected)) => {
                    if reason.trim().is_empty() {
                        problems.push(format!("{module} 的白名单条目没写理由"));
                    }
                    if lines.len() != *expected {
                        problems.push(format!(
                            "{module}：登记 {expected} 处，实际 {} 处（行 {lines:?}）",
                            lines.len()
                        ));
                    }
                }
            }
        }
        for (module, _, expected) in HOST_ENV_CALLERS {
            let actual: usize = by_module
                .iter()
                .filter(|(rel, _)| module_matches(module, rel))
                .map(|(_, lines)| lines.len())
                .sum();
            if actual != *expected {
                problems.push(format!(
                    "{module}：白名单登记 {expected} 处，实际 {actual} 处（条目失效或处数变了）"
                ));
            }
        }
        assert!(
            problems.is_empty(),
            "host_env() 调用点门禁不通过：\n{}\n\n说明：host_env() 是整机直通，只给系统资源用；\
             用户文件一律走 &dyn Environment。新登记要写清碰的是哪个路径形态。",
            problems.join("\n")
        );
    }

    /// 长生命周期子系统不得自己查会话环境（设计稿 4.5 / 阶段 2）。
    ///
    /// `conversation_store`、`task_board`、`logging` 与媒体库活得比任何回合都久：
    /// 它们要的是**宿主**上的固定位置（`host::app_data()` 这类具名资源），不是
    /// 「本回合是哪个用户的哪个沙箱」。一旦它们开始读线程上的会话绑定，回合外调用
    /// （启动迁移、后台保洁、删会话）就会读到 `None` 或读到别人的环境——正是设计稿
    /// §1.2 的机理 1。
    ///
    /// 阶段 2 审计结论：前三个子系统一处都没有（`ConversationStore::open(path)`、
    /// `TaskBoardSqlite::open(path)`、`init_runtime_logging(log_dir)` 都是路径入参，
    /// 由调用方给）；`media/store.rs` 的 5 处是**按会话**算路径（`model_visible_path` /
    /// `session_display_path` / 预览守卫），阶段 3E 已改成显式参数（环境由调用方给，
    /// 或按路径里自带的会话 id 显式查），因此这里全部冻结为 0：新增一处隐式查询就红。
    #[test]
    fn long_lived_subsystems_do_not_look_up_the_session_env() {
        const SUBSYSTEMS: &[&str] = &[
            "conversation_store/",
            "logging.rs",
            "media/store.rs",
            "task_board/",
        ];
        // (模块路径, 冻结处数, 为什么还不能删)
        //
        // 阶段 3E：`media/store.rs` 的 5 处 per-call 会话作用域已改成显式参数
        // （`model_visible_path_in` / `session_display_path_in` / 预览函数收 `Option<&dyn Environment>`），
        // 冻结数归零——回退一处就红。
        const FROZEN: &[(&str, usize, &str)] = &[];
        // 只认「隐式查环境」：线程局部绑定，以及按当前绑定的兜底。按 `conversation_id`
        // 的显式查询（`env_for_conversation`）不在内——那是调用方给了身份。
        const PATTERNS: &[&str] = &[r"\bcurrent_env\(\)", r"\bcurrent_session\(\)"];

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let patterns: Vec<regex::Regex> = PATTERNS
            .iter()
            .map(|p| regex::Regex::new(p).expect("守卫正则必须可编译"))
            .collect();
        let mut hits: Vec<(String, usize)> = Vec::new();
        scan_bypass(&root, &root, &patterns, &mut hits);

        let mut by_module: std::collections::BTreeMap<&str, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (rel, line) in hits {
            if let Some(module) = SUBSYSTEMS.iter().find(|m| module_matches(m, &rel)) {
                by_module.entry(*module).or_default().push(line);
            }
        }

        let mut problems: Vec<String> = Vec::new();
        for module in SUBSYSTEMS {
            let lines = by_module.get(module).cloned().unwrap_or_default();
            let frozen = FROZEN.iter().find(|(path, ..)| path == module);
            let expected = frozen.map_or(0, |(_, count, _)| *count);
            if lines.len() != expected {
                let why = frozen.map_or(
                    "长生命周期子系统必须由构造入参拿到宿主资源，不许查回合绑定",
                    |(_, _, why)| *why,
                );
                problems.push(format!(
                    "{module}：期望 {expected} 处，实际 {} 处（行 {lines:?}）——{why}",
                    lines.len()
                ));
            }
        }

        assert!(
            problems.is_empty(),
            "长生命周期子系统查了会话环境：\n{}\n\n说明：这些子系统活得比回合久，环境必须\
             构造时注入（或由调用方给路径）；新增查询等于把回合外的空档重新引进来。",
            problems.join("\n")
        );

        // 宿主资源只有一个来源：这四个子系统的应用数据根一律走 `host::app_data()`。
        // 直连 `storage::app_data_dir()` 会让「宿主资源入口」分裂成两条——阶段 2 已把
        // 它们全部换掉，这里冻结为 0：回退一处就红。
        let app_data_direct = [regex::Regex::new(r"\bapp_data_dir\b").expect("守卫正则必须可编译")];
        let mut app_data_hits: Vec<(String, usize)> = Vec::new();
        scan_bypass(&root, &root, &app_data_direct, &mut app_data_hits);
        let direct: Vec<String> = app_data_hits
            .iter()
            .filter(|(rel, _)| SUBSYSTEMS.iter().any(|m| module_matches(m, rel)))
            .map(|(rel, line)| format!("{rel}:{line}"))
            .collect();
        assert!(
            direct.is_empty(),
            "长生命周期子系统直连了 `storage::app_data_dir`：\n{}\n\n说明：宿主资源只有\
             一个来源——应用数据根请走 `host::app_data()`。",
            direct.join("\n")
        );
    }

    /// 递归收集「生产代码里出现 `symbol`」的位置（文件 + 行号）。
    ///
    /// `target` 可以是文件也可以是目录；只扫 `.rs`。生产代码 = 第一个**行首**
    /// `#[cfg(test)]` 之前的部分（`#[allow(dead_code)] // 仅 #[cfg(test)] 引用`
    /// 这类注释不算模块边界），注释行本身跳过。
    fn scan_symbol_hits(target: &Path, root: &Path, symbol: &str, out: &mut Vec<(String, usize)>) {
        if target.is_dir() {
            let Ok(entries) = std::fs::read_dir(target) else {
                return;
            };
            for entry in entries.flatten() {
                scan_symbol_hits(&entry.path(), root, symbol, out);
            }
            return;
        }
        if target.extension().and_then(|e| e.to_str()) != Some("rs") {
            return;
        }
        let Ok(text) = std::fs::read_to_string(target) else {
            return;
        };
        let rel = target
            .strip_prefix(root)
            .unwrap_or(target)
            .to_string_lossy()
            .replace('\\', "/");
        // 生产代码：第一个行首 `#[cfg(test)]` 之前。
        let mut prod_end = text.len();
        let mut offset = 0usize;
        for line in text.split_inclusive('\n') {
            if line.trim_start().starts_with("#[cfg(test)]") {
                prod_end = offset;
                break;
            }
            offset += line.len();
        }
        for (idx, line) in text[..prod_end].lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if line.contains(symbol) {
                out.push((rel.clone(), idx + 1));
            }
        }
    }

    /// 架构守卫：`effective_env` / `DeniedEnv` / `denied_placeholder` / `is_denied` 已经不存在。
    ///
    /// 前三个符号曾经实现「按部署档位兜底」：本线程没绑定时给出一个与会话无关的
    /// 环境（沙箱部署下是 `DeniedEnv`，把漏绑定伪装成「沙箱里没这个路径」；local
    /// 部署下是一个与当前会话无关的 `LocalEnv`，命令可能跑到宿主上）。
    /// `Environment::is_denied` 是配套的「这份环境是不是未绑定占位」探针，生产实现
    /// 已经没有「未绑定占位」这一档，探针本身也就没有意义了。
    ///
    /// 现在没有会话环境的入口一律显式失败（[`require_session`] /
    /// `session_ctx::ctx_for_entry` / `Option<&dyn Environment>`），环境只能由调用方
    /// 给。所以守卫的目标从「别调用」变成「**这个符号不存在**」：全仓生产代码
    /// （含集成测试）出现这些名字就红。注释行不算——历史说明留在这里无害。
    ///
    /// 扫描范围是 `crates/`、`server/`、`src-tauri/` 全量：这些符号原本散落在工具层、
    /// 媒体管线、通道出站与 UI 入口，只扫某几层会留下回潮的口子。
    /// `scan_symbol_hits` 只看第一个行首 `#[cfg(test)]` 之前的部分，所以本测试自己的
    /// 字符串字面量与单测夹具不会被算成命中。
    #[test]
    fn removed_env_fallback_symbols_stay_gone() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut hits: Vec<(String, usize)> = Vec::new();
        for symbol in [
            "effective_env",
            "DeniedEnv",
            "denied_placeholder",
            "is_denied",
        ] {
            for target in ["crates", "server", "src-tauri"] {
                scan_symbol_hits(&repo.join(target), &repo, symbol, &mut hits);
            }
        }

        assert!(
            hits.is_empty(),
            "这些符号已经删除（没有会话环境时入口显式失败，不再有部署档位兜底）：\n{}\n\n\
             说明：需要环境就从调用方拿（`&SessionCtx` / `&Arc<dyn Environment>` /\n\
             `env::require_session()`）；确实要宿主能力就显式写 `host_env()` 并说明理由。",
            hits.iter()
                .map(|(file, line)| format!("{file}:{line}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    /// 会话层不得再构造整机环境。这些目录里的 `std::fs` 只留在白名单上，
    /// 理由必须写明「不进入会话环境」。
    #[test]
    fn session_layers_do_not_open_the_host_environment() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let fs_allowed: &[(&str, &str)] = &[
            (
                "agents/computer/locate/engine.rs",
                "定位调试写系统目录，不进入会话环境",
            ),
            (
                "agents/computer/vision/screen.rs",
                "桌面截屏是宿主能力，不进入会话环境",
            ),
            (
                "agents/computer/host_coupling_guard.rs",
                "只读本仓库源码做架构扫描，不进入会话环境",
            ),
            (
                "agents/prompt_profile.rs",
                "进程启动时读提示词文件，不进入会话环境",
            ),
        ];
        let fs_patterns = [
            "std::fs::",
            "tokio::fs::",
            "fs::read",
            "fs::write",
            "fs::metadata",
            "fs::read_dir",
            "Command::new",
            "std::process::Command",
        ];
        let host_patterns = ["host_env(", "host_env_at(", "LocalEnv::new("];
        // 「确实要按宿主执行」的位置：每条都要写理由，并且必须仍然存在。
        //
        // `worktree/session.rs` 是本地档位的入口：它在调用 worktree 管理器的
        // 地方显式 `with_git_env(host_env(), …)`。git 助手本身不再构造任何环境
        // （`worktree/git.rs` 只解析绑定，没有绑定时报错），所以白名单收窄到入口。
        let host_allowed: &[(&str, &str)] =
            &[("worktree/session.rs", "本地档位入口显式绑定宿主 git，无隐式回落")];
        let mut fs_hits: Vec<String> = Vec::new();
        let mut host_hits: Vec<String> = Vec::new();
        let mut seen_fs: Vec<String> = Vec::new();
        let mut seen_host: Vec<String> = Vec::new();
        for target in [
            "agents",
            "plugins",
            "worktree",
            "memory",
            "workspace_service.rs",
            "workspace_read.rs",
            "console_session.rs",
        ] {
            scan_session_layer(
                &root.join(target),
                &root,
                &mut fs_hits,
                &mut host_hits,
                &fs_patterns,
                &host_patterns,
                &mut seen_fs,
                &mut seen_host,
            );
        }
        let mut violations = Vec::new();
        for hit in &host_hits {
            let file = hit.split(':').next().unwrap_or(hit);
            if host_allowed.iter().any(|(allowed, _)| *allowed == file) {
                continue;
            }
            violations.push(format!("{hit} 构造了整机环境"));
        }
        for hit in &fs_hits {
            let file = hit.split(':').next().unwrap_or(hit);
            if fs_allowed.iter().any(|(allowed, _)| *allowed == file) {
                continue;
            }
            violations.push(format!(
                "{hit} 绕过 Environment（改走会话环境，或在白名单登记并写「不进入会话环境」）"
            ));
        }
        let mut stale = Vec::new();
        for (file, _) in fs_allowed {
            if !seen_fs.iter().any(|seen| seen == file) {
                stale.push(*file);
            }
        }
        for (file, _) in host_allowed {
            if !seen_host.iter().any(|seen| seen == file) {
                stale.push(*file);
            }
        }
        violations.sort();
        violations.dedup();
        assert!(
            violations.is_empty() && stale.is_empty(),
            "会话层不得打开整机环境\n违规：\n{}\n白名单里已不存在（请删除该条）：{:?}",
            violations.join("\n"),
            stale
        );
    }

    fn scan_session_layer(
        target: &Path,
        root: &Path,
        fs_hits: &mut Vec<String>,
        host_hits: &mut Vec<String>,
        fs_patterns: &[&str],
        host_patterns: &[&str],
        seen_fs: &mut Vec<String>,
        seen_host: &mut Vec<String>,
    ) {
        if target.is_dir() {
            let Ok(entries) = std::fs::read_dir(target) else {
                return;
            };
            for entry in entries.flatten() {
                scan_session_layer(
                    &entry.path(),
                    root,
                    fs_hits,
                    host_hits,
                    fs_patterns,
                    host_patterns,
                    seen_fs,
                    seen_host,
                );
            }
            return;
        }
        if target.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            return;
        }
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == "e2e_tests.rs" || name == "test_support.rs" {
            return;
        }
        let Ok(text) = std::fs::read_to_string(target) else {
            return;
        };
        let rel = target
            .strip_prefix(root)
            .unwrap_or(target)
            .to_string_lossy()
            .replace('\\', "/");
        let prod = match text.find("#[cfg(test)]") {
            Some(index) => &text[..index],
            None => &text[..],
        };
        for (idx, line) in prod.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if fs_patterns.iter().any(|pat| line.contains(pat)) {
                fs_hits.push(format!("{rel}:{}", idx + 1));
                if !seen_fs.iter().any(|seen| seen == &rel) {
                    seen_fs.push(rel.clone());
                }
            }
            if host_patterns.iter().any(|pat| line.contains(pat)) {
                host_hits.push(format!("{rel}:{} 含宿主环境构造", idx + 1));
                if !seen_host.iter().any(|seen| seen == &rel) {
                    seen_host.push(rel.clone());
                }
            }
        }
    }
}
