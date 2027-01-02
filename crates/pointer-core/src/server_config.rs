//! pointer-server runtime configuration loaded from a file before other startup logic.
//!
//! Search order (first existing file wins):
//! 1. `POINTER_SERVER_CONFIG` — explicit path
//! 2. `{exe_dir}/pointer-server.toml` or `{exe_dir}/pointer-server.env`
//! 3. `{cwd}/pointer-server.toml` or `{cwd}/pointer-server.env`
//!
//! Existing OS environment variables always override file values.

use crate::auth_provider::{AuthProviderConfig, AuthProviderRegistry};
use crate::dotenv::parse_dotenv_bytes;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Default, Deserialize)]
struct DeploymentSection {
    /// `platform` (default) or `standalone`.
    #[serde(default)]
    mode: String,
}

#[derive(Debug, Default, Deserialize)]
struct AuthLocalSection {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password_hmac: String,
    #[serde(default)]
    hmac_secret: String,
    /// Deprecated: ignored when present (use username + password_hmac).
    #[serde(default)]
    admin_token: String,
}

#[derive(Debug, Default, Deserialize)]
struct LicenseSection {
    #[serde(default)]
    key: String,
    #[serde(default)]
    license_file: String,
}

#[derive(Debug, Default, Deserialize)]
struct UsageSection {
    /// When false, token usage is recorded locally but not reported to the platform API.
    #[serde(default)]
    report_enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ServerSection {
    #[serde(default)]
    addr: String,
    #[serde(default)]
    static_dir: String,
    /// Bundled skills source directory (maps to `POINTER_SERVER_SKILLS_DIR`).
    /// Zip: `skills` beside the binary; deb: `/usr/share/pointer-server/skills`.
    #[serde(default)]
    skills_dir: String,
    /// Optional override for `POINTER_APP_DATA_DIR`. When empty, pointer-core uses
    /// the same default as the desktop client (`{data_dir}/PointerApp` or `PointerAppDev`).
    #[serde(default)]
    app_data_dir: String,
    /// Public base URL (no trailing slash) used to build OAuth `redirect_uri`
    /// for the server-side PKCE login flow. Maps to env `POINTER_SERVER_PUBLIC_URL`.
    /// Example: `https://pointer.example.com`. When empty, the server falls back
    /// to `http://{host}:{port}` derived from `POINTER_SERVER_ADDR`, including
    /// loopback binds (so local development works without configuration). Set
    /// explicitly for production behind a public domain or reverse proxy.
    #[serde(default)]
    public_url: String,
    /// Browser tab title for the served Web UI (`<title>` in `index.html`).
    /// Maps to `POINTER_SERVER_PAGE_TITLE`. Empty → default `Pointer · AI 工作台`.
    #[serde(default)]
    page_title: String,
    /// Default composer input placeholder (when logged in and API key present).
    /// Maps to `POINTER_SERVER_COMPOSER_PLACEHOLDER`. Empty → `告诉我你想做什么`.
    #[serde(default)]
    composer_placeholder: String,
    /// Whether the Web composer `+` button opens the add menu (skills / experts /
    /// connectors). Maps to `POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED`. Default true.
    /// When false, `+` directly opens the attachment picker.
    #[serde(default)]
    composer_add_menu_enabled: Option<bool>,
    /// Empty-conversation welcome tip title (Web UI). Maps to
    /// `POINTER_SERVER_WELCOME_TIP_TITLE`. Empty → no tip banner.
    #[serde(default)]
    welcome_tip_title: String,
    /// Empty-conversation welcome tip body. Maps to
    /// `POINTER_SERVER_WELCOME_TIP_BODY`. Shown only when title and/or body set.
    #[serde(default)]
    welcome_tip_body: String,
    /// Turn elapsed chip prefix while the turn is active (Web UI).
    /// Maps to `POINTER_SERVER_TURN_ELAPSED_ACTIVE`. Empty → product default `工作`.
    #[serde(default)]
    turn_elapsed_active: String,
    /// Turn elapsed chip prefix after the turn finishes.
    /// Maps to `POINTER_SERVER_TURN_ELAPSED_DONE`. Empty → product default `工作`.
    #[serde(default)]
    turn_elapsed_done: String,
    /// Sidebar / top-bar product name (Web UI). Maps to `POINTER_SERVER_BRAND_NAME`.
    /// Empty → `Pointer`.
    #[serde(default)]
    brand_name: String,
    /// Brand icon for top-left and bottom-left (same logo). Maps to
    /// `POINTER_SERVER_BRAND_ICON`. Empty → `/app-icon.png`.
    #[serde(default)]
    brand_icon: String,
    /// Platform user ids allowed to log in (maps to `POINTER_SERVER_ALLOWED_USER_IDS`).
    #[serde(default)]
    allowed_user_ids: Vec<String>,
    /// When true, startup fails if `allowed_user_ids` is empty
    /// (`POINTER_SERVER_REQUIRE_ALLOWED_USERS`).
    #[serde(default)]
    require_allowed_users: bool,
    /// SSE initial padding comment (flush proxy buffers before first event).
    /// Maps to `POINTER_SERVER_SSE_PADDING_ENABLED`. Default false (disabled).
    #[serde(default)]
    sse_padding_enabled: Option<bool>,
    /// SSE padding comment size in bytes. Maps to `POINTER_SERVER_SSE_PADDING_BYTES`.
    /// Default 10_240 (10 KB). Ignored when padding is disabled or zero.
    #[serde(default)]
    sse_padding_bytes: Option<usize>,
    /// Periodic SSE padding comment size in bytes (after real events).
    /// Maps to `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES`.
    /// Unset → reuse `sse_padding_bytes`.
    #[serde(default)]
    sse_padding_periodic_bytes: Option<usize>,
    /// Periodic SSE padding interval in milliseconds. Maps to
    /// `POINTER_SERVER_SSE_PADDING_INTERVAL_MS`. Default 3000; 0 disables
    /// periodic padding (initial padding still applies).
    #[serde(default)]
    sse_padding_interval_ms: Option<u64>,
    /// When true, Agent `terminal` rejects `command` / `stdin` containing the
    /// literal `SESSION_USER_ID` (blocks common env overrides). Desktop client
    /// ignores this — server-only. Maps to
    /// `POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL`. Default false.
    #[serde(default)]
    forbid_session_user_id_in_terminal: Option<bool>,
    /// When true, register the `trigger_plugin_hooks` tool and inject its
    /// prompt. Default false (the tool is hidden from the model). Maps to
    /// `POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED`.
    #[serde(default)]
    trigger_plugin_hooks_enabled: Option<bool>,
    /// Browser CORS origins. Empty (default) disables the CORS layer
    /// (same-origin only). `["*"]` mirrors any request Origin and allows
    /// credentials. Other values are an exact-match allowlist.
    /// Maps to `POINTER_SERVER_CORS_ORIGINS` (comma-separated).
    #[serde(default)]
    cors_origins: Vec<String>,
    /// 异步工作线程数（tokio worker）。默认 16，**固定值**——不随 CPU 核数变化，
    /// 免得 2 核机器上只有 2 个 worker、16 核机器上行为又不同。
    /// 0 / 缺省 / 非法值都落回默认值。**没有**对应的环境变量：
    /// 线程池规模是部署形态的一部分，只认配置文件。
    #[serde(default)]
    workers: Option<usize>,
    /// `spawn_blocking` 阻塞线程池上限。默认 64。
    /// 同步文件 IO / sqlite / 子进程一律走这个池，池满时新任务排队，
    /// **不会**占住 async worker。同上：只认配置文件，无环境变量。
    #[serde(default)]
    blocking_threads: Option<usize>,
    /// 普通请求超时（秒）。默认 30。SSE / WebSocket / 流式下载端点不受此限
    /// （见 `server` 的路由装配：这些路由注册在超时层之外）。
    /// 同上：只认配置文件，无环境变量。
    #[serde(default)]
    request_timeout_secs: Option<u64>,
    /// 桌面 WebSocket 保活间隔（秒）。默认 20；**0 = 关闭保活**（连同空闲判死一起关，
    /// 退回纯转发）。保活是防反代 `proxy_read_timeout` 掐断静默长连接用的。
    #[serde(default)]
    desktop_ws_keepalive_secs: Option<u64>,
    /// 桌面 WebSocket 空闲判死（秒）。默认 60；0 / 缺省都落回默认值
    /// （要关就关保活，别把判死设成 0）。
    #[serde(default)]
    desktop_ws_idle_close_secs: Option<u64>,
    /// 用户容器空闲多少秒后 `docker stop`（**不删**，保留容器层，下次秒级恢复）。
    /// 默认 900（15 分钟）；0 / 缺省都落回默认值——0 秒等于把所有容器立刻停掉。
    /// 只认配置文件，无环境变量。
    #[serde(default)]
    sandbox_idle_stop_secs: Option<u64>,
    /// 兜底强制 stop：容器空闲超过这条线就**无条件** `docker stop`，压过「接管页
    /// pin / 有回合在跑 / 终端开着」三条保留规则（这三条都可能僵死，见
    /// `sweep_idle_docker` 的注释）。默认 86400（24 小时）；
    /// **0 = 关闭这条兜底**（行为回到三条规则）。只认配置文件，无环境变量。
    #[serde(default)]
    sandbox_force_stop_secs: Option<u64>,
    /// 磁盘高压线（已用百分比）。默认 90。只有连续采样都超这条线才删容器。
    /// 0 / 超过 100 视为写错，落回默认值。
    #[serde(default)]
    sandbox_disk_high_water_percent: Option<u8>,
    /// 连续多少次采样超过高压线才触发容器清理。默认 3；0 落回默认值
    /// （0 次等于「只要超了就删」，磁盘抖动会误删用户容器）。
    #[serde(default)]
    sandbox_disk_high_water_samples: Option<u32>,
    /// 磁盘清理目标（已用百分比）：超高压线触发清理后，删到这条线以下才停手。
    /// 默认 70；1..=100，缺省 / 越界回落 70；配成 ≥ 高压线也回落 70 并告警一次
    /// （目标不低于触发线 = 永远删不到目标，清理会每轮把容器删光）。
    #[serde(default)]
    sandbox_disk_reclaim_target_percent: Option<u8>,
}

#[derive(Debug, Default, Deserialize)]
struct PointerSection {
    /// 控制面地址。平台登录的授权页 / 换码端点都从它派生。
    #[serde(default)]
    api_base: String,
    // 曾经的 `oauth_client_secret`（控制面共享密钥）已随 `cloud_agent_auth` 模块
    // 一起删除（35a090c5）：平台登录走 PKCE 公共客户端，不需要共享密钥。
    // 老配置文件里若还留着这个键，serde 会忽略——本结构体没有 deny_unknown_fields。
}

/// Optional webhook ingress configuration. Maps to env
/// `POINTER_WEBHOOK_BEARER_TOKEN`. When unset, the generic webhook endpoint
/// (`POST /api/webhooks/:src`) rejects all requests with 401.
#[derive(Debug, Default, Deserialize)]
struct WebhooksSection {
    /// Shared bearer token expected in `Authorization: Bearer <token>`.
    #[serde(default)]
    bearer_token: String,
}

/// `[[llm_providers]]`：standalone 实例级模型服务商配置。
///
/// 复用平台下发模板结构（`PlatformProviderTemplate`），额外带 `api_key`；
/// 启动时加载到 platform 层，普通用户只读使用。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConfiguredLlmProvider {
    #[serde(default, rename = "apiKey", alias = "api_key")]
    pub api_key: String,
    /// Hermes 风格自由扩展字段（发请求时展平到 chat/completions 根级）。
    /// 示例：`extra_body = { repetition_penalty = 1.1, top_p = 0.8 }`
    #[serde(default)]
    pub extra_body: Option<serde_json::Value>,
    /// 按模型覆盖的扩展字段（写入 `modelConfigs[model].extraBody`）。
    /// 示例：
    /// ```toml
    /// [llm_providers.model_extra_body."Qwen3.6-27B-AWQ-INT4"]
    /// top_p = 0.9
    /// ```
    #[serde(default)]
    pub model_extra_body: HashMap<String, serde_json::Value>,
    #[serde(flatten)]
    pub template: crate::platform_auth::PlatformProviderTemplate,
}

#[derive(Debug, Default, Deserialize)]
struct ServerConfigToml {
    #[serde(default)]
    deployment: DeploymentSection,
    #[serde(default)]
    server: ServerSection,
    #[serde(default)]
    auth: AuthToml,
    /// `[environment]`：执行环境档位 + 账号级覆盖（设计文档 §3.4）。
    #[serde(default)]
    environment: EnvironmentSection,
    #[serde(default)]
    license: LicenseSection,
    #[serde(default)]
    usage: UsageSection,
    #[serde(default, alias = "openpointer")]
    pointer: PointerSection,
    #[serde(default)]
    webhooks: WebhooksSection,
    /// 任意环境变量注入（仅当该 env 未设置时生效，OS 环境优先）。
    /// 可用于配置 OTLP 导出，例如：
    /// ```toml
    /// [env]
    /// OTEL_EXPORTER_OTLP_ENDPOINT = "http://localhost:4318"
    /// OTEL_SERVICE_NAME = "pointer-server"
    /// ```
    #[serde(default)]
    env: HashMap<String, String>,
    /// P2b 全局 MCP（非插件）：`[[mcp_servers.server]]`，结构复用插件 manifest。
    #[serde(default)]
    mcp_servers: crate::plugins::manifest::McpServersDecl,
    /// 服务端作用域插件：`[plugins]`。
    #[serde(default)]
    plugins: PluginsSection,
    /// standalone 实例级模型服务商：`[[llm_providers]]`。
    #[serde(default)]
    llm_providers: Vec<ConfiguredLlmProvider>,
}

/// `[plugins]`：服务端作用域插件（运维投放，只读，不参与用户级扫描）。
#[derive(Debug, Default, Deserialize)]
struct PluginsSection {
    /// 服务端作用域插件根目录。必须是**绝对路径**，且不能落在
    /// `{app_data}/users/**` 里（启动时校验，见 `crate::login_hooks`）。
    #[serde(default)]
    server_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AuthToml {
    #[serde(default)]
    local: AuthLocalSection,
    /// admin 账号名单（`session_user_id`）。命中者默认走 `local`（设计文档 §3.4）。
    #[serde(default)]
    admins: Option<Vec<String>>,
    /// 登录入口限流：`[auth.rate_limit]`。缺省 = 默认开启、保守阈值。
    #[serde(default)]
    rate_limit: crate::auth_rate_limit::RateLimitConfig,
    /// 第三方登录 provider：`[auth.providers.<id>]`。
    /// 结构（四个可配置维度）见 `crate::auth_provider::config`；只解析不映射 env，
    /// 由 [`auth_provider_registry`] 校验并构造 driver。
    #[serde(default)]
    providers: BTreeMap<String, AuthProviderConfig>,
}

/// `[environment]`：执行环境档位（设计文档 §3.4）。
///
/// `deny_unknown_fields`：写了不存在的键就**启动报错**。以前静默忽略，
/// 拼错的键（`provder` / `bakend`）看起来生效其实没生效，是最难查的一类故障。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EnvironmentSection {
    /// `local` | `headless` | `desktop`。缺省按 `[deployment] mode` 派生。
    #[serde(default)]
    provider: Option<String>,
    /// 全局默认后端：`host` | `envd` | `docker`。**不作用于 `local` 档位**。
    #[serde(default)]
    backend: Option<String>,
    /// 按档位覆盖后端：`[environment.backends] headless = "docker"`。
    #[serde(default)]
    backends: BTreeMap<String, String>,
    /// `provider = "headless"` 时必填的沙箱控制面地址。
    #[serde(default)]
    sandbox_url: Option<String>,
    /// e2b-local 的卷宿主目录（`docker.volume_host_path`）。有值走 `volumeMounts`。
    #[serde(default)]
    volume_host_path: Option<String>,
    /// 沙箱模板镜像（e2b-local 的 `templateID`，Cube 的镜像名）。缺省 `debian:bookworm-slim`。
    #[serde(default)]
    template: Option<String>,
    /// 命中 `[auth] admins` 名单时给什么档位：`local`（缺省）| `inherit`。
    #[serde(default)]
    admin_tier: Option<String>,
    /// 每沙箱 CPU 核数（`0` / 不填 = 不映射，走默认值）。整数或小数都接受。
    #[serde(default)]
    cpus: Option<f64>,
    /// 每沙箱内存 MB。
    #[serde(default)]
    memory_mb: Option<u32>,
    /// 每沙箱磁盘 MB（仅 Linux + overlay2/xfs 生效）。
    #[serde(default)]
    disk_mb: Option<u32>,
    /// 桌面能力。**不配 = 由档位推导**（`desktop` 有、`headless` 无）；配了就覆盖，
    /// 与档位矛盾时只 WARN。仅作用于 `envd` 后端——`docker` 的能力位只读档位。
    #[serde(default)]
    desktop: Option<bool>,
    /// 账号级覆盖：`admin = "local"`、`alice = "headless"`。
    #[serde(default)]
    accounts: HashMap<String, String>
}

/// P2b：全局 MCP server 声明 + 配置文件所在目录（相对 command 的解析基准）。
static PARSED_MCP: OnceLock<Option<(crate::plugins::manifest::McpServersDecl, PathBuf)>> =
    OnceLock::new();

/// `[[llm_providers]]`：standalone 实例级模型服务商（含明文 api_key，绝不写日志）。
static PARSED_LLM_PROVIDERS: OnceLock<Vec<ConfiguredLlmProvider>> = OnceLock::new();

/// `[plugins] server_dir`：服务端作用域插件根（绝对路径）。缺省 `None`。
static PARSED_PLUGINS_SERVER_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// `[auth.providers.<id>]`（结构化配置，不走 env 映射）。
static PARSED_AUTH_PROVIDERS: OnceLock<BTreeMap<String, AuthProviderConfig>> = OnceLock::new();
static PARSED_AUTH_RATE_LIMIT: OnceLock<crate::auth_rate_limit::RateLimitConfig> = OnceLock::new();

/// Result of loading server config from disk.
#[derive(Debug, Clone)]
pub struct ServerConfigLoadResult {
    pub path: PathBuf,
    pub applied: Vec<(String, String)>,
    pub skipped_env: Vec<String>,
}

/// 异步工作线程数默认值。**固定值**，不随 CPU 核数变化。
pub const DEFAULT_WORKERS: usize = 16;

/// `spawn_blocking` 阻塞线程池默认上限。
pub const DEFAULT_BLOCKING_THREADS: usize = 64;

/// 普通请求超时默认值（秒）。
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// `[server]` 段的运行时参数：线程池规模 + 请求超时。
///
/// 这三项决定「async 路径能不能被同步代码占死」，因此不提供环境变量覆盖——
/// 只认配置文件，避免线上出现「同一个 toml、不同 shell 环境、行为不同」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeTuning {
    pub workers: usize,
    pub blocking_threads: usize,
    pub request_timeout_secs: u64,
}

impl Default for RuntimeTuning {
    fn default() -> Self {
        Self {
            workers: DEFAULT_WORKERS,
            blocking_threads: DEFAULT_BLOCKING_THREADS,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
        }
    }
}

impl RuntimeTuning {
    /// 从 `[server]` 段取值：缺省 / 0 / 非法值都落回默认值。
    ///
    /// 0 必须回落：`worker_threads(0)` / `max_blocking_threads(0)` 会让 tokio
    /// 直接 panic，配置文件写错不该变成启动崩溃。
    fn from_server_section(server: &ServerSection) -> Self {
        let pick = |value: Option<usize>, fallback: usize| {
            value.filter(|n| *n > 0).unwrap_or(fallback)
        };
        Self {
            workers: pick(server.workers, DEFAULT_WORKERS),
            blocking_threads: pick(server.blocking_threads, DEFAULT_BLOCKING_THREADS),
            request_timeout_secs: server
                .request_timeout_secs
                .filter(|secs| *secs > 0)
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS),
        }
    }
}

static RUNTIME_TUNING: OnceLock<RuntimeTuning> = OnceLock::new();

/// 桌面 WebSocket 保活间隔默认值（秒）。
pub const DEFAULT_DESKTOP_WS_KEEPALIVE_SECS: u64 = 20;

/// 桌面 WebSocket 空闲判死默认值（秒）：这么久没收到任何帧就关闭。
pub const DEFAULT_DESKTOP_WS_IDLE_CLOSE_SECS: u64 = 60;

/// `[server]` 段的桌面通道参数：WS 保活 / 空闲判死。
///
/// 两项都是「长连接活不活」的时间常量，与 [`RuntimeTuning`] 同一个来源
/// （只认配置文件，无环境变量），所以放在同一处解析。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopTuning {
    /// 每多少秒向浏览器发一次 `Ping`。**0 = 关闭保活**（同时关闭空闲判死）。
    pub ws_keepalive_secs: u64,
    /// 多少秒收不到任何帧就判定对端已消失并关闭连接。
    pub ws_idle_close_secs: u64,
}

impl Default for DesktopTuning {
    fn default() -> Self {
        Self {
            ws_keepalive_secs: DEFAULT_DESKTOP_WS_KEEPALIVE_SECS,
            ws_idle_close_secs: DEFAULT_DESKTOP_WS_IDLE_CLOSE_SECS,
        }
    }
}

impl DesktopTuning {
    /// 从 `[server]` 段取值。
    ///
    /// `desktop_ws_keepalive_secs = 0` 是**有效值**（关闭保活），所以只有它不做 0 回落；
    /// 空闲判死的 0 是写错（0 秒判死 = 连上就断），落回默认值。
    fn from_server_section(server: &ServerSection) -> Self {
        let defaults = Self::default();
        let pick = |value: Option<u64>, fallback: u64| {
            value.filter(|secs| *secs > 0).unwrap_or(fallback)
        };
        let ws_keepalive_secs = server
            .desktop_ws_keepalive_secs
            .unwrap_or(defaults.ws_keepalive_secs);
        let mut ws_idle_close_secs = pick(
            server.desktop_ws_idle_close_secs,
            defaults.ws_idle_close_secs,
        );
        // 判死窗口必须大于一个保活周期：相等时第一次 Ping 和判死同时到点，
        // 还没等回 Pong 连接就被关了。写成 ≤ 时直接拉到两个周期。
        if ws_keepalive_secs > 0 && ws_idle_close_secs <= ws_keepalive_secs {
            ws_idle_close_secs = ws_keepalive_secs.saturating_mul(2);
        }
        Self {
            ws_keepalive_secs,
            ws_idle_close_secs,
        }
    }
}

static DESKTOP_TUNING: OnceLock<DesktopTuning> = OnceLock::new();

/// 用户容器空闲多少秒后 `docker stop`（默认 15 分钟）。
pub const DEFAULT_SANDBOX_IDLE_STOP_SECS: u64 = 900;

/// 兜底强制 stop 的门槛（默认 24 小时）。
///
/// 三条保留规则（接管页 pin / 有回合在跑 / 终端开着）各自都可能永久命中：
/// pin 只在前端显式 `active=false` 或桌面 WS 断开时清，WS 从没连上就永久残留；
/// 终端没有空闲过期，只有显式 close；回合卡死时 `TurnGuard` 一直活着。
/// 任一条僵死 → 容器永远不停，所以需要一个「无条件」的上限。
pub const DEFAULT_SANDBOX_FORCE_STOP_SECS: u64 = 86400;

/// 磁盘高压线默认值（已用百分比）：容器层只在这条线以上才删。
pub const DEFAULT_SANDBOX_DISK_HIGH_WATER_PERCENT: u8 = 90;

/// 连续多少次采样超高压线才触发清理（避免磁盘抖动误删用户容器）。
pub const DEFAULT_SANDBOX_DISK_HIGH_WATER_SAMPLES: u32 = 3;

/// 磁盘清理目标默认值（已用百分比）：清理一旦触发，删到这条线以下才停手。
///
/// 与高压线（90）之间留出 20 个百分点形成**滞回**：只在 89% 停手的话，下一次
/// 采样又可能 ≥90%，清理会被每轮触发、容器被反复删。
pub const DEFAULT_SANDBOX_DISK_RECLAIM_TARGET_PERCENT: u8 = 70;

/// `[server]` 段的沙箱生命周期参数：空闲多久 stop、磁盘多高才删。
///
/// 三段式生命周期：
///
/// 1. 空闲 → `docker stop`（保留容器与容器层，恢复是 `docker start`，秒级）；
/// 2. 磁盘压力（连续 N 次采样超高压线）→ 按最久未用删**已停止**的容器；
/// 3. 运行中的容器永远不进删除候选。
///
/// 与 [`DesktopTuning`] 同一个来源（只认配置文件，无环境变量），所以放在同一处解析。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxLifecycleTuning {
    /// 空闲多少秒后 stop。
    pub idle_stop_secs: u64,
    /// 兜底强制 stop 的门槛（秒）：空闲到这条线就**无条件** stop，忽略三条保留规则。
    /// `0` = 关闭这条兜底。
    pub force_stop_secs: u64,
    /// 磁盘已用百分比高压线。
    pub disk_high_water_percent: u8,
    /// 连续多少次采样超线才动手删。
    pub disk_high_water_samples: u32,
    /// 清理目标：删到这条线以下才停手（必须 < 高压线）。
    pub disk_reclaim_target_percent: u8,
}

impl Default for SandboxLifecycleTuning {
    fn default() -> Self {
        Self {
            idle_stop_secs: DEFAULT_SANDBOX_IDLE_STOP_SECS,
            force_stop_secs: DEFAULT_SANDBOX_FORCE_STOP_SECS,
            disk_high_water_percent: DEFAULT_SANDBOX_DISK_HIGH_WATER_PERCENT,
            disk_high_water_samples: DEFAULT_SANDBOX_DISK_HIGH_WATER_SAMPLES,
            disk_reclaim_target_percent: DEFAULT_SANDBOX_DISK_RECLAIM_TARGET_PERCENT,
        }
    }
}

/// 「回收目标配得不比高压线低」进程内只告警一次。
static RECLAIM_TARGET_WARNED: std::sync::Once = std::sync::Once::new();

impl SandboxLifecycleTuning {
    /// 从 `[server]` 段取值；非法值（0 / 越界）一律落回默认值。
    ///
    /// 回收目标必须**严格低于**高压线：否则「删到目标以下」这个条件永远不成立，
    /// 每轮清理都会把所有已停止容器删光。配错时回落默认 70 并告警一次；若高压线
    /// 本身就被配到 ≤70（默认目标也不合格），再夹到「高压线 − 1」，保证条件可满足。
    fn from_server_section(server: &ServerSection) -> Self {
        let defaults = Self::default();
        let disk_high_water_percent = server
            .sandbox_disk_high_water_percent
            .filter(|percent| (1..=100).contains(percent))
            .unwrap_or(defaults.disk_high_water_percent);
        let configured_target = server
            .sandbox_disk_reclaim_target_percent
            .filter(|percent| (1..=100).contains(percent))
            .unwrap_or(defaults.disk_reclaim_target_percent);
        let disk_reclaim_target_percent = if configured_target < disk_high_water_percent {
            configured_target
        } else {
            // 高压线自己就被配到 ≤70 时，默认目标也不合格：夹到「高压线 − 1」，
            // 否则「删到目标以下」永远不成立，每轮清理都会把所有容器删光。
            let fallback = defaults.disk_reclaim_target_percent;
            let final_target = if fallback < disk_high_water_percent {
                fallback
            } else {
                disk_high_water_percent.saturating_sub(1).max(1)
            };
            RECLAIM_TARGET_WARNED.call_once(|| {
                log::warn!(
                    "server.sandbox_disk_reclaim_target_percent={configured_target} 不小于\
                     sandbox_disk_high_water_percent={disk_high_water_percent}\
                     （清理会永远删不到目标）；回落 {final_target}"
                );
            });
            final_target
        };
        Self {
            idle_stop_secs: server
                .sandbox_idle_stop_secs
                .filter(|secs| *secs > 0)
                .unwrap_or(defaults.idle_stop_secs),
            // 0 是**有效值**（关闭兜底），不能像 idle_stop 那样 filter 掉。
            force_stop_secs: server
                .sandbox_force_stop_secs
                .unwrap_or(defaults.force_stop_secs),
            disk_high_water_percent,
            disk_high_water_samples: server
                .sandbox_disk_high_water_samples
                .filter(|samples| *samples > 0)
                .unwrap_or(defaults.disk_high_water_samples),
            disk_reclaim_target_percent,
        }
    }
}

static SANDBOX_LIFECYCLE_TUNING: OnceLock<SandboxLifecycleTuning> = OnceLock::new();

/// 沙箱生命周期参数（空闲 stop / 磁盘高压线）。
///
/// 与 [`desktop_tuning`] 同一套惰性读取：进程内只算一次；文件缺失 / 语法错误都
/// 落回默认值。正常启动时 `runtime_tuning()` 已经读过一次配置文件，这里直接命中缓存。
pub fn sandbox_lifecycle_tuning() -> SandboxLifecycleTuning {
    if let Some(tuning) = SANDBOX_LIFECYCLE_TUNING.get() {
        return *tuning;
    }
    if let Ok(Some(path)) = resolve_config_path() {
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // 只要它顺带写进 `SANDBOX_LIFECYCLE_TUNING` 的那份结果。
        let _ = parse_toml_file(&path, &base_dir);
    }
    *SANDBOX_LIFECYCLE_TUNING.get_or_init(SandboxLifecycleTuning::default)
}

/// 运行时参数（线程池规模 + 请求超时）。
///
/// tokio runtime 必须在 `run()` 之前建好，而 `load_server_config()` 是在 runtime
/// 里跑的，所以这里先自己看一眼配置：**复用 [`parse_toml_file`]**（它本来就要读
/// 文件并解析 `[server]` 段，顺带把结果写进 [`RUNTIME_TUNING`]），不新增宿主访问点。
/// 结果进程内只算一次；文件缺失 / 不是 TOML / 语法错误都落回默认值——线程池配置
/// 不该让进程起不来（真正的语法错误会在 `load_server_config()` 里报出来）。
pub fn runtime_tuning() -> RuntimeTuning {
    if let Some(tuning) = RUNTIME_TUNING.get() {
        return *tuning;
    }
    if let Ok(Some(path)) = resolve_config_path() {
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // 返回值（TOML → 环境变量的映射）这里用不上，只需要它顺带写入的 tuning。
        let _ = parse_toml_file(&path, &base_dir);
    }
    *RUNTIME_TUNING.get_or_init(RuntimeTuning::default)
}

/// 桌面通道参数（WS 保活 / 空闲判死）。
///
/// 与 [`runtime_tuning`] 同一套惰性读取：进程内只算一次；文件缺失 / 语法错误都落回
/// 默认值。正常启动时 `runtime_tuning()` 已经读过一次配置文件，这里直接命中缓存。
pub fn desktop_tuning() -> DesktopTuning {
    if let Some(tuning) = DESKTOP_TUNING.get() {
        return *tuning;
    }
    if let Ok(Some(path)) = resolve_config_path() {
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // 只要它顺带写进 `DESKTOP_TUNING` 的那份结果。
        let _ = parse_toml_file(&path, &base_dir);
    }
    *DESKTOP_TUNING.get_or_init(DesktopTuning::default)
}

/// Load server config from disk and apply unset environment variables.
/// Returns details when a file was loaded.
pub fn load_server_config() -> Result<Option<ServerConfigLoadResult>> {
    let Some(path) = resolve_config_path()? else {
        eprintln!("pointer-server: no config file found (checked exe dir and cwd for pointer-server.toml/.env)");
        crate::deployment_mode::init_from_env();
        crate::edition::init_from_env();
        return Ok(None);
    };
    let base_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let pairs = if ext == "env" {
        parse_env_file(&path)?
    } else {
        parse_toml_file(&path, &base_dir)?
    };
    let (applied, skipped_env) = apply_config_pairs(&pairs);
    if ext == "toml" {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = toml::from_str::<ServerConfigToml>(&text) {
                let _ = PARSED_AUTH_PROVIDERS.set(parsed.auth.providers.clone());
                let _ = PARSED_AUTH_RATE_LIMIT.set(parsed.auth.rate_limit.clone());
                // 线程池 / 超时：runtime 建好前可能已经 peek 过一次（同一份文件，
                // 值相同）；这里再 set 一次是幂等的兜底。
                let _ = RUNTIME_TUNING.set(RuntimeTuning::from_server_section(&parsed.server));
                let _ = DESKTOP_TUNING.set(DesktopTuning::from_server_section(&parsed.server));
                let _ = SANDBOX_LIFECYCLE_TUNING
                    .set(SandboxLifecycleTuning::from_server_section(&parsed.server));
                let _ = PARSED_PLUGINS_SERVER_DIR.set(
                    parsed
                        .plugins
                        .server_dir
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from),
                );
                let _ = PARSED_MCP.set(Some((parsed.mcp_servers, base_dir.clone())));
                let _ = PARSED_LLM_PROVIDERS.set(parsed.llm_providers.clone());
            }
        }
    }
    crate::deployment_mode::init_from_env();
    crate::edition::init_from_env();
    eprintln!("pointer-server: config file {}", path.display());
    if applied.is_empty() && skipped_env.is_empty() {
        eprintln!("pointer-server: config file has no recognized keys");
    }
    for (key, value) in &applied {
        if key == "POINTER_WEBHOOK_BEARER_TOKEN"
            || key == "POINTER_SERVER_ADMIN_TOKEN"
            || key == "POINTER_SERVER_ADMIN_PASSWORD_HMAC"
            || key == "POINTER_SERVER_AUTH_HMAC_SECRET"
            || key == "POINTER_LICENSE_KEY"
        {
            eprintln!("pointer-server: applied {key}=<redacted>");
        } else {
            eprintln!("pointer-server: applied {key}={value}");
        }
    }
    for key in &skipped_env {
        let current = std::env::var(key).unwrap_or_default();
        if key == "POINTER_WEBHOOK_BEARER_TOKEN"
            || key == "POINTER_SERVER_ADMIN_TOKEN"
            || key == "POINTER_SERVER_ADMIN_PASSWORD_HMAC"
            || key == "POINTER_SERVER_AUTH_HMAC_SECRET"
            || key == "POINTER_LICENSE_KEY"
        {
            eprintln!("pointer-server: skipped {key} (environment already set, value redacted)");
        } else {
            eprintln!("pointer-server: skipped {key} (environment already set to {current})");
        }
    }
    let effective_addr =
        std::env::var("POINTER_SERVER_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    eprintln!("pointer-server: effective POINTER_SERVER_ADDR={effective_addr}");
    Ok(Some(ServerConfigLoadResult {
        path,
        applied,
        skipped_env,
    }))
}

/// 服务器配置文件路径（宿主资源，见 [`crate::host::config`]）。
///
/// 解析顺序与 [`resolve_config_path`] 一致；都没有时给默认位置
/// `{app_data}/pointer-server.toml`（不检查是否存在）。
pub fn config_file_path() -> Result<PathBuf> {
    if let Some(path) = resolve_config_path()? {
        return Ok(path);
    }
    Ok(crate::storage::app_data_dir()?.join("pointer-server.toml"))
}

fn resolve_config_path() -> Result<Option<PathBuf>> {
    if let Ok(raw) = std::env::var("POINTER_SERVER_CONFIG") {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            anyhow::bail!("POINTER_SERVER_CONFIG is empty");
        }
        let path = PathBuf::from(trimmed);
        if !path.is_file() {
            anyhow::bail!(
                "POINTER_SERVER_CONFIG={} is not a readable file",
                path.display()
            );
        }
        return Ok(Some(path));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("pointer-server.toml"));
            candidates.push(dir.join("pointer-server.env"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("pointer-server.toml"));
        candidates.push(cwd.join("pointer-server.env"));
    }

    for path in candidates {
        if path.is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn parse_env_file(path: &Path) -> Result<Vec<(String, String)>> {
    let bytes =
        std::fs::read(path).with_context(|| format!("read config file {}", path.display()))?;
    Ok(parse_dotenv_bytes(&bytes).into_iter().collect())
}

fn parse_toml_file(path: &Path, base_dir: &Path) -> Result<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read config file {}", path.display()))?;
    let parsed: ServerConfigToml =
        toml::from_str(&text).with_context(|| format!("parse TOML {}", path.display()))?;
    // 线程池 / 超时不是环境变量，不进下面的 `pairs`：这里顺带记下来，供
    // `runtime_tuning()` / `desktop_tuning()` 在建 tokio runtime 之前读取
    // （`load_server_config` 也用它兜底）。
    let _ = RUNTIME_TUNING.set(RuntimeTuning::from_server_section(&parsed.server));
    let _ = DESKTOP_TUNING.set(DesktopTuning::from_server_section(&parsed.server));
    let _ = SANDBOX_LIFECYCLE_TUNING
        .set(SandboxLifecycleTuning::from_server_section(&parsed.server));
    let mut pairs = Vec::new();

    push_mapped(
        &mut pairs,
        "POINTER_DEPLOYMENT_MODE",
        &parsed.deployment.mode,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_PROVIDER,
        parsed.environment.provider.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_BACKEND,
        parsed.environment.backend.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    if !parsed.environment.backends.is_empty() {
        pairs.push((
            ENV_ENVIRONMENT_BACKENDS.to_string(),
            join_key_value_pairs(&parsed.environment.backends),
        ));
    }
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_SANDBOX_URL,
        parsed.environment.sandbox_url.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_VOLUME_HOST_PATH,
        parsed.environment.volume_host_path.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_TEMPLATE,
        parsed.environment.template.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        ENV_ENVIRONMENT_ADMIN_TIER,
        parsed.environment.admin_tier.as_deref().unwrap_or(""),
        base_dir,
        false,
    );
    if let Some(cpus) = parsed.environment.cpus.filter(|v| *v > 0.0) {
        push_mapped(
            &mut pairs,
            ENV_ENVIRONMENT_CPUS,
            &format!("{cpus}"),
            base_dir,
            false,
        );
    }
    if let Some(memory_mb) = parsed.environment.memory_mb.filter(|v| *v > 0) {
        push_mapped(
            &mut pairs,
            ENV_ENVIRONMENT_MEMORY_MB,
            &memory_mb.to_string(),
            base_dir,
            false,
        );
    }
    if let Some(disk_mb) = parsed.environment.disk_mb.filter(|v| *v > 0) {
        push_mapped(
            &mut pairs,
            ENV_ENVIRONMENT_DISK_MB,
            &disk_mb.to_string(),
            base_dir,
            false,
        );
    }
    if let Some(desktop) = parsed.environment.desktop {
        push_mapped(
            &mut pairs,
            ENV_ENVIRONMENT_DESKTOP,
            if desktop { "1" } else { "0" },
            base_dir,
            false,
        );
    }
    if let Some(admins) = parsed.auth.admins.as_ref() {
        let joined = admins
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        if !joined.is_empty() {
            pairs.push(("POINTER_SERVER_ADMIN_ACCOUNTS".to_string(), joined));
        }
    }
    if !parsed.environment.accounts.is_empty() {
        let mut names: Vec<&String> = parsed.environment.accounts.keys().collect();
        names.sort();
        let joined = names
            .into_iter()
            .filter_map(|k| {
                parsed
                    .environment
                    .accounts
                    .get(k)
                    .map(|v| format!("{}={}", k.trim(), v.trim()))
            })
            .collect::<Vec<_>>()
            .join(",");
        if !joined.is_empty() {
            pairs.push(("POINTER_SERVER_ENVIRONMENT_ACCOUNTS".to_string(), joined));
        }
    }
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_ADMIN_USERNAME",
        &parsed.auth.local.username,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_ADMIN_PASSWORD_HMAC",
        &parsed.auth.local.password_hmac,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_AUTH_HMAC_SECRET",
        &parsed.auth.local.hmac_secret,
        base_dir,
        false,
    );
    // Deprecated: still map so warn_if_deprecated_admin_token_configured can see it.
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_ADMIN_TOKEN",
        &parsed.auth.local.admin_token,
        base_dir,
        false,
    );
    if let Some(key) = resolve_license_key(&parsed.license, base_dir) {
        pairs.push(("POINTER_LICENSE_KEY".to_string(), key));
    }
    if let Some(enabled) = parsed.usage.report_enabled {
        pairs.push((
            "POINTER_USAGE_REPORT_ENABLED".to_string(),
            if enabled { "true" } else { "false" }.to_string(),
        ));
    }

    push_mapped(
        &mut pairs,
        "POINTER_SERVER_ADDR",
        &parsed.server.addr,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_STATIC_DIR",
        &parsed.server.static_dir,
        base_dir,
        true,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_SKILLS_DIR",
        &parsed.server.skills_dir,
        base_dir,
        true,
    );
    push_mapped(
        &mut pairs,
        "POINTER_APP_DATA_DIR",
        &parsed.server.app_data_dir,
        base_dir,
        true,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_PUBLIC_URL",
        &parsed.server.public_url,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_PAGE_TITLE",
        &parsed.server.page_title,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_COMPOSER_PLACEHOLDER",
        &parsed.server.composer_placeholder,
        base_dir,
        false,
    );
    if let Some(enabled) = parsed.server.composer_add_menu_enabled {
        pairs.push((
            "POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED".to_string(),
            if enabled { "true" } else { "false" }.to_string(),
        ));
    }
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_WELCOME_TIP_TITLE",
        &parsed.server.welcome_tip_title,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_WELCOME_TIP_BODY",
        &parsed.server.welcome_tip_body,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_TURN_ELAPSED_ACTIVE",
        &parsed.server.turn_elapsed_active,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_TURN_ELAPSED_DONE",
        &parsed.server.turn_elapsed_done,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_BRAND_NAME",
        &parsed.server.brand_name,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_SERVER_BRAND_ICON",
        &parsed.server.brand_icon,
        base_dir,
        false,
    );
    if !parsed.server.allowed_user_ids.is_empty() {
        let joined = parsed
            .server
            .allowed_user_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        if !joined.is_empty() {
            pairs.push(("POINTER_SERVER_ALLOWED_USER_IDS".to_string(), joined));
        }
    }
    if parsed.server.require_allowed_users {
        pairs.push((
            "POINTER_SERVER_REQUIRE_ALLOWED_USERS".to_string(),
            "true".to_string(),
        ));
    }
    if let Some(enabled) = parsed.server.sse_padding_enabled {
        pairs.push((
            "POINTER_SERVER_SSE_PADDING_ENABLED".to_string(),
            if enabled { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(bytes) = parsed.server.sse_padding_bytes {
        pairs.push((
            "POINTER_SERVER_SSE_PADDING_BYTES".to_string(),
            bytes.to_string(),
        ));
    }
    if let Some(bytes) = parsed.server.sse_padding_periodic_bytes {
        pairs.push((
            "POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES".to_string(),
            bytes.to_string(),
        ));
    }
    if let Some(ms) = parsed.server.sse_padding_interval_ms {
        pairs.push((
            "POINTER_SERVER_SSE_PADDING_INTERVAL_MS".to_string(),
            ms.to_string(),
        ));
    }
    if let Some(enabled) = parsed.server.forbid_session_user_id_in_terminal {
        pairs.push((
            "POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL".to_string(),
            if enabled { "true" } else { "false" }.to_string(),
        ));
    }
    if let Some(enabled) = parsed.server.trigger_plugin_hooks_enabled {
        pairs.push((
            "POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED".to_string(),
            if enabled { "true" } else { "false" }.to_string(),
        ));
    }
    if !parsed.server.cors_origins.is_empty() {
        let joined = parsed
            .server
            .cors_origins
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        if !joined.is_empty() {
            pairs.push(("POINTER_SERVER_CORS_ORIGINS".to_string(), joined));
        }
    }
    push_mapped(
        &mut pairs,
        "POINTER_API_BASE",
        &parsed.pointer.api_base,
        base_dir,
        false,
    );
    push_mapped(
        &mut pairs,
        "POINTER_WEBHOOK_BEARER_TOKEN",
        &parsed.webhooks.bearer_token,
        base_dir,
        false,
    );

    for (key, value) in parsed.env {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let resolved = resolve_config_path_value(&value, base_dir, is_path_like_env_key(key));
        pairs.push((key.to_string(), resolved));
    }

    Ok(pairs)
}

fn resolve_license_key(license: &LicenseSection, base_dir: &Path) -> Option<String> {
    let inline = license.key.trim();
    if !inline.is_empty() {
        return Some(inline.to_string());
    }
    let file = license.license_file.trim();
    if file.is_empty() {
        return None;
    }
    let path = if Path::new(file).is_absolute() {
        PathBuf::from(file)
    } else {
        base_dir.join(file)
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                log::warn!("server_config: license file {} is empty", path.display());
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Err(e) => {
            log::warn!(
                "server_config: failed to read license file {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// P2b：读取已解析的全局 MCP server 声明 + 配置文件目录（相对 command 解析基准）。
/// 仅当 `load_server_config` 已执行（server 启动路径）时返回 Some。
pub fn mcp_servers_from_config() -> Option<(Vec<crate::plugins::manifest::McpServerDecl>, PathBuf)>
{
    PARSED_MCP
        .get()
        .and_then(|v| v.as_ref())
        .map(|(decls, base)| (decls.server.clone(), base.clone()))
}

/// P2b：重新解析配置文件中的全局 MCP 段（热重载 / 桌面端未走 `load_server_config`
/// 时兜底）。只读文件并更新缓存，不应用 env、不改部署模式（无副作用）。
pub fn reload_mcp_servers_config(
) -> Result<Option<(Vec<crate::plugins::manifest::McpServerDecl>, PathBuf)>> {
    let Some(path) = resolve_config_path()? else {
        return Ok(None);
    };
    let base_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "toml" {
        return Ok(None); // .env 不支持 mcp_servers 段
    }
    let text = std::fs::read_to_string(&path)?;
    let parsed: ServerConfigToml = toml::from_str(&text)?;
    let server_decls = parsed.mcp_servers.server.clone();
    let _ = PARSED_MCP.set(Some((parsed.mcp_servers, base_dir.clone())));
    Ok(Some((server_decls, base_dir)))
}

/// Standalone 实例级模型服务商（`[[llm_providers]]`）。
/// 仅当 `load_server_config` 已执行时返回；不含密钥日志输出。
pub fn configured_llm_providers() -> Vec<ConfiguredLlmProvider> {
    PARSED_LLM_PROVIDERS.get().cloned().unwrap_or_default()
}

/// Providers declared in `pointer-server.toml` (`[auth.providers.<id>]`), before
/// deployment mode injects its default. Empty when no config file was read.
pub fn parsed_auth_providers() -> BTreeMap<String, AuthProviderConfig> {
    PARSED_AUTH_PROVIDERS.get().cloned().unwrap_or_default()
}

/// `[plugins] server_dir`：服务端作用域插件根（已 trim，空值视为未配置）。
///
/// 只解析不映射 env：这是「目录在哪」的部署声明，不是给子进程的变量。
pub fn plugins_server_dir_config() -> Option<PathBuf> {
    PARSED_PLUGINS_SERVER_DIR.get().cloned().flatten()
}


/// 登录入口限流配置（`[auth.rate_limit]`）；没有配置文件时用默认值。
pub fn auth_rate_limit() -> crate::auth_rate_limit::RateLimitConfig {
    PARSED_AUTH_RATE_LIMIT
        .get()
        .cloned()
        .unwrap_or_default()
}

/// 从 `pointer-server.toml` 的 `[auth.providers.<id>]` 构建登录 provider 注册表。
///
/// 部署模式决定默认项：standalone 注入 `local_password`，managed 注入 `platform`；
/// 显式同名配置优先，`enabled = false` 可关掉默认项。managed 下启用 `local_password`
/// 需要 `allow_in_managed = true`。配置非法时返回错误而不是静默忽略，启动期调用一次
/// 即可尽早暴露拼写错误。
pub fn auth_provider_registry() -> Result<AuthProviderRegistry> {
    let providers = PARSED_AUTH_PROVIDERS.get().cloned().unwrap_or_default();
    AuthProviderRegistry::for_deployment(providers, crate::deployment_mode::is_standalone())
}

/// Whether SSE initial padding is enabled (flush proxy buffers).
/// Reads `POINTER_SERVER_SSE_PADDING_ENABLED`; defaults to `false`.
pub fn sse_padding_enabled() -> bool {
    std::env::var("POINTER_SERVER_SSE_PADDING_ENABLED")
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

/// SSE initial padding size in bytes.
/// Reads `POINTER_SERVER_SSE_PADDING_BYTES`; defaults to `10_240`.
pub fn sse_padding_bytes() -> usize {
    std::env::var("POINTER_SERVER_SSE_PADDING_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_240)
}

/// Periodic SSE padding comment size in bytes.
/// Reads `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES`; unset / invalid →
/// falls back to [`sse_padding_bytes`].
pub fn sse_padding_periodic_bytes() -> usize {
    std::env::var("POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(sse_padding_bytes)
}

/// Periodic SSE padding interval in milliseconds.
/// Reads `POINTER_SERVER_SSE_PADDING_INTERVAL_MS`; defaults to `3_000`.
/// `0` disables periodic padding.
pub fn sse_padding_interval_ms() -> u64 {
    std::env::var("POINTER_SERVER_SSE_PADDING_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3_000)
}

/// Whether Agent `terminal` rejects `command` / `stdin` containing `SESSION_USER_ID`.
/// Server-only (`pointer-server.toml` / env). Defaults to `false` (desktop never sets this).
pub fn forbid_session_user_id_in_terminal() -> bool {
    std::env::var("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL")
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

/// Whether to register the `trigger_plugin_hooks` tool and inject its prompt.
/// Server-only (`pointer-server.toml` / env). Defaults to `false`.
pub fn trigger_plugin_hooks_enabled() -> bool {
    std::env::var("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED")
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

const ENV_ENVIRONMENT_PROVIDER: &str = "POINTER_SERVER_ENVIRONMENT_PROVIDER";
const ENV_ENVIRONMENT_BACKEND: &str = "POINTER_SERVER_ENVIRONMENT_BACKEND";
const ENV_ENVIRONMENT_BACKENDS: &str = "POINTER_SERVER_ENVIRONMENT_BACKENDS";
const ENV_ENVIRONMENT_SANDBOX_URL: &str = "POINTER_SERVER_ENVIRONMENT_SANDBOX_URL";
const ENV_ENVIRONMENT_VOLUME_HOST_PATH: &str = "POINTER_SERVER_ENVIRONMENT_VOLUME_HOST_PATH";
const ENV_ENVIRONMENT_TEMPLATE: &str = "POINTER_SERVER_ENVIRONMENT_TEMPLATE";
const ENV_ENVIRONMENT_ADMIN_TIER: &str = "POINTER_SERVER_ENVIRONMENT_ADMIN_TIER";
const ENV_ENVIRONMENT_CPUS: &str = "POINTER_SERVER_ENVIRONMENT_CPUS";
const ENV_ENVIRONMENT_MEMORY_MB: &str = "POINTER_SERVER_ENVIRONMENT_MEMORY_MB";
const ENV_ENVIRONMENT_DISK_MB: &str = "POINTER_SERVER_ENVIRONMENT_DISK_MB";
const ENV_ENVIRONMENT_DESKTOP: &str = "POINTER_SERVER_ENVIRONMENT_DESKTOP";
const ENV_ADMIN_ACCOUNTS: &str = "POINTER_SERVER_ADMIN_ACCOUNTS";
const ENV_ENVIRONMENT_ACCOUNTS: &str = "POINTER_SERVER_ENVIRONMENT_ACCOUNTS";

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 部署默认执行环境档位（`local` | `headless`）。`None` = 按 `[deployment] mode` 派生。
pub fn environment_provider() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_PROVIDER)
}

/// 全局默认执行环境后端：`host` | `envd` | `docker`。缺省按档位推导；
/// **不作用于 `local` 档位**（local 只能是 host）。
/// 当前配置的执行档位是不是沙箱（`desktop` / `headless` / `docker` / `remote`）。
///
/// 判据是**档位**，不是后端字符串：`provider = "desktop"` 时后端可能留空，
/// 只比 `docker`/`remote` 会把沙箱当成宿主，于是把宿主绝对路径的软链写进
/// 用户 home —— 容器里那是个断链，技能扫描直接看不到。
pub fn sandbox_tier_configured() -> bool {
    // 桌面壳固定宿主直跑，不存在沙箱档位：不读服务端的档位开关。
    if crate::process_entry::is_desktop_shell() {
        return false;
    }
    let raw = match environment_provider() {
        Some(raw) => raw,
        None => return false,
    };
    match crate::env::provider::Tier::parse(&raw) {
        Ok(tier) => tier != crate::env::provider::Tier::Local,
        Err(err) => {
            log::warn!("environment provider `{raw}` unparsable: {err:#}");
            false
        }
    }
}

pub fn environment_backend() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_BACKEND)
}

/// 按档位的后端覆盖：`local=host,headless=docker`（来自 `[environment.backends]`）。
pub fn environment_backends() -> Vec<(String, String)> {
    env_nonempty(ENV_ENVIRONMENT_BACKENDS)
        .map(|raw| parse_key_value_pairs(&raw))
        .unwrap_or_default()
}

/// `provider = "headless"` 时必填的沙箱控制面地址。
pub fn environment_sandbox_url() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_SANDBOX_URL)
}

/// e2b-local 的卷宿主目录（`docker.volume_host_path`）。配了就发 `volumeMounts`。
pub fn environment_volume_host_path() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_VOLUME_HOST_PATH)
}

/// 沙箱模板镜像名。缺省由 `RemoteSpec::default()` 给 `debian:bookworm-slim`。
pub fn environment_template() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_TEMPLATE)
}

/// 命中 admin 名单时的档位策略：`local`（缺省，宿主直跑）| `inherit`（跟随部署默认）。
/// 取值合法性由 [`crate::env::provider::AdminTier::parse`] 校验。
pub fn environment_admin_tier() -> Option<String> {
    env_nonempty(ENV_ENVIRONMENT_ADMIN_TIER)
}

/// 沙箱资源配额：CPU 核数。缺省 `DEFAULT_SANDBOX_CPUS`。
///
/// 不给配额时单个容器能吃满宿主——一个用户跑飞就拖垮所有人。
pub fn environment_cpus() -> Option<f32> {
    env_nonempty(ENV_ENVIRONMENT_CPUS)
        .and_then(|raw| raw.trim().parse::<f32>().ok())
        .filter(|v| *v > 0.0)
}

/// 沙箱资源配额：内存 MB。缺省 `DEFAULT_SANDBOX_MEMORY_MB`。
pub fn environment_memory_mb() -> Option<u32> {
    env_nonempty(ENV_ENVIRONMENT_MEMORY_MB)
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
}

/// 沙箱资源配额：磁盘 MB（仅 Linux + overlay2/xfs 生效）。缺省 `DEFAULT_SANDBOX_DISK_MB`。
pub fn environment_disk_mb() -> Option<u32> {
    env_nonempty(ENV_ENVIRONMENT_DISK_MB)
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
}

/// 显式配置的桌面能力（`POINTER_SERVER_ENVIRONMENT_DESKTOP`）。
///
/// `None` = 没配 → 由档位决定（`desktop` 有桌面，其余没有），见
/// `session_env::remote_desktop`；`Some(_)` = 显式覆盖，与档位矛盾时只告警。
/// 取值 `1/true/yes/on` 为真，其余（含 `0/false/no/off`）为假。
pub fn environment_desktop_override() -> Option<bool> {
    env_nonempty(ENV_ENVIRONMENT_DESKTOP).map(|raw| desktop_flag(&raw))
}

fn desktop_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// admin 账号名单（`session_user_id`，逗号分隔）。命中者默认走 `local`。
pub fn admin_accounts() -> Vec<String> {
    env_nonempty(ENV_ADMIN_ACCOUNTS)
        .map(|raw| parse_cors_origins(&raw))
        .unwrap_or_default()
}

/// 该账号是否在本部署的 admin 名单里（`[auth] admins`）。
///
/// 平台模式下控制面返回的 `is_platform_admin` 恒为 false（admin 侧 `user_json`
/// 还没接角色表），本名单是部署方声明「谁是这台机器的管理员」的唯一途径，
/// 因此也用来决定 Web 端是否显示设置入口。
pub fn is_admin_account(uid: &str) -> bool {
    admin_account_matches(&admin_accounts(), uid)
}

/// 纯匹配逻辑，便于单测（不读环境变量）。
pub(crate) fn admin_account_matches(list: &[String], uid: &str) -> bool {
    let uid = uid.trim();
    if uid.is_empty() {
        return false;
    }
    list.iter().any(|entry| entry.trim() == uid)
}

/// 账号级 provider 覆盖：`alice=headless,bob=local`。
pub fn environment_accounts() -> Vec<(String, String)> {
    env_nonempty(ENV_ENVIRONMENT_ACCOUNTS)
        .map(|raw| parse_key_value_pairs(&raw))
        .unwrap_or_default()
}

/// `k=v,k2=v2` → 键值对（账号覆盖 / 档位后端覆盖共用）。空键空值丢弃。
fn parse_key_value_pairs(raw: &str) -> Vec<(String, String)> {
    parse_cors_origins(raw)
        .into_iter()
        .filter_map(|pair| {
            pair.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        })
        .collect()
}

/// 反向：`[environment.backends]` 的 map → `k=v,k2=v2`（键排序，日志与测试稳定）。
fn join_key_value_pairs(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{}={}", k.trim(), v.trim()))
        .collect::<Vec<_>>()
        .join(",")
}

const ENV_CORS_ORIGINS: &str = "POINTER_SERVER_CORS_ORIGINS";

/// Browser CORS policy derived from `POINTER_SERVER_CORS_ORIGINS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorsMode {
    /// No CORS layer (same-origin only). Default.
    Disabled,
    /// Mirror any request `Origin` and allow credentials (`*`).
    MirrorAny,
    /// Exact-match allowlist (credentials allowed).
    Allowlist(Vec<String>),
}

/// Split `POINTER_SERVER_CORS_ORIGINS` (comma-separated). Empty tokens dropped.
pub fn parse_cors_origins(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Origins listed in `POINTER_SERVER_CORS_ORIGINS`. Empty when unset.
pub fn cors_origins() -> Vec<String> {
    parse_cors_origins(&std::env::var(ENV_CORS_ORIGINS).unwrap_or_default())
}

/// Validate origin list. `*` cannot be mixed with specific origins.
pub fn cors_mode_from_origins(origins: &[String]) -> Result<CorsMode> {
    if origins.is_empty() {
        return Ok(CorsMode::Disabled);
    }
    let star_count = origins.iter().filter(|origin| *origin == "*").count();
    if star_count > 0 {
        if origins.len() != 1 {
            anyhow::bail!("POINTER_SERVER_CORS_ORIGINS: '*' cannot be combined with other origins");
        }
        return Ok(CorsMode::MirrorAny);
    }
    Ok(CorsMode::Allowlist(origins.to_vec()))
}

/// Current CORS mode from env (after `load_server_config`). Defaults to disabled.
pub fn cors_mode() -> Result<CorsMode> {
    cors_mode_from_origins(&cors_origins())
}

fn push_mapped(
    pairs: &mut Vec<(String, String)>,
    env_key: &str,
    value: &str,
    base_dir: &Path,
    resolve_relative: bool,
) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    let resolved = resolve_config_path_value(trimmed, base_dir, resolve_relative);
    pairs.push((env_key.to_string(), resolved));
}

fn is_path_like_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    upper.ends_with("_DIR")
        || upper.ends_with("_PATH")
        || upper == "PATH"
        || upper.contains("STATIC")
}

fn resolve_config_path_value(value: &str, base_dir: &Path, resolve_relative: bool) -> String {
    if !resolve_relative {
        return value.to_string();
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return value.to_string();
    }
    base_dir.join(path).to_string_lossy().into_owned()
}

fn apply_config_pairs(pairs: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
    let mut applied = Vec::new();
    let mut skipped_env = Vec::new();
    for (key, value) in pairs {
        if std::env::var(key).is_ok() {
            skipped_env.push(key.clone());
            continue;
        }
        if value.is_empty() {
            continue;
        }
        // SAFETY: called once at process startup before other threads read these vars.
        unsafe { std::env::set_var(key, value) };
        applied.push((key.clone(), value.clone()));
    }
    (applied, skipped_env)
}

#[cfg(test)]
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 串行化会读写服务端配置环境变量的测试（跨模块共享）。
#[cfg(test)]
pub(crate) fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    fn env_guard() -> MutexGuard<'static, ()> {
        env_test_lock()
    }

    #[test]
    fn toml_maps_allowed_user_ids_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
allowed_user_ids = ["user-a", "user-b"]
require_allowed_users = true
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_ALLOWED_USER_IDS")
                .map(String::as_str),
            Some("user-a,user-b")
        );
        assert_eq!(
            map.get("POINTER_SERVER_REQUIRE_ALLOWED_USERS")
                .map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn toml_maps_composer_add_menu_enabled_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
composer_add_menu_enabled = false
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED")
                .map(String::as_str),
            Some("false")
        );
    }

    #[test]
    fn toml_maps_public_url_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
public_url = "https://pointer.example.com"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_PUBLIC_URL").map(String::as_str),
            Some("https://pointer.example.com")
        );
    }

    #[test]
    fn toml_maps_environment_admin_tier_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[environment]
provider = "headless"
admin_tier = "inherit"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_ENVIRONMENT_ADMIN_TIER")
                .map(String::as_str),
            Some("inherit")
        );
    }

    /// 回归：`admin_tier` 曾在 `parse_toml_file` 里被映射两次（常量 + 字面量各一次），
    /// 第二次会命中 `apply_config_pairs` 的「已被 OS 环境变量设置」分支，
    /// 打一条误导性的 skipped 日志。映射必须只出现一次。
    #[test]
    fn toml_environment_admin_tier_mapped_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(&cfg, "[environment]\nadmin_tier = \"inherit\"\n").unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let hits = pairs
            .iter()
            .filter(|(k, _)| k == "POINTER_SERVER_ENVIRONMENT_ADMIN_TIER")
            .count();
        assert_eq!(hits, 1, "admin_tier 只能映射一次，实际 {hits} 次: {pairs:?}");
    }

    /// 同一环境变量名在整个 `parse_toml_file` 输出里只允许出现一次。
    #[test]
    fn toml_environment_keys_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[environment]
provider = "desktop"
backend = "docker"
sandbox_url = "http://cube:3000"
volume_host_path = "/var/lib/pointer/volumes"
template = "pointer-sandbox-desktop:latest"
admin_tier = "inherit"
cpus = 2
memory_mb = 4096
disk_mb = 10240
desktop = true

[environment.backends]
headless = "docker"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (k, _) in &pairs {
            *seen.entry(k.as_str()).or_default() += 1;
        }
        let dups: Vec<_> = seen.iter().filter(|(_, n)| **n > 1).collect();
        assert!(dups.is_empty(), "重复映射的环境变量: {dups:?}");
    }

    #[test]
    fn desktop_flag_parses_known_values() {
        for truthy in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(desktop_flag(truthy), "{truthy} 应当为真");
        }
        for falsy in ["0", "false", "no", "off", "anything"] {
            assert!(!desktop_flag(falsy), "{falsy} 应当为假");
        }
    }

    /// 文档（`docs/{zh-CN,en}/deploy/sandbox-backend.md`）里列的每个 `[environment]`
    /// 键都必须真的映射到环境变量——这条测试是防「文档与实现再次脱节」的护栏。
    #[test]
    fn toml_environment_maps_every_documented_key() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[environment]
provider = "desktop"
backend = "docker"
sandbox_url = "http://cube:3000"
volume_host_path = "/var/lib/pointer/volumes"
template = "pointer-sandbox-desktop:latest"
cpus = 2
memory_mb = 4096
disk_mb = 10240
desktop = true

[environment.backends]
local = "host"
headless = "docker"
desktop = "docker"
"#,
        )
        .unwrap();
        let map: HashMap<_, _> = parse_toml_file(&cfg, dir.path())
            .unwrap()
            .into_iter()
            .collect();
        let expected = [
            ("POINTER_SERVER_ENVIRONMENT_PROVIDER", "desktop"),
            ("POINTER_SERVER_ENVIRONMENT_BACKEND", "docker"),
            ("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL", "http://cube:3000"),
            (
                "POINTER_SERVER_ENVIRONMENT_VOLUME_HOST_PATH",
                "/var/lib/pointer/volumes",
            ),
            (
                "POINTER_SERVER_ENVIRONMENT_TEMPLATE",
                "pointer-sandbox-desktop:latest",
            ),
            ("POINTER_SERVER_ENVIRONMENT_CPUS", "2"),
            ("POINTER_SERVER_ENVIRONMENT_MEMORY_MB", "4096"),
            ("POINTER_SERVER_ENVIRONMENT_DISK_MB", "10240"),
            ("POINTER_SERVER_ENVIRONMENT_DESKTOP", "1"),
            (
                "POINTER_SERVER_ENVIRONMENT_BACKENDS",
                "desktop=docker,headless=docker,local=host",
            ),
        ];
        for (key, value) in expected {
            assert_eq!(map.get(key).map(String::as_str), Some(value), "缺少映射 {key}");
        }
        // 反向：映射出来的值必须能被读取侧解析回同样的键值对（顺序按 key 排序）。
        let backends = map
            .get("POINTER_SERVER_ENVIRONMENT_BACKENDS")
            .map(|raw| parse_key_value_pairs(raw))
            .unwrap();
        assert_eq!(
            backends,
            vec![
                ("desktop".to_string(), "docker".to_string()),
                ("headless".to_string(), "docker".to_string()),
                ("local".to_string(), "host".to_string()),
            ]
        );
    }

    /// 写错键名必须启动即报，且错误信息指出是哪个键（以前是静默忽略）。
    #[test]
    fn toml_environment_rejects_unknown_key() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(&cfg, "[environment]\nprovder = \"headless\"\n").unwrap();
        let err = format!("{:#}", parse_toml_file(&cfg, dir.path()).unwrap_err());
        assert!(err.contains("provder"), "错误信息要指出是哪个键: {err}");
    }

    #[test]
    fn toml_environment_accepts_float_cpus_and_skips_zero() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(&cfg, "[environment]\ncpus = 1.5\nmemory_mb = 0\n").unwrap();
        let map: HashMap<_, _> = parse_toml_file(&cfg, dir.path())
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            map.get("POINTER_SERVER_ENVIRONMENT_CPUS").map(String::as_str),
            Some("1.5")
        );
        // 0 = 不限制 → 不映射，交给默认值
        assert!(!map.contains_key("POINTER_SERVER_ENVIRONMENT_MEMORY_MB"));
    }

    #[test]
    fn toml_environment_desktop_false_maps_to_zero() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(&cfg, "[environment]\ndesktop = false\n").unwrap();
        let map: HashMap<_, _> = parse_toml_file(&cfg, dir.path())
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            map.get("POINTER_SERVER_ENVIRONMENT_DESKTOP").map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn toml_env_section_maps_otel_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[env]
OTEL_EXPORTER_OTLP_ENDPOINT = "http://localhost:4318"
OTEL_SERVICE_NAME = "pointer-server"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("OTEL_EXPORTER_OTLP_ENDPOINT").map(String::as_str),
            Some("http://localhost:4318")
        );
        assert_eq!(
            map.get("OTEL_SERVICE_NAME").map(String::as_str),
            Some("pointer-server")
        );
    }

    #[test]
    fn parses_auth_providers_section_into_registry() {
        // `[auth.providers.<id>]` 只解析不映射 env，交给 auth_provider_registry 校验。
        let parsed: ServerConfigToml = toml::from_str(
            r#"
[auth.providers.dingtalk]
kind = "oauth2_userinfo"
display_name = "钉钉"
issuer = "https://login.dingtalk.com"

[auth.providers.dingtalk.authorize]
url = "https://login.dingtalk.com/oauth2/auth"
scope = "openid"

[auth.providers.dingtalk.token]
url = "https://api.dingtalk.com/v1.0/oauth2/userAccessToken"
client_id = "ding-client"
client_secret = "ding-secret"
encoding = "json"
grant_type_param = "grantType"
client_id_param = "clientId"
client_secret_param = "clientSecret"
access_token_path = "/accessToken"

[auth.providers.dingtalk.userinfo]
url = "https://api.dingtalk.com/v1.0/contact/users/me"
token_auth = "header"
token_name = "x-acs-dingtalk-access-token"
token_prefix = ""
subject_path = "/unionId"
"#,
        )
        .unwrap();
        assert_eq!(parsed.auth.providers.len(), 1);

        let registry = AuthProviderRegistry::new(parsed.auth.providers).unwrap();
        let (id, config) = registry.enabled().next().expect("dingtalk is enabled");
        assert_eq!(id, "dingtalk");
        assert_eq!(config.display_name, "钉钉");
        assert_eq!(config.userinfo.subject_path(), "/unionId");
        assert_eq!(config.token.grant_type_param(), "grantType");

        // 未声明该段时为空注册表，不影响其它配置。
        let parsed: ServerConfigToml = toml::from_str("[server]\naddr = \"127.0.0.1:8787\"\n").unwrap();
        assert!(parsed.auth.providers.is_empty());
        assert!(AuthProviderRegistry::new(parsed.auth.providers)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn parses_global_mcp_servers_section() {
        // P2b：`[[mcp_servers.server]]` 段结构复用插件 manifest 的 McpServerDecl。
        let parsed: ServerConfigToml = toml::from_str(
            r#"
[mcp_servers]
[[mcp_servers.server]]
name = "demo"
transport = "stdio"
command = "bin/demo-mcp"
args = ["serve"]
env = { TOKEN = "x" }
"#,
        )
        .unwrap();
        assert_eq!(parsed.mcp_servers.server.len(), 1);
        let decl = &parsed.mcp_servers.server[0];
        assert_eq!(decl.name, "demo");
        assert_eq!(decl.transport, "stdio");
        assert_eq!(decl.command, "bin/demo-mcp");
        assert_eq!(decl.args, vec!["serve".to_string()]);
        assert_eq!(decl.env.get("TOKEN").map(|s| s.as_str()), Some("x"));

        // 缺省 transport 默认 stdio；未声明段时为空
        let parsed2: ServerConfigToml = toml::from_str(
            r#"
[mcp_servers]
[[mcp_servers.server]]
name = "min"
command = "bin/min"
"#,
        )
        .unwrap();
        assert_eq!(parsed2.mcp_servers.server[0].transport, "stdio");
        let parsed3: ServerConfigToml = toml::from_str(r#"[server]"#).unwrap();
        assert!(parsed3.mcp_servers.server.is_empty());
    }

    #[test]
    fn toml_maps_page_title_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
page_title = "Acme · AI 助手"
composer_placeholder = "有什么可以帮你？"
welcome_tip_title = "我是 Acme AI 助手"
welcome_tip_body = "提交附件后自动处理"
turn_elapsed_active = "任务处理中"
turn_elapsed_done = "任务已完成"
brand_name = "Acme 助手"
brand_icon = "/branding/logo.png"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_PAGE_TITLE").map(String::as_str),
            Some("Acme · AI 助手")
        );
        assert_eq!(
            map.get("POINTER_SERVER_COMPOSER_PLACEHOLDER")
                .map(String::as_str),
            Some("有什么可以帮你？")
        );
        assert_eq!(
            map.get("POINTER_SERVER_WELCOME_TIP_TITLE")
                .map(String::as_str),
            Some("我是 Acme AI 助手")
        );
        assert_eq!(
            map.get("POINTER_SERVER_WELCOME_TIP_BODY")
                .map(String::as_str),
            Some("提交附件后自动处理")
        );
        assert_eq!(
            map.get("POINTER_SERVER_TURN_ELAPSED_ACTIVE")
                .map(String::as_str),
            Some("任务处理中")
        );
        assert_eq!(
            map.get("POINTER_SERVER_TURN_ELAPSED_DONE")
                .map(String::as_str),
            Some("任务已完成")
        );
        assert_eq!(
            map.get("POINTER_SERVER_BRAND_NAME").map(String::as_str),
            Some("Acme 助手")
        );
        assert_eq!(
            map.get("POINTER_SERVER_BRAND_ICON").map(String::as_str),
            Some("/branding/logo.png")
        );
    }

    #[test]
    fn toml_maps_forbid_session_user_id_in_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
forbid_session_user_id_in_terminal = true
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL")
                .map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn forbid_session_user_id_in_terminal_defaults_off() {
        let _guard = env_guard();
        std::env::remove_var("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL");
        assert!(!forbid_session_user_id_in_terminal());
        std::env::set_var("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL", "true");
        assert!(forbid_session_user_id_in_terminal());
        std::env::set_var("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL", "false");
        assert!(!forbid_session_user_id_in_terminal());
        std::env::remove_var("POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL");
    }

    #[test]
    fn toml_maps_trigger_plugin_hooks_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
trigger_plugin_hooks_enabled = true
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED")
                .map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn trigger_plugin_hooks_enabled_defaults_off() {
        let _guard = env_guard();
        std::env::remove_var("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED");
        assert!(!trigger_plugin_hooks_enabled());
        std::env::set_var("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED", "true");
        assert!(trigger_plugin_hooks_enabled());
        std::env::set_var("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED", "false");
        assert!(!trigger_plugin_hooks_enabled());
        std::env::remove_var("POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED");
    }

    #[test]
    fn toml_maps_sse_padding_periodic_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
sse_padding_enabled = true
sse_padding_bytes = 8192
sse_padding_periodic_bytes = 4096
sse_padding_interval_ms = 1500
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_SSE_PADDING_BYTES")
                .map(String::as_str),
            Some("8192")
        );
        assert_eq!(
            map.get("POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES")
                .map(String::as_str),
            Some("4096")
        );
        assert_eq!(
            map.get("POINTER_SERVER_SSE_PADDING_INTERVAL_MS")
                .map(String::as_str),
            Some("1500")
        );
    }

    #[test]
    fn sse_padding_periodic_bytes_falls_back_to_initial_bytes() {
        let _guard = env_guard();
        std::env::remove_var("POINTER_SERVER_SSE_PADDING_BYTES");
        std::env::remove_var("POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES");
        std::env::remove_var("POINTER_SERVER_SSE_PADDING_INTERVAL_MS");
        assert_eq!(sse_padding_bytes(), 10_240);
        assert_eq!(sse_padding_periodic_bytes(), 10_240);
        assert_eq!(sse_padding_interval_ms(), 3_000);

        std::env::set_var("POINTER_SERVER_SSE_PADDING_BYTES", "8192");
        assert_eq!(sse_padding_periodic_bytes(), 8192);
        std::env::set_var("POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES", "2048");
        assert_eq!(sse_padding_periodic_bytes(), 2048);
        std::env::set_var("POINTER_SERVER_SSE_PADDING_INTERVAL_MS", "0");
        assert_eq!(sse_padding_interval_ms(), 0);

        std::env::remove_var("POINTER_SERVER_SSE_PADDING_BYTES");
        std::env::remove_var("POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES");
        std::env::remove_var("POINTER_SERVER_SSE_PADDING_INTERVAL_MS");
    }

    #[test]
    fn toml_maps_cors_origins_to_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
cors_origins = ["http://localhost:1420", "http://127.0.0.1:1420"]
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_CORS_ORIGINS").map(String::as_str),
            Some("http://localhost:1420,http://127.0.0.1:1420")
        );
    }

    #[test]
    fn toml_omits_cors_origins_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(&cfg, "[server]\naddr = \"127.0.0.1:8787\"\n").unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert!(!map.contains_key("POINTER_SERVER_CORS_ORIGINS"));
    }

    #[test]
    fn cors_mode_defaults_disabled() {
        let _guard = env_guard();
        std::env::remove_var("POINTER_SERVER_CORS_ORIGINS");
        assert_eq!(cors_mode().unwrap(), CorsMode::Disabled);
        std::env::set_var("POINTER_SERVER_CORS_ORIGINS", "*");
        assert_eq!(cors_mode().unwrap(), CorsMode::MirrorAny);
        std::env::set_var(
            "POINTER_SERVER_CORS_ORIGINS",
            "http://localhost:1420, http://127.0.0.1:1420",
        );
        assert_eq!(
            cors_mode().unwrap(),
            CorsMode::Allowlist(vec![
                "http://localhost:1420".into(),
                "http://127.0.0.1:1420".into(),
            ])
        );
        std::env::set_var("POINTER_SERVER_CORS_ORIGINS", "*,http://localhost:1420");
        assert!(cors_mode().is_err());
        std::env::remove_var("POINTER_SERVER_CORS_ORIGINS");
    }

    #[test]
    fn toml_maps_sections_to_env_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[server]
addr = "0.0.0.0:9999"
static_dir = "dist"
skills_dir = "skills"

[pointer]
api_base = "https://api.example.com"
# 老配置残留：该键已删除，解析时忽略（无 deny_unknown_fields）
oauth_client_secret = "secret"

[env]
POINTER_WEB_SEARCH_MODEL = "gpt-4o-mini"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_SERVER_ADDR").map(String::as_str),
            Some("0.0.0.0:9999")
        );
        assert_eq!(
            map.get("POINTER_SERVER_STATIC_DIR").map(String::as_str),
            Some(dir.path().join("dist").to_str().unwrap())
        );
        assert_eq!(
            map.get("POINTER_SERVER_SKILLS_DIR").map(String::as_str),
            Some(dir.path().join("skills").to_str().unwrap())
        );
        assert_eq!(
            map.get("POINTER_API_BASE").map(String::as_str),
            Some("https://api.example.com")
        );
        // 共享密钥时代遗留的键：字段已删除，解析时忽略，不能悄悄又变成有效配置。
        assert!(
            !map.contains_key("POINTER_OAUTH_CLIENT_SECRET"),
            "oauth_client_secret 已移除，不应再映射成环境变量"
        );
        assert_eq!(
            map.get("POINTER_WEB_SEARCH_MODEL").map(String::as_str),
            Some("gpt-4o-mini")
        );
    }

    #[test]
    fn toml_accepts_legacy_openpointer_section() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[openpointer]
api_base = "https://legacy.example.com"
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_API_BASE").map(String::as_str),
            Some("https://legacy.example.com")
        );
    }

    #[test]
    fn apply_skips_existing_env() {
        let _guard = env_guard();
        let key = "POINTER_SERVER_CONFIG_TEST_ONLY";
        std::env::set_var(key, "from_env");
        let (applied, skipped) = apply_config_pairs(&[(key.to_string(), "from_file".to_string())]);
        assert!(applied.is_empty());
        assert_eq!(skipped, vec![key.to_string()]);
        assert_eq!(std::env::var(key).unwrap(), "from_env");
        std::env::remove_var(key);
    }

    #[test]
    fn apply_sets_missing_env() {
        let _guard = env_guard();
        let key = "POINTER_SERVER_CONFIG_TEST_ONLY";
        std::env::remove_var(key);
        let (applied, skipped) = apply_config_pairs(&[(key.to_string(), "from_file".to_string())]);
        assert_eq!(applied.len(), 1);
        assert!(skipped.is_empty());
        assert_eq!(std::env::var(key).unwrap(), "from_file");
        std::env::remove_var(key);
    }

    #[test]
    fn toml_ignores_legacy_llm_section() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[deployment]
mode = "standalone"

[llm]
active_provider = "qwen"

[llm.providers.qwen]
api_key = "sk-should-not-apply"
base_url = "https://example.invalid/v1"
name = "ignored"
models = ["ignored-model"]
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        let map: HashMap<_, _> = pairs.into_iter().collect();
        assert_eq!(
            map.get("POINTER_DEPLOYMENT_MODE").map(String::as_str),
            Some("standalone")
        );
        assert!(!map.contains_key("POINTER_LLM_ACTIVE_PROVIDER"));
        assert!(!map.values().any(|v| v.contains("sk-should-not-apply")));
    }

    #[test]
    fn toml_parses_llm_providers() {
        let parsed: ServerConfigToml = toml::from_str(
            r#"
[[llm_providers]]
id = "qwen"
name = "Qwen"
base_url = "https://example.invalid/v1"
api_key = "sk-test"
models = ["qwen3.5-plus", { name = "qwen3.5-max", max_tokens = 8192 }]

[[llm_providers]]
id = "local"
name = "Local"
baseUrl = "http://127.0.0.1:8000/v1"
apiKey = "sk-local"
models = ["local-model"]
"#,
        )
        .expect("parse llm_providers");
        assert_eq!(parsed.llm_providers.len(), 2);
        let first = &parsed.llm_providers[0];
        assert_eq!(first.template.id, "qwen");
        assert_eq!(first.template.name, "Qwen");
        assert_eq!(first.template.base_url, "https://example.invalid/v1");
        assert_eq!(first.api_key, "sk-test");
        assert_eq!(first.template.models.len(), 2);
        assert_eq!(first.template.models[1].name, "qwen3.5-max");
        assert_eq!(first.template.models[1].max_tokens, Some(8192));
        let second = &parsed.llm_providers[1];
        assert_eq!(second.template.base_url, "http://127.0.0.1:8000/v1");
        assert_eq!(second.api_key, "sk-local");
    }

    #[test]
    fn toml_parses_llm_providers_extra_body() {
        let parsed: ServerConfigToml = toml::from_str(
            r#"
[[llm_providers]]
id = "local"
name = "Local"
base_url = "http://127.0.0.1:8000/v1"
api_key = "sk-local"
models = ["Qwen3.6-27B-AWQ-INT4"]
extra_body = { repetition_penalty = 1.1, top_p = 0.8 }

[llm_providers.model_extra_body."Qwen3.6-27B-AWQ-INT4"]
top_p = 0.9

[[llm_providers]]
id = "empty"
name = "Empty"
base_url = "https://example.invalid/v1"
models = ["m"]
extra_body = {}
model_extra_body = { " m " = { top_p = 0.7 }, "" = { top_p = 0.5 } }
"#,
        )
        .expect("parse llm_providers extra_body");
        assert_eq!(parsed.llm_providers.len(), 2);

        let local = &parsed.llm_providers[0];
        let extra = local.extra_body.as_ref().expect("provider extra_body");
        assert_eq!(extra["repetition_penalty"], serde_json::json!(1.1));
        assert_eq!(extra["top_p"], serde_json::json!(0.8));
        let model_body = local
            .model_extra_body
            .get("Qwen3.6-27B-AWQ-INT4")
            .expect("model extra_body");
        assert_eq!(model_body["top_p"], serde_json::json!(0.9));

        let empty = &parsed.llm_providers[1];
        assert_eq!(empty.extra_body, Some(serde_json::json!({})));
        assert_eq!(empty.model_extra_body.len(), 2);
    }

    #[test]
    fn toml_llm_providers_do_not_emit_env_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.toml");
        std::fs::write(
            &cfg,
            r#"
[deployment]
mode = "standalone"

[[llm_providers]]
id = "qwen"
name = "Qwen"
base_url = "https://example.invalid/v1"
api_key = "sk-should-not-leak"
models = ["qwen3.5-plus"]
"#,
        )
        .unwrap();
        let pairs = parse_toml_file(&cfg, dir.path()).unwrap();
        assert!(pairs.iter().all(|(key, value)| {
            !key.contains("LLM_PROVIDER") && !value.contains("sk-should-not-leak")
        }));
    }

    #[test]
    fn runtime_tuning_defaults_when_section_absent() {
        // 只有别的段，没有 [server]：线程池 / 超时全部走默认值。
        let tuning = tuning_from_toml("[deployment]\nmode = \"standalone\"\n");
        assert_eq!(tuning, RuntimeTuning::default());
        assert_eq!(tuning.workers, 16);
        assert_eq!(tuning.blocking_threads, 64);
        assert_eq!(tuning.request_timeout_secs, 30);
    }

    #[test]
    fn runtime_tuning_reads_explicit_values() {
        let tuning = tuning_from_toml(
            r#"
[server]
workers = 4
blocking_threads = 128
request_timeout_secs = 7
"#,
        );
        assert_eq!(tuning.workers, 4);
        assert_eq!(tuning.blocking_threads, 128);
        assert_eq!(tuning.request_timeout_secs, 7);
    }

    /// 0 会让 tokio 的 Builder panic，配置写错必须回落默认值。
    #[test]
    fn runtime_tuning_falls_back_on_zero() {
        let tuning = tuning_from_toml(
            r#"
[server]
workers = 0
blocking_threads = 0
request_timeout_secs = 0
"#,
        );
        assert_eq!(tuning, RuntimeTuning::default());
    }

    /// 老 `.env` 形态没有这些字段：`parse_toml_file` 直接报错，调用方落回默认值。
    #[test]
    fn runtime_tuning_ignores_non_toml_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("pointer-server.env");
        std::fs::write(&cfg, "POINTER_SERVER_ADDR=0.0.0.0:9999\n").unwrap();
        assert!(parse_toml_file(&cfg, dir.path()).is_err());
    }

    fn tuning_from_toml(text: &str) -> RuntimeTuning {
        let parsed: ServerConfigToml = toml::from_str(text).expect("toml");
        RuntimeTuning::from_server_section(&parsed.server)
    }

    fn desktop_tuning_from_toml(text: &str) -> DesktopTuning {
        let parsed: ServerConfigToml = toml::from_str(text).expect("toml");
        DesktopTuning::from_server_section(&parsed.server)
    }

    fn sandbox_lifecycle_from_toml(text: &str) -> SandboxLifecycleTuning {
        let parsed: ServerConfigToml = toml::from_str(text).expect("toml");
        SandboxLifecycleTuning::from_server_section(&parsed.server)
    }

    /// 五个键的默认值：15 分钟 stop / 24 小时兜底强制线 / 90% 高压线 / 连续 3 次 /
    /// 70% 回收目标。
    #[test]
    fn sandbox_lifecycle_defaults_to_15min_90pct_3samples() {
        let tuning = sandbox_lifecycle_from_toml("[deployment]\nmode = \"standalone\"\n");
        assert_eq!(tuning, SandboxLifecycleTuning::default());
        assert_eq!(tuning.idle_stop_secs, 900);
        assert_eq!(tuning.force_stop_secs, DEFAULT_SANDBOX_FORCE_STOP_SECS);
        assert_eq!(tuning.force_stop_secs, 86400);
        assert_eq!(tuning.disk_high_water_percent, 90);
        assert_eq!(tuning.disk_high_water_samples, 3);
        assert_eq!(tuning.disk_reclaim_target_percent, 70);
    }

    /// 兜底强制线：显式值生效；**0 是有效值 = 关闭**（不能像 `idle_stop_secs`
    /// 那样把 0 当写错回落默认，否则永远关不掉这条兜底）。
    #[test]
    fn sandbox_force_stop_secs_zero_disables_instead_of_falling_back() {
        let explicit = sandbox_lifecycle_from_toml("[server]\nsandbox_force_stop_secs = 3600\n");
        assert_eq!(explicit.force_stop_secs, 3600);

        let disabled = sandbox_lifecycle_from_toml("[server]\nsandbox_force_stop_secs = 0\n");
        assert_eq!(disabled.force_stop_secs, 0, "0 = 关闭兜底，不是「0 秒立刻停」");

        let missing = sandbox_lifecycle_from_toml("[server]\nsandbox_idle_stop_secs = 600\n");
        assert_eq!(
            missing.force_stop_secs,
            DEFAULT_SANDBOX_FORCE_STOP_SECS,
            "缺省回落 24 小时"
        );
    }

    #[test]
    fn sandbox_lifecycle_reads_explicit_values() {
        let tuning = sandbox_lifecycle_from_toml(
            r#"
[server]
sandbox_idle_stop_secs = 600
sandbox_disk_high_water_percent = 85
sandbox_disk_high_water_samples = 5
sandbox_disk_reclaim_target_percent = 65
"#,
        );
        assert_eq!(tuning.idle_stop_secs, 600);
        assert_eq!(tuning.disk_high_water_percent, 85);
        assert_eq!(tuning.disk_high_water_samples, 5);
        assert_eq!(tuning.disk_reclaim_target_percent, 65);
    }

    /// 0 秒 stop 等于「立刻停掉所有容器」、0 次采样等于「超了就删」，
    /// 100 以上的百分比是不可能的——都按写错处理，落回默认值。
    #[test]
    fn sandbox_lifecycle_falls_back_on_invalid_values() {
        let tuning = sandbox_lifecycle_from_toml(
            r#"
[server]
sandbox_idle_stop_secs = 0
sandbox_disk_high_water_percent = 120
sandbox_disk_high_water_samples = 0
sandbox_disk_reclaim_target_percent = 0
"#,
        );
        assert_eq!(tuning, SandboxLifecycleTuning::default());
    }

    /// 回收目标配成 ≥ 高压线 → 回落默认 70（否则「删到目标以下」永远不成立，
    /// 每轮清理都会把所有已停止容器删光）。
    #[test]
    fn sandbox_lifecycle_reclaim_target_falls_back_when_not_below_high_water() {
        let equal = sandbox_lifecycle_from_toml(
            r#"
[server]
sandbox_disk_high_water_percent = 90
sandbox_disk_reclaim_target_percent = 90
"#,
        );
        assert_eq!(equal.disk_reclaim_target_percent, 70);

        let above = sandbox_lifecycle_from_toml(
            r#"
[server]
sandbox_disk_high_water_percent = 90
sandbox_disk_reclaim_target_percent = 95
"#,
        );
        assert_eq!(above.disk_reclaim_target_percent, 70);
        assert!(above.disk_reclaim_target_percent < above.disk_high_water_percent);
    }

    /// 高压线自己配到 ≤70 时，默认目标也不合格 → 夹到「高压线 − 1」，
    /// 保证「删到目标以下」这个条件可满足。
    #[test]
    fn sandbox_lifecycle_reclaim_target_clamped_below_low_high_water() {
        let tuning = sandbox_lifecycle_from_toml(
            r#"
[server]
sandbox_disk_high_water_percent = 60
"#,
        );
        assert_eq!(tuning.disk_reclaim_target_percent, 59);
    }

    /// 两个桌面通道键的默认值：20 / 60。
    #[test]
    fn desktop_tuning_defaults_to_20_60() {
        let tuning = desktop_tuning_from_toml("[deployment]\nmode = \"standalone\"\n");
        assert_eq!(tuning, DesktopTuning::default());
        assert_eq!(tuning.ws_keepalive_secs, 20);
        assert_eq!(tuning.ws_idle_close_secs, 60);
    }

    #[test]
    fn desktop_tuning_reads_explicit_values() {
        let tuning = desktop_tuning_from_toml(
            r#"
[server]
desktop_ws_keepalive_secs = 15
desktop_ws_idle_close_secs = 45
"#,
        );
        assert_eq!(tuning.ws_keepalive_secs, 15);
        assert_eq!(tuning.ws_idle_close_secs, 45);
    }

    /// `desktop_ws_keepalive_secs = 0` 是**有效值**（关闭保活），不能回落默认；
    /// 空闲判死的 0 是写错（0 秒判死 = 连上就断），必须回落默认值。
    #[test]
    fn desktop_tuning_zero_disables_keepalive_only() {
        let tuning = desktop_tuning_from_toml(
            r#"
[server]
desktop_ws_keepalive_secs = 0
desktop_ws_idle_close_secs = 0
"#,
        );
        assert_eq!(tuning.ws_keepalive_secs, 0, "0 = 关闭保活，是有效配置");
        assert_eq!(tuning.ws_idle_close_secs, 60, "0 判死无意义，回落默认");
    }

    /// 判死窗口必须大于保活周期；相等时第一次 Ping 与判死同时到点，必然误杀。
    #[test]
    fn desktop_tuning_idle_close_must_exceed_keepalive() {
        let clamped = desktop_tuning_from_toml(
            r#"
[server]
desktop_ws_keepalive_secs = 60
desktop_ws_idle_close_secs = 60
"#,
        );
        assert_eq!(clamped.ws_keepalive_secs, 60);
        assert_eq!(clamped.ws_idle_close_secs, 120);

        let normal = desktop_tuning_from_toml(
            r#"
[server]
desktop_ws_keepalive_secs = 20
desktop_ws_idle_close_secs = 60
"#,
        );
        assert_eq!(normal.ws_idle_close_secs, 60, "正常配置不调整");
    }
}

#[cfg(test)]
mod admin_account_tests {
    use super::*;

    #[test]
    fn matches_only_exact_non_empty_ids() {
        let list = vec!["alice".to_string(), " bob ".to_string()];
        assert!(admin_account_matches(&list, "alice"));
        assert!(admin_account_matches(&list, "  bob  "));
        assert!(!admin_account_matches(&list, "alice2"));
        assert!(!admin_account_matches(&list, ""));
        assert!(!admin_account_matches(&[], "alice"));
    }
}
