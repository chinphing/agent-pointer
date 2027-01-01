use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    middleware,
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::Stream;
use pointer_channels::{
    adapters::register_builtin_channels, adapters::weixin::qr_login::QrLoginState,
    config::OwnerId, gateway::ChannelGateway, monitor_supervisor::MonitorSupervisor,
    registration::ChannelRegistrationState, registry::ChannelRegistry,
};
use pointer_core::{
    agents::computer::capture_debug,
    agents::AgentDef,
    chat_service::AppState,
    chat_service::GlobalMcpView,
    dispatcher::{
        DeliverTarget, RunDispatcher, RunHandle, RunOutcome, TriggerMeta, TriggerRequest,
        TriggerSource,
    },
    models::{
        ChatMediaPreview, ComputerAnnotatedPreview, ComputerMonitor, Conversation,
        DebugSessionSettings, PlatformSettings, SendChatPayload, SkillDef, SkillImportResult,
        StreamEvent, ToolDef, WebEffectiveSettingsView,
    },
    platform_auth::PlatformSessionView,
    platform_config::apply_login_media_oss,
    plugins::manifest::McpServerDecl,
    plugins::registry::PluginView,
    provider::OpenAIProvider,
    skills::org_sync::{
        AvailableOrgSkill, OrgPluginPreview, OrgPluginView, OrgSkillInstallStatus,
    },
    storage,
    workspace_read::WorkspaceMediaBody,
};
mod access_host;
mod attachment_upload;
mod auth_doctor;
mod auth_pending;
mod auth_routes;
mod captcha;
mod captcha_glyphs;
mod channels;
mod client_ip;
mod sandbox_desktop;
mod system_settings;
mod web_session;

use web_session::WebSessionStore;

use channels::{
    approve_channel_pairing, channel_registration_status, channel_webhook,
    get_channel_global_settings, get_channel_webhook_url, get_channels_config,
    list_channel_pairing_pending, list_channels, start_channel_registration, start_weixin_login,
    update_channel_global_settings, update_channels, weixin_login_status,
};
use serde::Deserialize;
use system_settings::{
    get_trigger_plugin_hooks_enabled, set_trigger_plugin_hooks_enabled,
};
use tower_http::{
    compression::{
        predicate::{NotForContentType, Predicate, SizeAbove},
        CompressionLayer,
    },
    cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer},
};

#[derive(Deserialize)]
struct ConversationPreviewQuery {
    #[serde(rename = "conversationId")]
    conversation_id: String,
}

#[derive(Deserialize)]
struct WorkspacePathQuery {
    #[serde(rename = "workspaceRoot")]
    workspace_root: String,
    #[serde(default, rename = "relativePath")]
    relative_path: Option<String>,
    /// Optional porcelain status (e.g. `M.`, `MM`, `??`) for Git full-file review.
    #[serde(default)]
    status: Option<String>,
    /// 面板请求所属会话。缺失时按当前登录身份 + 部署档位解析执行环境。
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
}

/// 工作区 / Git 面板请求的执行环境：按会话解析并绑定。
///
/// 面板请求不是对话回合，线程上没有会话绑定，**不能**在 `workspace_read` 内部调
/// `effective_env()`（沙箱档位部署下会拿到 `DeniedEnv`，连 local 档位的 admin 都全挂）。
/// 这里统一在入口解析：`local` 档位绑 `LocalEnv`，沙箱档位绑该会话的沙箱。
fn bind_workspace_env(
    state: &ServerState,
    conversation_id: Option<&str>,
    workspace_root: &str,
) -> Result<pointer_core::env::session_env::WorkspaceRequestEnv, ApiError> {
    let id = conversation_id.map(str::trim).filter(|id| !id.is_empty());
    // 会话 id 是客户端可传的：先确认归属，否则普通用户传别人的 id
    // 就能以别人的身份读那份沙箱工作区。
    if let Some(id) = id {
        require_conversation_access(state, id)?;
    }
    // 档位按**会话归属**解析（与对话回合一致：`session_inner` 用的是会话行 uid）；
    // 行上没有 uid（历史 / IM / webhook 建的会话）时退回请求身份。
    let user = id
        .and_then(stored_conversation_user_id)
        .unwrap_or_else(|| platform_session_user_id(state));
    pointer_core::env::session_env::bind_workspace_request(
        id,
        Some(user.as_str()),
        std::path::Path::new(workspace_root),
    )
    .map_err(ApiError::from)
}

async fn list_workspace_directory(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<Json<Vec<pointer_core::workspace_read::WorkspaceEntry>>, ApiError> {
    require_platform_access(&state)?;
    let workspace_root = q.workspace_root.clone();
    let relative_path = q.relative_path.clone();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    // Docker/envd FS uses reqwest::blocking — must not run on the tokio worker.
    let entries = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::list_directory(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
            relative_path.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace list task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(Json(entries))
}

#[derive(Debug, Deserialize)]
struct WorkspaceSearchQuery {
    workspace_root: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    limit: Option<u32>,
    /// 面板请求所属会话（同 [`WorkspacePathQuery`]）。
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
}

async fn search_workspace_entries(
    State(state): State<ServerState>,
    Query(q): Query<WorkspaceSearchQuery>,
) -> Result<Json<Vec<pointer_core::workspace_read::WorkspaceEntry>>, ApiError> {
    require_platform_access(&state)?;
    let limit = q.limit.unwrap_or(80).clamp(1, 200) as usize;
    let workspace_root = q.workspace_root.clone();
    let query = q.query.clone();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    let entries = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::search_entries(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
            &query,
            limit,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace search task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(Json(entries))
}

async fn read_workspace_file(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<Json<pointer_core::workspace_read::WorkspaceFilePreview>, ApiError> {
    require_platform_access(&state)?;
    let workspace_root = q.workspace_root.clone();
    let relative_path = q.relative_path.clone().unwrap_or_default();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    // Blocking HTTP Range reads panic if run on the async worker (nested runtime drop).
    let preview = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::read_file(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
            &relative_path,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace read task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(Json(preview))
}

/// Stream workspace file bytes for inline image/PDF preview in the web UI.
///
/// 沙箱档位下 `resolve_file_for_media` 返回的是**环境内路径**（`/data/...`），
/// 宿主上没有这个文件，直接 `File::open` 必然失败——图片 / 视频预览就没了。
/// 所以先让核心层决定字节来源：local 恒等映射流式打开宿主路径，
/// 沙箱档位（docker / envd）一律经环境整段读进内存（有上限）。
async fn stream_workspace_file_media(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let relative_path = q.relative_path.as_deref().unwrap_or("");
    let (body, mime_type, file_name) = {
        let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &q.workspace_root)?;
        let media = pointer_core::workspace_read::resolve_file_for_media(
            env.env(),
            std::path::Path::new(&q.workspace_root),
            relative_path,
        )
        .map_err(ApiError::from)?;
        // 远端后端的读取走网络（阻塞），丢到阻塞线程池，别卡住 tokio worker。
        let env_arc = env.env_arc();
        let media_path = media.path.clone();
        let body = tokio::task::spawn_blocking(move || {
            pointer_core::workspace_read::media_body_for_streaming(
                env_arc.as_ref(),
                &media_path,
                pointer_core::workspace_read::WORKSPACE_MEDIA_INLINE_MAX_BYTES,
            )
        })
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("workspace media task failed: {e}")))?
        .map_err(ApiError::from)?;
        (body, media.mime_type, media.file_name)
    };
    log::info!(
        "workspace media stream source={} file={}",
        body.source_label(),
        file_name
    );
    match body {
        WorkspaceMediaBody::HostPath(path) => {
            stream_media_file_response(&path, &mime_type, &file_name, true).await
        }
        WorkspaceMediaBody::Inline(bytes) => {
            Ok(media_bytes_response(bytes, &mime_type, &file_name, true))
        }
    }
}

async fn delete_workspace_path(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    let workspace_root = q.workspace_root.clone();
    let relative_path = q.relative_path.clone().unwrap_or_default();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::delete_path(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
            &relative_path,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace delete task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_workspace_git_status(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<Json<pointer_core::workspace_read::GitStatusResponse>, ApiError> {
    require_platform_access(&state)?;
    let workspace_root = q.workspace_root.clone();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    let status = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::git_status_response(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace git status task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(Json(status))
}

async fn get_workspace_git_diff(
    State(state): State<ServerState>,
    Query(q): Query<WorkspacePathQuery>,
) -> Result<Json<pointer_core::workspace_read::GitDiff>, ApiError> {
    require_platform_access(&state)?;
    let workspace_root = q.workspace_root.clone();
    let relative_path = q.relative_path.clone().unwrap_or_default();
    let status = q.status.clone();
    let env = bind_workspace_env(&state, q.conversation_id.as_deref(), &workspace_root)?;
    let env_arc = env.env_arc();
    let diff = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_read::git_diff(
            env_arc.as_ref(),
            std::path::Path::new(&workspace_root),
            &relative_path,
            status.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace git diff task failed: {e}")))?
    .map_err(ApiError::from)?;
    drop(env);
    Ok(Json(diff))
}

#[derive(Debug, Deserialize)]
struct TurnFileDiffQuery {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(rename = "turnId")]
    turn_id: String,
    #[serde(rename = "workspaceRoot")]
    workspace_root: String,
    path: String,
}

async fn get_turn_file_diff(
    State(state): State<ServerState>,
    Query(q): Query<TurnFileDiffQuery>,
) -> Result<Json<pointer_core::turn_file_baseline::TurnFileDiff>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    let conversation_id = q.conversation_id.clone();
    let turn_id = q.turn_id.clone();
    let workspace_root = q.workspace_root.clone();
    let path = q.path.clone();
    let diff = tokio::task::spawn_blocking(move || {
        pointer_core::turn_file_baseline::turn_file_diff(
            &conversation_id,
            &turn_id,
            std::path::Path::new(&workspace_root),
            &path,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("turn file diff task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(diff))
}

#[derive(Debug, Deserialize)]
struct TurnFileChangesQuery {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    /// Comma-separated lead turn ids (page window; typically ≤8).
    #[serde(rename = "turnIds")]
    turn_ids: String,
}

async fn list_turn_file_changes(
    State(state): State<ServerState>,
    Query(q): Query<TurnFileChangesQuery>,
) -> Result<Json<Vec<pointer_core::turn_file_baseline::TurnFileChangesForTurn>>, ApiError> {
    require_platform_access(&state)?;
    let turn_ids: Vec<String> = q
        .turn_ids
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect();
    Ok(Json(
        pointer_core::turn_file_baseline::list_turn_file_changes(&q.conversation_id, &turn_ids)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveTurnFileChangesBody {
    conversation_id: String,
    turn_id: String,
    files: Vec<pointer_core::turn_file_baseline::TurnFileChangeEntry>,
}

async fn save_turn_file_changes(
    State(state): State<ServerState>,
    Json(body): Json<SaveTurnFileChangesBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    pointer_core::turn_file_baseline::save_turn_file_changes(
        &body.conversation_id,
        &body.turn_id,
        &body.files,
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}
use std::{
    collections::HashMap,
    convert::Infallible,
    env,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::broadcast;

/// Lifetime of a pending PKCE login entry. The user must complete the
/// browser OAuth flow within this window or the callback will reject it.
#[derive(Clone)]
pub(crate) struct ServerState {
    core: Arc<AppState>,
    /// Unified run dispatcher: the callable / event-triggered entry point.
    /// `POST /api/chat` and `POST /api/runs` (Phase 4) route through it.
    dispatcher: Arc<RunDispatcher>,
    events: broadcast::Sender<pointer_core::stream_broadcast::StreamBroadcastItem>,
    channel_gateway: Arc<ChannelGateway>,
    channel_monitors: Arc<MonitorSupervisor>,
    qr_login: Arc<QrLoginState>,
    registration: Arc<ChannelRegistrationState>,
    /// In-flight browser logins keyed by `state` (platform OAuth + configured providers).
    oauth_pending: Arc<auth_pending::PendingLogins>,
    /// Configured `[auth.providers.<id>]` entries, validated at startup.
    auth_providers: Arc<pointer_core::auth_provider::AuthProviderRegistry>,
    /// Per-browser platform OAuth sessions (cookie `pointer_web_session`).
    web_sessions: Arc<WebSessionStore>,
    /// Standalone login captcha challenges (in-memory, one-time).
    captcha_store: Arc<captcha::CaptchaStore>,
    /// Login-entry rate limiting + in-flight capacity (`[auth.rate_limit]`).
    login_limiter: Arc<pointer_core::auth_rate_limit::LoginRateLimiter>,
}

/// Entry point: expected failures (bad config, guard tripped) print one line
/// and exit non-zero — no `Error: …` + backtrace dump.
fn main() -> std::process::ExitCode {
    // 先按进程环境定型档位（可能是临时值：`.env` / `pointer-server.toml` 还没读）。
    // `load_server_config` 会在配置就绪后再定型一次（后者覆盖前者），所以这里
    // 的作用是保证「任何早于配置加载的读取都不会遇到未定型」——不依赖调用顺序。
    pointer_core::deployment_mode::init_from_env();
    pointer_core::logging::init_backtrace_defaults();
    // 进程级上下文：宿主资源的唯一来源（docs/zh-CN/design/session-environment-context.md 4.2）。
    pointer_core::host::init_process_ctx();
    match run_with_runtime() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            let text = format!("{err:#}");
            eprintln!("错误：{}", startup_error_headline(&text));
            eprintln!("详情：{text}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Explicit multi-thread runtime so worker stacks match multimodal LLM needs
/// (see [`pointer_core::logging::ASYNC_WORKER_STACK_BYTES`]).
///
/// 线程池规模与请求超时来自 `pointer-server.toml` 的 `[server]` 段
/// （`workers` / `blocking_threads` / `request_timeout_secs`，缺省 16 / 64 / 30）。
/// 默认 worker 数**不随 CPU 核数变化**：核数默认值在 2 核机器上只有 2 个 worker，
/// 被同步阻塞代码占死之后连 `/api/health` 都要排队几十秒。
fn run_with_runtime() -> anyhow::Result<()> {
    let stack = pointer_core::logging::async_worker_stack_bytes();
    let tuning = pointer_core::server_config::runtime_tuning();
    eprintln!(
        "pointer-server: tokio worker stack_size={stack} workers={} blocking_threads={} request_timeout={}s",
        tuning.workers, tuning.blocking_threads, tuning.request_timeout_secs
    );
    let rt = pointer_contract::runtime::build_multi_thread(
        pointer_contract::runtime::RuntimeTuning {
            workers: tuning.workers,
            blocking_threads: tuning.blocking_threads,
        },
        "pointer-worker",
        Some(stack),
    )
    .map_err(|e| anyhow::anyhow!("tokio runtime build failed: {e}"))?;
    rt.block_on(run())
}

/// One-line Chinese headline for the expected startup failures operators hit.
fn startup_error_headline(text: &str) -> &'static str {
    if text.contains("allow_in_managed") {
        "managed 模式下 local_password 需要显式 allow_in_managed = true"
    } else if text.contains("TOML") {
        "配置文件 pointer-server.toml 语法有误"
    } else if text.contains("is required for kind `oidc`") {
        "oidc provider 缺少 issuer"
    } else if text.contains("public_url") {
        "public_url 未配置或不是合法地址"
    } else if text.contains("address already in use") || text.contains("AddrInUse") {
        "监听端口已被占用"
    } else {
        "服务启动失败"
    }
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // `auth doctor`: read-only preflight for browser login (config → providers →
    // callbacks → optional network). Prints 项 → 结论 → 修复建议, exits 1 on FAIL.
    if args.get(1).map(String::as_str) == Some("auth")
        && args.get(2).map(String::as_str) == Some("doctor")
    {
        let mut network = false;
        let mut exchange = false;
        let mut i = 3;
        while i < args.len() {
            match args[i].as_str() {
                "--network" => network = true,
                "--exchange" => exchange = true,
                "--config" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --config requires a path");
                        std::process::exit(1);
                    }
                    std::env::set_var("POINTER_SERVER_CONFIG", &args[i]);
                }
                other => {
                    eprintln!("error: unexpected argument {other}");
                    std::process::exit(1);
                }
            }
            i += 1;
        }
        let report = auth_doctor::run_from_environment(network, exchange).await;
        print!("{}", report.render());
        std::process::exit(if report.failed() { 1 } else { 0 });
    }

    // --hash-password: print password_hmac for [auth.local] (needs hmac_secret).
    // Usage: pointer-server --hash-password [--secret SECRET] [PASSWORD]
    // If PASSWORD omitted, read one line from stdin.
    if let Some(idx) = args.iter().position(|a| a == "--hash-password") {
        let mut secret = std::env::var("POINTER_SERVER_AUTH_HMAC_SECRET").unwrap_or_default();
        let mut password = String::new();
        let mut i = idx + 1;
        while i < args.len() {
            if args[i] == "--secret" {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --secret requires a value");
                    std::process::exit(1);
                }
                secret = args[i].clone();
            } else if password.is_empty() && !args[i].starts_with('-') {
                password = args[i].clone();
            } else {
                eprintln!("error: unexpected argument {}", args[i]);
                std::process::exit(1);
            }
            i += 1;
        }
        if secret.trim().is_empty() {
            // Try loading config so hmac_secret from TOML is available.
            let _ = pointer_core::server_config::load_server_config();
            secret = std::env::var("POINTER_SERVER_AUTH_HMAC_SECRET").unwrap_or_default();
        }
        if secret.trim().is_empty() {
            eprintln!(
                "error: hmac_secret required (pass --secret, set POINTER_SERVER_AUTH_HMAC_SECRET, \
                 or configure [auth.local].hmac_secret in pointer-server.toml)"
            );
            std::process::exit(1);
        }
        if password.is_empty() {
            use std::io::Read;
            let mut buf = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("error: failed to read password from stdin: {e}");
                std::process::exit(1);
            }
            password = buf.trim_end_matches(['\r', '\n']).to_string();
        }
        if password.is_empty() {
            eprintln!("error: empty password");
            std::process::exit(1);
        }
        let digest = pointer_core::local_auth::hmac_sha256_hex(secret.trim(), &password);
        println!("password_hmac = \"{digest}\"");
        return Ok(());
    }

    // --mint-sso-ticket: print a short-lived ticket for a `token_lookup` provider.
    // Usage: pointer-server --mint-sso-ticket --sub USER_ID [--name NICK] [--ttl SECS]
    //        [--secret SECRET] [--audience AUD]
    if let Some(idx) = args.iter().position(|a| a == "--mint-sso-ticket") {
        let _ = pointer_core::server_config::load_server_config();
        let mut secret = std::env::var("POINTER_SERVER_SSO_SECRET").unwrap_or_default();
        let mut audience = std::env::var("POINTER_SERVER_SSO_AUDIENCE").unwrap_or_default();
        let mut sub = String::new();
        let mut name: Option<String> = None;
        let mut ttl: i64 = 120;
        let mut i = idx + 1;
        while i < args.len() {
            match args[i].as_str() {
                "--secret" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --secret requires a value");
                        std::process::exit(1);
                    }
                    secret = args[i].clone();
                }
                "--audience" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --audience requires a value");
                        std::process::exit(1);
                    }
                    audience = args[i].clone();
                }
                "--sub" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --sub requires a value");
                        std::process::exit(1);
                    }
                    sub = args[i].clone();
                }
                "--name" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --name requires a value");
                        std::process::exit(1);
                    }
                    name = Some(args[i].clone());
                }
                "--ttl" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("error: --ttl requires a value");
                        std::process::exit(1);
                    }
                    ttl = args[i].parse().unwrap_or(120);
                }
                other => {
                    eprintln!("error: unexpected argument {other}");
                    std::process::exit(1);
                }
            }
            i += 1;
        }
        if secret.trim().is_empty() || audience.trim().is_empty() || sub.trim().is_empty() {
            eprintln!(
                "error: --mint-sso-ticket requires --sub and secret/audience \
                 (--secret/--audience or POINTER_SERVER_SSO_SECRET / POINTER_SERVER_SSO_AUDIENCE)"
            );
            std::process::exit(1);
        }
        let now = chrono::Utc::now().timestamp();
        match pointer_core::auth_provider::mint_signed_ticket(
            secret.trim(),
            audience.trim(),
            sub.trim(),
            name.as_deref(),
            ttl,
            now,
        ) {
            Ok(ticket) => {
                println!("{ticket}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        }
    }

    // --machine-id / --machine-id-json: print binding material and exit (no config/license needed)
    if args.iter().any(|a| a == "--machine-id-json") {
        match pointer_core::license::current_machine_identity() {
            Ok(view) => {
                println!("{}", serde_json::to_string_pretty(&view)?);
                return Ok(());
            }
            Err(e) => {
                eprintln!("error: failed to read machine identity: {e}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--machine-id") {
        match pointer_core::license::current_machine_id() {
            Ok(id) => {
                println!("{}", id);
                return Ok(());
            }
            Err(e) => {
                eprintln!("error: failed to read machine id: {e}");
                std::process::exit(1);
            }
        }
    }

    let loaded_config = pointer_core::server_config::load_server_config()?;

    const DEFAULT_LOG_FILTER: &str =
        "warn,pointer_core=info,pointer_server=info,pointer_channels=info";
    let log_dir = pointer_core::logging::desktop_log_dir();
    if let Err(err) = pointer_core::logging::init_runtime_logging(&log_dir, DEFAULT_LOG_FILTER) {
        eprintln!(
            "pointer-server: file logging unavailable ({err}); stderr-only. log_dir={}",
            log_dir.display()
        );
        pointer_core::logging::init_stderr_only_logging(DEFAULT_LOG_FILTER);
        pointer_core::logging::install_panic_hook();
    }
    if let Some(result) = loaded_config {
        log::info!("pointer-server: config file {}", result.path.display());
    }
    pointer_core::license::validate_license_at_startup()?;
    // 执行环境配置在启动时一次性校验：把实际会用到的档位各解析一次
    // （档位/后端自洽、envd 必须配 sandbox_url），配错在这里就退出，
    // 不留到运行时变成「助手消息异常」。
    let provider_config = pointer_core::env::provider::ProviderConfig::from_env()?;
    provider_config.validate_deployment()?;
    if provider_config.may_use_local_tier()
        && !pointer_core::agents::computer::screen::host_display_available()
    {
        log::warn!(
            "environment: local tier may be used but host display unavailable: {}; computer desktop operations will fail; hint: container deployments should set environment.admin_tier=inherit or accounts.<uid>=desktop",
            pointer_core::agents::computer::screen::host_display_probe_error().unwrap_or("unknown")
        );
    }
    // 启动清理：只收掉上次进程留下的已退出 / 没起来的沙箱容器（`exited` / `created`）。
    // 仍在 running 的容器必须保留——服务端重启要复用，销毁会把用户状态全丢掉。
    // 清理失败只告警（`cleanup_docker_orphans` 内部吞掉错误），不阻塞启动。
    if provider_config.uses_docker_backend() {
        pointer_core::env::session_env::cleanup_docker_orphans();
    }
    pointer_core::tls::ensure_rustls_crypto_provider();

    // 服务端作用域插件目录启动校验：必须是绝对路径、不能落在用户树内、
    // PostUserLogin 命令脚本必须存在且可执行。配错在这里退出，而不是等到
    // 某个用户登录后才发现登录后钩子根本没跑。
    match pointer_core::plugins::server_plugins_dir() {
        Ok(dir) => pointer_core::login_hooks::validate_server_plugins_dir(&dir)?,
        Err(err) => log::warn!("plugins: 服务端插件目录不可用: {err:#}"),
    }

    if let Err(err) = pointer_core::skills::external::install_deploy_bundled_skills() {
        log::warn!("bundled skills install failed: {err:#}");
    }
    if let Err(err) = pointer_core::connectors::registry::install_deploy_bundled_connectors() {
        log::warn!("bundled system connectors install failed: {err:#}");
    }

    storage::set_platform_auth_persist_enabled(false);
    if pointer_core::deployment_mode::is_standalone() {
        log::info!(
            "pointer-server: standalone mode — local password/SSO auth + config-injected LLM keys"
        );
        pointer_core::local_auth::warn_if_deprecated_admin_token_configured();
        if !pointer_core::local_auth::local_password_auth_configured() {
            log::warn!(
                "pointer-server: standalone password auth incomplete — set [auth.local] username, \
                 password_hmac, and hmac_secret (or matching POINTER_SERVER_ADMIN_* env vars)"
            );
        }
    } else {
        log::info!(
            "pointer-server: web mode — auth.dat persistence disabled; per-browser cookie sessions"
        );
    }

    let core = Arc::new(AppState::try_new()?);
    if pointer_core::deployment_mode::is_standalone() {
        let configured = pointer_core::server_config::configured_llm_providers();
        if !configured.is_empty() {
            let mut platform = core.platform_config.write();
            pointer_core::platform_config::apply_configured_llm_providers(
                &mut platform,
                &configured,
            );
            let count = platform
                .providers
                .iter()
                .filter(|provider| provider.source.as_deref() == Some("platform"))
                .count();
            log::info!(
                "pointer-server: loaded {count} LLM provider(s) from [[llm_providers]]"
            );
        }
    }
    // 启动兜底（统一入口）：把已启用普通插件的技能合并进 general 启用列表（专家技能只走召唤）。
    if let Err(e) = core.init_launch() {
        log::warn!("plugin skill reconcile at startup failed: {e:#}");
    }
    core.start_background_tasks();
    let web_sessions = Arc::new(WebSessionStore::default());
    // 平台访问令牌续期：浏览器会话开着一小时不动，access token 到期后每个请求都会先撞 401。
    // 后台每 60s 续一次即将过期的会话；本地档位 / 未登录 / local 会话都不触发。
    web_session::spawn_session_keeper(web_sessions.clone());
    log::info!("server: web session keeper enabled (every 60s)");
    match resolve_server_public_url() {
        Some(url) => log::info!("platform_auth: server public url = {url}"),
        None => {
            if pointer_core::deployment_mode::is_standalone() {
                log::warn!(
                    "platform_auth: POINTER_SERVER_PUBLIC_URL not configured (standalone); \
                     OAuth routes disabled, use username/password via POST /api/auth/login/start?provider=local_password"
                );
            } else {
                log::warn!(
                    "platform_auth: POINTER_SERVER_PUBLIC_URL not configured; \
                     /api/auth/login/start will return 500 until set in pointer-server.toml [server].public_url"
                );
            }
        }
    }
    if !pointer_core::deployment_mode::is_standalone() {
        pointer_core::server_access::validate_server_access_at_startup(
            resolve_server_public_url().as_deref(),
        )?;
    }
    // Larger buffer: weak clients / high-frequency tool output lag the SSE
    // consumer; when the ring overflows we emit `resync` (see chat_stream).
    let (events, _) =
        broadcast::channel::<pointer_core::stream_broadcast::StreamBroadcastItem>(4096);
    // Bridge global stream_broadcast -> server events so the SSE endpoint
    // (`GET /api/chat/:id/stream`) keeps working regardless of who calls
    // `run_chat`. The dispatcher calls `run_chat`, which emits via
    // `publish_stream` -> this callback -> `events`.
    {
        let ev_tx = events.clone();
        pointer_core::stream_broadcast::subscribe_stream(Arc::new(move |item| {
            // No subscribers -> send fails; ignore (matches existing behavior).
            let _ = ev_tx.send(item);
        }));
    }
    match capture_debug::purge_computer_captures_older_than_days(
        capture_debug::CAPTURE_RETENTION_DAYS,
    ) {
        Ok(removed) if removed > 0 => {
            let _ = events.send(pointer_core::stream_broadcast::StreamBroadcastItem {
                conversation_id: None,
                session_user_id: None,
                event: StreamEvent::UiToast {
                    conversation_id: String::new(),
                    message: "截图过期已清理".into(),
                    level: "warning".into(),
                },
            });
        }
        Ok(_) => {}
        Err(e) => log::warn!("computer capture purge failed: {e}"),
    }
    let mut channel_registry = ChannelRegistry::new();
    register_builtin_channels(&mut channel_registry);
    let channel_gateway = Arc::new(ChannelGateway::new(core.clone(), channel_registry)?);
    pointer_channels::install_channel_outbound_bridge(channel_gateway.clone(), core.tools.clone());
    let channel_monitors = Arc::new(MonitorSupervisor::new());
    channel_monitors.start(channel_gateway.clone());
    let registration = Arc::new(ChannelRegistrationState::with_completion(
        channel_gateway.clone(),
        channel_monitors.clone(),
    ));

    // Validate `[auth.providers.<id>]` once at startup: a typo should stop the
    // server here instead of surfacing when someone clicks the login button.
    let auth_providers = pointer_core::server_config::auth_provider_registry()?;
    if auth_providers.is_empty() {
        log::info!("pointer-server: no [auth.providers] configured");
    } else {
        let ids: Vec<&str> = auth_providers.enabled().map(|(id, _)| id).collect();
        log::info!(
            "pointer-server: auth providers enabled [{}]",
            ids.join(", ")
        );
    }

    // 清理上次进程遗留的分片上传临时文件（正常完成的会自行删除）。
    match tokio::task::spawn_blocking(|| {
        attachment_upload::cleanup_stale(
            &attachment_upload::temp_root(),
            std::time::Duration::from_secs(24 * 60 * 60),
        )
    })
    .await
    {
        Ok(Ok(removed)) if removed > 0 => {
            log::info!("server: removed {removed} stale attachment upload temp files");
        }
        Ok(Err(err)) => log::warn!("server: attachment upload temp cleanup failed: {err:#}"),
        Err(err) => log::warn!("server: attachment upload temp cleanup task failed: {err}"),
        _ => {}
    }

    let state = ServerState {
        core: core.clone(),
        dispatcher: Arc::new(core.build_dispatcher_with_extra_finished_hooks(vec![
            std::sync::Arc::new(pointer_channels::im_deliver_hook::ImDeliverHook::new(
                channel_gateway.clone(),
            )),
        ])),
        events,
        channel_gateway,
        channel_monitors,
        qr_login: Arc::new(QrLoginState::new()),
        registration,
        oauth_pending: Arc::new(auth_pending::PendingLogins::default()),
        auth_providers: Arc::new(auth_providers),
        web_sessions: web_sessions.clone(),
        captcha_store: Arc::new(captcha::CaptchaStore::default()),
        login_limiter: Arc::new(pointer_core::auth_rate_limit::LoginRateLimiter::new(
            pointer_core::server_config::auth_rate_limit(),
        )),
    };

    // Phase 5: start the cron scheduler. The server (web host) enables it by
    // default in every deployment mode. `POINTER_SCHEDULER_ENABLED=0` / `false`
    // explicitly disables it; `=1` / `true` forces it on.
    let scheduler_enabled = env::var("POINTER_SCHEDULER_ENABLED")
        .map(|v| v != "0" && v.to_ascii_lowercase() != "false")
        .unwrap_or(true);
    if scheduler_enabled {
        let _scheduler = pointer_core::scheduler::Scheduler::start(
            pointer_core::scheduler::Scheduler::new(state.core.clone(), state.dispatcher.clone()),
        );
        log::info!("server: cron scheduler enabled (ticker started)");
    } else {
        log::info!("server: cron scheduler disabled by POINTER_SCHEDULER_ENABLED");
    }

    // 空闲清扫：docker 后端下每 5 分钟跑一次。
    // 阶段一「先停」：没回合、没终端、空闲超 `sandbox_idle_stop_secs`（默认 15 分钟）
    // 的用户容器 `docker stop`——容器与容器层都留着，用户回来时 `docker start` 秒级恢复。
    // 阶段二「磁盘压力才删」：磁盘连续 N 次采样超高压线，才按最久未用删**已停止**的容器，
    // 且删到回收目标（`sandbox_disk_reclaim_target_percent`，默认 70%）以下才停手。
    // 每轮固定打一行 `sandbox sweep: ...` 汇总（无动作 / 读不到磁盘也照打）。
    // 用户再也不回来时，访问时的懒淘汰永远不会触发——必须有后台兜底。
    // 不挂 cron scheduler：那个可以被 `POINTER_SCHEDULER_ENABLED` 关掉，容器回收不能跟着关。
    if provider_config.uses_docker_backend() {
        tokio::spawn(async {
            // 首次延后一个周期：启动瞬间正在建 / 收养的容器还没进缓存，
            // 立刻清扫会把它们当成「重启前遗留」删掉。
            let mut ticker = tokio::time::interval_at(
                tokio::time::Instant::now() + std::time::Duration::from_secs(5 * 60),
                std::time::Duration::from_secs(5 * 60),
            );
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                // 清扫里是阻塞的 docker 调用（单条上限 30s），不能占住 reactor。
                let swept = tokio::task::spawn_blocking(|| {
                    pointer_core::env::session_env::sweep_idle_docker();
                })
                .await;
                if let Err(error) = swept {
                    log::warn!("server: idle sandbox sweep task failed: {error}");
                }
            }
        });
        log::info!("server: idle sandbox sweeper enabled (every 5 min)");
    }

    let app = Router::new()
        .route("/api/health", get(|| async { "ok" }))
        .route("/api/workspace/directory", get(list_workspace_directory))
        .route("/api/workspace/search", get(search_workspace_entries))
        .route("/api/workspace/file", get(read_workspace_file))
        .route("/api/workspace/path", delete(delete_workspace_path))
        // 容器桌面：端点查询 + 同源 WebSocket 代理（容器端口只在服务端出现）。
        .route(
            "/api/sandbox/desktop",
            get(sandbox_desktop::get_sandbox_desktop),
        )
        .route(
            "/api/sandbox/desktop/active",
            post(sandbox_desktop::set_sandbox_desktop_active),
        )
        // 剪贴板：RFB 只有 Latin-1，中文必须由服务端在容器里走 xclip。
        .route(
            "/api/sandbox/desktop/clipboard",
            get(sandbox_desktop::get_sandbox_clipboard)
                .post(sandbox_desktop::set_sandbox_clipboard),
        )
        // 改桌面尺寸：服务端在容器里跑 `xrandr --fb`，x11vnc 把新尺寸广播给 noVNC。
        .route(
            "/api/sandbox/desktop/size",
            post(sandbox_desktop::set_sandbox_desktop_size),
        )
        .route("/api/workspace/git/status", get(get_workspace_git_status))
        .route("/api/workspace/git/diff", get(get_workspace_git_diff))
        .route("/api/workspace/turn-file-diff", get(get_turn_file_diff))
        .route(
            "/api/workspace/turn-file-changes",
            get(list_turn_file_changes).post(save_turn_file_changes),
        )
        .route("/api/version", get(api_version))
        .route("/api/ready", get(api_ready))
        .route("/api/platform/session", get(get_platform_session))
        .route("/api/platform/me", get(get_platform_me))
        .route("/api/token-usage", get(list_token_usage))
        .route("/api/auth/mode", get(auth_routes::auth_mode))
        .route("/api/auth/providers", get(auth_routes::list_providers))
        .route("/api/auth/login/start", post(auth_routes::start_login))
        .route("/api/auth/login/finish", post(auth_routes::finish_login))
        .route(
            "/api/auth/callback/:provider",
            get(auth_routes::provider_callback),
        )
        .route("/api/auth/logout", post(platform_logout))
        .route("/api/auth/refresh", post(refresh_platform_session))
        .route("/api/license/status", get(auth_routes::license_status))
        .route("/api/license/reload", post(auth_routes::license_reload))
        .route("/api/settings", get(get_settings))
        .route(
            "/api/debug-session-settings",
            put(update_debug_session_settings),
        )
        .route("/api/user-settings", put(update_user_settings))
        .route("/api/platform-settings", put(update_platform_settings))
        .route("/api/key", post(set_api_key).delete(clear_api_key))
        .route("/api/test-connection", post(test_connection))
        .route("/api/skills", get(list_skills).post(import_skill_zip))
        .route("/api/skills/reload-meta", post(reload_skill_meta))
        .route("/api/skills/available", get(list_available_skills))
        .route("/api/skills/install-status", post(org_skill_install_status))
        .route("/api/skills/detail", post(skill_detail_content))
        .route(
            "/api/skills/available/:slug/avatar",
            get(skill_org_avatar),
        )
        .route("/api/skills/:skill_id/avatar", get(skill_avatar))
        .route("/api/org/refresh", post(refresh_org_catalog))
        .route("/api/org/recommendations", get(get_org_recommendations))
        .route("/api/skills/effective", get(get_effective_skill_ids))
        .route("/api/skills/external-probe", get(probe_external_skills))
        .route("/api/skills/import-external", post(import_external_skills))
        .route(
            "/api/skills/external-probe/dismiss",
            post(dismiss_external_skills_prompt),
        )
        .route("/api/plugins", get(list_plugins).post(import_plugin))
        .route("/api/plugins/import-zip", post(import_plugin_zip))
        .route("/api/plugins/discover", post(discover_plugins))
        .route("/api/plugins/org", get(list_org_plugins))
        .route("/api/plugins/org/:slug/preview", get(preview_org_plugin))
        .route("/api/plugins/org/:slug/install", post(install_org_plugin))
        .route("/api/plugins/:plugin_id/avatar", get(plugin_avatar))
        .route("/api/plugins/org/:slug/avatar", get(org_plugin_avatar))
        .route("/api/plugins/:plugin_id/enable", post(enable_plugin))
        .route("/api/plugins/:plugin_id/disable", post(disable_plugin))
        .route("/api/plugins/:plugin_id/uninstall", post(uninstall_plugin))
        .route("/api/plugins/external-probe", get(probe_external_plugins))
        .route("/api/plugins/import-external", post(import_external_plugin))
        .route("/api/connectors", get(list_connectors))
        .route("/api/connectors/:connector_id", get(get_connector))
        .route("/api/connectors/rescan", post(rescan_connectors))
        .route("/api/connectors/market", get(list_connector_market))
        .route(
            "/api/connectors/market/:slug/install",
            post(install_connector_market),
        )
        .route(
            "/api/connectors/market/:slug/avatar",
            get(connector_market_avatar),
        )
        .route(
            "/api/connectors/import-local",
            post(import_local_connector),
        )
        .route(
            "/api/connectors/:connector_id/avatar",
            get(connector_avatar),
        )
        .route(
            "/api/connectors/:connector_id/enable",
            post(enable_connector),
        )
        .route(
            "/api/connectors/:connector_id/disable",
            post(disable_connector),
        )
        .route(
            "/api/connectors/:connector_id/unbind",
            post(unbind_connector),
        )
        .route(
            "/api/connectors/:connector_id/authorize",
            post(authorize_connector),
        )
        .route(
            "/api/connectors/:connector_id/token",
            post(save_connector_token).delete(clear_connector_token),
        )
        .route(
            "/api/connectors/:connector_id/cli/status",
            post(connector_cli_status),
        )
        .route(
            "/api/connectors/:connector_id/cli/install",
            post(connector_cli_install),
        )
        .route(
            "/api/connectors/:connector_id/cli/auth",
            post(connector_cli_auth),
        )
        .route(
            "/api/connectors/:connector_id/cli/auth/cancel",
            post(connector_cli_auth_cancel),
        )
        .route(
            "/api/connectors/:connector_id/cli/install/cancel",
            post(connector_cli_install_cancel),
        )
        .route(
            "/api/connectors/:connector_id/cli/logout",
            post(connector_cli_logout),
        )
        .route("/api/mcp", get(list_global_mcp).put(save_global_mcp))
        .route("/api/mcp/reload", post(reload_global_mcp))
        .route("/api/mcp/restart", post(restart_global_mcp))
        .route("/api/tools", get(list_tools))
        .route("/api/agents", get(list_agents))
        .route("/api/task-board/snapshot", get(get_task_board_snapshot))
        .route(
            "/api/computer/annotated-preview",
            get(preview_computer_annotated_screen),
        )
        .route(
            "/api/computer/round-screen-preview",
            get(preview_computer_round_screen),
        )
        .route("/api/computer/locate", post(locate_element_endpoint))
        .route("/api/computer/monitors", get(list_computer_monitors))
        .route(
            "/api/computer/monitor",
            post(set_computer_conversation_monitor),
        )
        .route(
            "/api/computer/monitor-pick/:conversation_id/confirm",
            post(confirm_computer_monitor_pick),
        )
        .route(
            "/api/computer/monitor-pick/:conversation_id/cancel",
            post(cancel_computer_monitor_pick),
        )
        .route("/api/conversations", get(load_conversations))
        .route(
            "/api/conversations/:conversation_id",
            delete(delete_conversation_handler),
        )
        .route(
            "/api/conversations/:conversation_id/meta",
            get(load_conversation_meta_handler),
        )
        .route(
            "/api/conversations/:conversation_id/summons",
            get(get_conversation_summons).put(set_conversation_summons),
        )
        .route(
            "/api/conversations/meta",
            get(load_conversation_metas).put(save_conversation_meta),
        )
        .route("/api/projects/sidebar", get(load_sidebar_projects))
        .route("/api/projects", get(load_projects).post(create_project))
        .route("/api/workspace/policy", get(workspace_policy))
        .route(
            "/api/workspace/dirs",
            get(workspace_list_dirs).post(workspace_create_dir),
        )
        .route("/api/workspace/select", post(workspace_select))
        .route("/api/worktrees", post(create_worktree))
        .route("/api/worktrees/inspect", get(inspect_worktree))
        .route(
            "/api/projects/:project_id",
            get(load_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route(
            "/api/projects/:project_id/conversations",
            get(load_project_conversation_metas),
        )
        .route(
            "/api/conversations/search",
            get(search_conversations_handler),
        )
        .route(
            "/api/conversations/:conversation_id/search-matches",
            get(list_conversation_search_matches_handler),
        )
        .route(
            "/api/conversations/:conversation_id/outline",
            get(list_conversation_outline_handler),
        )
        .route(
            "/api/conversations/:conversation_id/messages/:message_id/milestone",
            post(set_message_milestone_handler),
        )
        .route(
            "/api/conversations/:conversation_id/messages/:message_id",
            get(load_conversation_message_handler),
        )
        .route(
            "/api/conversations/:conversation_id/messages",
            get(load_conversation_messages_handler),
        )
        .route(
            "/api/conversations/:conversation_id/scoped-messages",
            get(load_scoped_sub_messages_handler),
        )
        .route(
            "/api/conversations/:conversation_id/messages/append",
            post(append_conversation_messages),
        )
        .route(
            "/api/conversations/:conversation_id/messages/delete",
            post(delete_conversation_messages),
        )
        .route(
            "/api/chat/save-attachment",
            post(save_chat_attachment).layer(DefaultBodyLimit::max(
                pointer_core::models::attachment_upload_http_body_limit(),
            )),
        )
        .route(
            "/api/chat/upload-video-oss",
            post(upload_composer_video_oss),
        )
        .route("/api/chat", post(send_chat))
        .route("/api/console/sessions", post(create_console_session))
        .route(
            "/api/console/sessions/:session_id",
            delete(close_console_session),
        )
        .route(
            "/api/console/sessions/:session_id/input",
            post(write_console_session),
        )
        .route(
            "/api/console/sessions/:session_id/resize",
            post(resize_console_session),
        )
        .route("/api/chat/:conversation_id/cancel", post(cancel_chat))
        .route(
            "/api/chat/:conversation_id/cancel-jobs",
            post(cancel_background_jobs),
        )
        .route(
            "/api/chat/:conversation_id/abort-terminal",
            post(abort_terminal_command),
        )
        // Phase 4: unified callable / event-triggered HTTP surface.
        // `POST /api/runs` accepts a TriggerRequest and returns a RunHandle;
        // `GET /api/runs/:id/events` streams AgentEvents (SSE); cancel via
        // `POST /api/runs/:id/cancel`. Generic webhook ingress lives at
        // `POST /api/webhooks/:src` (Bearer auth).
        .route("/api/runs", post(create_run))
        .route("/api/runs/:run_id", get(get_run))
        .route("/api/runs/:run_id/cancel", post(cancel_run))
        .route("/api/dispatcher/queue", get(get_dispatcher_queue_snapshot))
        .route(
            "/api/webhooks/:src/upload",
            post(webhook_upload).layer(DefaultBodyLimit::max(
                pointer_core::webhook_attachment::MAX_WEBHOOK_UPLOAD_BYTES + 1024,
            )),
        )
        .route("/api/webhooks/:src", post(webhook_ingress))
        .route("/api/webhooks/:src/runs/:run_id", get(get_webhook_run))
        .route(
            "/api/webhooks/config",
            get(get_webhook_config).post(set_webhook_source_token),
        )
        .route(
            "/api/webhooks/config/legacy",
            axum::routing::delete(clear_webhook_legacy_token),
        )
        .route(
            "/api/webhooks/config/:src/token",
            get(reveal_webhook_source_token),
        )
        .route(
            "/api/webhooks/config/:src",
            axum::routing::patch(patch_webhook_source).delete(clear_webhook_source_token),
        )
        // Phase 5: cron job management for the scheduler.
        .route("/api/cron-jobs", get(list_cron_jobs).post(create_cron_job))
        .route(
            "/api/cron-jobs/delivery-targets",
            get(list_cron_delivery_targets),
        )
        .route(
            "/api/cron-jobs/:job_id",
            axum::routing::patch(update_cron_job).delete(delete_cron_job),
        )
        .route("/api/tools/:tool_call_id/approve", post(approve_tool_call))
        .route("/api/tools/:tool_call_id/ask-user", post(submit_ask_user))
        .route(
            "/api/terminal-input/:request_id/submit",
            post(submit_terminal_input),
        )
        .route(
            "/api/terminal-input/:request_id/dismiss",
            post(dismiss_terminal_input),
        )
        .route(
            "/webhooks/:channel/:token",
            post(channel_webhook).get(channel_webhook),
        )
        .route("/api/channels", get(list_channels).put(update_channels))
        .route(
            "/api/channels/global-settings",
            get(get_channel_global_settings).put(update_channel_global_settings),
        )
        .route(
            "/api/system/trigger-plugin-hooks",
            get(get_trigger_plugin_hooks_enabled).put(set_trigger_plugin_hooks_enabled),
        )
        .route("/api/channels/config", get(get_channels_config))
        .route(
            "/api/channels/:channel/:account_id/webhook-url",
            get(get_channel_webhook_url),
        )
        .route(
            "/api/channels/weixin/:account_id/login/start",
            post(start_weixin_login),
        )
        .route(
            "/api/channels/weixin/:account_id/login/status",
            get(weixin_login_status),
        )
        .route(
            "/api/channels/:channel/:account_id/register/start",
            post(start_channel_registration),
        )
        .route(
            "/api/channels/:channel/:account_id/register/status",
            get(channel_registration_status),
        )
        .route(
            "/api/channels/:channel/:account_id/pairing/approve",
            post(approve_channel_pairing),
        )
        .route(
            "/api/channels/:channel/:account_id/pairing/pending",
            get(list_channel_pairing_pending),
        );

    // 请求超时：普通接口 30s（`[server] request_timeout_secs`）。
    //
    // 只包住**已经注册**的路由——`Router::layer` 不会作用于之后才 `route()` 的路径。
    // 下面这批长连接 / 流式端点因此天然豁免：SSE、WebSocket 与文件下载一旦被
    // 掐断就是行为变化（前端会看到「回合中途断开」），所以它们必须留在超时层外面。
    let request_timeout = pointer_core::server_config::runtime_tuning().request_timeout_secs;
    let app = app.layer(tower_http::timeout::TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        std::time::Duration::from_secs(request_timeout),
    ));

    let app = app
        // 容器桌面：同源 WebSocket 代理（长连接）。
        .route(
            "/api/sandbox/desktop/ws",
            get(sandbox_desktop::sandbox_desktop_ws),
        )
        // 工作区文件流式读取（大文件 / 远端后端）。
        .route(
            "/api/workspace/file-media",
            get(stream_workspace_file_media),
        )
        // 会话媒体：预览 / 下载 / 流式（走 Range 与远端后端，耗时不受控）。
        .route("/api/chat/media-preview", get(preview_chat_media))
        .route("/api/chat/media-download", get(download_chat_media))
        .route("/api/chat/media-stream", get(stream_chat_media))
        .route("/api/chat/media-ref-preview", get(preview_media_ref))
        .route("/api/chat/media-ref-download", get(download_media_ref))
        .route("/api/media/public-download", get(public_media_download))
        // 回合事件流（SSE）与 chat 事件流（SSE）。
        .route("/api/chat/:conversation_id/stream", get(chat_stream))
        .route("/api/runs/:run_id/events", get(run_events));

    let compression = CompressionLayer::new().compress_when(
        SizeAbove::new(1024)
            .and(NotForContentType::GRPC)
            .and(NotForContentType::IMAGES)
            .and(NotForContentType::SSE)
            // Media and archives are already compressed; skip redundant CPU work.
            .and(NotForContentType::const_new("application/pdf"))
            .and(NotForContentType::const_new("application/zip"))
            .and(NotForContentType::const_new("application/gzip"))
            .and(NotForContentType::const_new("application/x-gzip"))
            .and(NotForContentType::const_new("application/x-7z-compressed"))
            .and(NotForContentType::const_new("application/x-rar-compressed"))
            .and(NotForContentType::const_new("audio/"))
            .and(NotForContentType::const_new("video/")),
    );

    let static_dir = resolve_static_dir();
    let auth_providers = state.auth_providers.clone();
    let app = maybe_with_static_files(app, static_dir.clone());
    // Providers may register their own callback path (the control plane keeps
    // its legacy one, so its allowlist needs no change).
    let app = auth_routes::with_callback_routes(app, &auth_providers);
    let mut app = app
        // `CompressionLayer` honors `Accept-Encoding`; event streams and already
        // compressed media are explicitly excluded above.
        .layer(compression)
        .layer(DefaultBodyLimit::max(20 * 1024 * 1024));
    if let Some(cors) = build_cors_layer()? {
        app = app.layer(cors);
    }
    let app = app
        .layer(middleware::from_fn_with_state(
            web_sessions.clone(),
            web_session::web_session_middleware,
        ))
        .with_state(state);

    let addr: SocketAddr = std::env::var("POINTER_SERVER_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8787".into())
        .parse()?;
    log::info!("pointer-server: bind address {addr} (POINTER_SERVER_ADDR)");
    if static_dir.is_some() {
        log::info!(
            "pointer-server: web branding title={:?} composer_placeholder={:?} welcome_tip_title={:?} turn_elapsed_active={:?} turn_elapsed_done={:?}",
            resolve_web_page_title(),
            resolve_composer_placeholder(),
            resolve_optional_branding_env("POINTER_SERVER_WELCOME_TIP_TITLE"),
            resolve_optional_branding_env("POINTER_SERVER_TURN_ELAPSED_ACTIVE"),
            resolve_optional_branding_env("POINTER_SERVER_TURN_ELAPSED_DONE"),
        );
        println!("Pointer web server listening on http://{addr} (API + static UI)");
    } else {
        println!(
            "Pointer web server listening on http://{addr} (API only; run npm run server:build for integrated UI)"
        );
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // Peer addresses are needed for login rate limiting (`trusted_proxies`
    // decides whether `X-Forwarded-For` is read at all).
    //
    // `tcp_nodelay(true)`：响应头 + 首块正文立刻发出。默认（Nagle 开）会把小包
    // 攒到 ACK 回来才发，健康检查 / 小 JSON 接口在这种往返里白等一个 RTT。
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .tcp_nodelay(true)
    .await?;
    Ok(())
}

/// 在阻塞线程里重入当前 Web 请求的会话作用域。
///
/// `spawn_blocking` 不继承 tokio task-local：不重入时 `effective_settings()`
/// 读不到平台下发的 API Key（前端一直显示「未配置 Key」），`active_platform_auth()`
/// 也会退回进程级未登录状态（插件/技能列表被跳过）。
async fn spawn_blocking_web<T, F>(
    state: &ServerState,
    f: F,
) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    spawn_blocking_web_with(&state.core.platform_auth, f).await
}

async fn spawn_blocking_web_with<T, F>(
    platform_auth: &std::sync::Arc<pointer_core::platform_auth::PlatformAuthManager>,
    f: F,
) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let ctx = pointer_core::web_request_auth::capture_web_session_auth(platform_auth);
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || match ctx {
        Some(ctx) => handle.block_on(pointer_core::web_request_auth::run_with_optional_web_session(
            Some(ctx),
            || async move { f() },
        )),
        None => f(),
    })
    .await
}

async fn get_settings(
    State(state): State<ServerState>,
) -> Result<Json<WebEffectiveSettingsView>, ApiError> {
    require_platform_access(&state)?;
    // 运行时设置按用户隔离，读取要带会话用户上下文（否则拿到的是全局默认值）。
    //
    // 这里同时是**同步文件 IO**（读 settings.json + 迁移 + 清理）。登录后第一屏会
    // 并发打这个接口，占住 async worker 就会让 `/api/health` 一起排队——所以进阻塞池。
    let user_id = platform_session_user_id(&state);
    let core = state.core.clone();
    let view = spawn_blocking_web(&state, move || {
        // 会话身份是线程槽，`spawn_blocking` 不继承，必须在闭包里重入。
        let _user_guard = pointer_core::session_user_env::SessionUserIdGuard::enter(user_id);
        core.effective_settings_view()
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("settings task failed: {e}")))?;
    Ok(Json(WebEffectiveSettingsView(view)))
}

async fn update_user_settings(
    State(state): State<ServerState>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<WebEffectiveSettingsView>, ApiError> {
    require_platform_access(&state)?;
    // 写入时也要带会话用户：运行时设置会按用户落到 user-settings/<uid>.json。
    let user_id = platform_session_user_id(&state);
    let core = state.core.clone();
    // 传原始 JSON 而不是反序列化后的 `UserSettings`：管理员只发部分字段时，
    // 后端要按「键是否存在」决定共享层字段是保留还是清空。
    // 写盘 + 迁移是同步 IO，进阻塞池。
    let view = spawn_blocking_web(&state, move || {
        let _user_guard = pointer_core::session_user_env::SessionUserIdGuard::enter(user_id);
        core.update_user_settings_from_json(&payload)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("settings task failed: {e}")))??;
    Ok(Json(WebEffectiveSettingsView(view)))
}

async fn update_platform_settings(
    State(_state): State<ServerState>,
    Json(_platform): Json<PlatformSettings>,
) -> Result<Json<WebEffectiveSettingsView>, ApiError> {
    Err(ApiError(anyhow::anyhow!(
        "web runtime: platform settings are read-only"
    )))
}

async fn update_debug_session_settings(
    State(state): State<ServerState>,
    Json(settings): Json<DebugSessionSettings>,
) -> Result<Json<DebugSessionSettings>, ApiError> {
    require_platform_access(&state)?;
    let core = state.core.clone();
    // 调试设置同样落到用户设置文件（同步写盘），进阻塞池。
    let view = spawn_blocking_web(&state, move || {
        core.update_debug_session_settings(settings)
            .map_err(|error| {
                log::warn!("debug_session_settings: web update failed: {error:#}");
                ApiError(error)
            })
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("settings task failed: {e}")))??;
    let mut response = DebugSessionSettings::from(&view.merged);
    pointer_core::models::redact_debug_session_settings_for_web(&mut response);
    Ok(Json(response))
}

#[derive(Deserialize)]
struct KeyPayload {
    #[serde(rename = "api_key")]
    _api_key: String,
}

async fn set_api_key(Json(_payload): Json<KeyPayload>) -> Result<StatusCode, ApiError> {
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_api_key() -> Result<StatusCode, ApiError> {
    Ok(StatusCode::NO_CONTENT)
}

async fn test_connection(State(state): State<ServerState>) -> Result<Json<u128>, ApiError> {
    require_platform_access(&state)?;
    let settings = state.core.effective_settings();
    if settings.api_key.is_empty() {
        return Err(ApiError(anyhow::anyhow!("尚未配置 API Key")));
    }
    let api_key = settings.api_key.clone();
    let provider = OpenAIProvider::new(settings, api_key);
    Ok(Json(provider.test().await?))
}

async fn list_skills(State(state): State<ServerState>) -> Result<Json<Vec<SkillDef>>, ApiError> {
    require_platform_access(&state)?;
    // 技能装配要扫盘（内置 + 用户 + 插件目录），同步 IO，进阻塞池。
    let core = state.core.clone();
    let skills = spawn_blocking_web(&state, move || core.skills_for_ui(false))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(skills))
}

async fn reload_skill_meta(
    State(state): State<ServerState>,
) -> Result<Json<Vec<SkillDef>>, ApiError> {
    require_platform_access(&state)?;
    let core = state.core.clone();
    let skills = spawn_blocking_web(&state, move || core.skills_for_ui(true))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(skills))
}

/// 企业目录里「有、但本地还没下载」的平台技能（设置页「可启用」区）。
///
/// 与 `/api/skills` 分开：那条返回注册表里的 `SkillDef`（形状固定），这条只补
/// 还没落盘的那部分，员工勾选后由设置保存路径触发按需下载。
async fn list_available_skills(
    State(state): State<ServerState>,
) -> Result<Json<Vec<AvailableOrgSkill>>, ApiError> {
    require_platform_access(&state)?;
    // standalone 没有控制面：不读旧目录缓存，可启用清单恒为空。
    if pointer_core::deployment_mode::is_standalone() {
        return Ok(Json(Vec::new()));
    }
    let core = state.core.clone();
    // 远端目录 + 本地落盘对比，可能走网络，进阻塞池。
    let skills = spawn_blocking_web(&state, move || core.available_org_skills_for_ui())
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(skills))
}

#[derive(serde::Deserialize)]
struct OrgSkillInstallStatusBody {
    #[serde(default)]
    keys: Vec<String>,
}

/// 按需查询若干平台技能键是否已落盘（下载轮询用）。
///
/// 只读内存注册表：不触发全量重扫，下载线程落盘后已自行 `reload_meta`。
async fn org_skill_install_status(
    State(state): State<ServerState>,
    Json(body): Json<OrgSkillInstallStatusBody>,
) -> Result<Json<Vec<OrgSkillInstallStatus>>, ApiError> {
    require_platform_access(&state)?;
    let core = state.core.clone();
    let keys = body.keys;
    let statuses = spawn_blocking_web(&state, move || {
        core.org_skill_install_status_for_ui(&keys)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(statuses))
}

#[derive(serde::Deserialize)]
struct SkillDetailBody {
    #[serde(default)]
    key: String,
}

/// 技能详情正文（设置页详情弹窗）：读 `SKILL.md`，未安装且无缓存返回空正文。
async fn skill_detail_content(
    State(state): State<ServerState>,
    Json(body): Json<SkillDetailBody>,
) -> Result<Json<pointer_core::models::SkillDetailContent>, ApiError> {
    require_platform_access(&state)?;
    let core = state.core.clone();
    let key = body.key;
    let content = spawn_blocking_web(&state, move || core.skill_detail_content_for_ui(&key))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(content))
}

/// 刷新企业技能 / 插件目录缓存（只拉元数据，不下载包）。
///
/// 后台不再按周期轮询；打开面板时调它把「可启用」列表刷到最新。
async fn refresh_org_catalog(
    State(state): State<ServerState>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    // standalone 没有控制面：不发起目录刷新请求，直接视为已是最新。
    if pointer_core::deployment_mode::is_standalone() {
        return Ok(StatusCode::NO_CONTENT);
    }
    state
        .core
        .refresh_org_catalog()
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// 管理端配置的推荐位（技能 / 专家，有序 slug 列表；读本地目录缓存，不联网）。
async fn get_org_recommendations(
    State(state): State<ServerState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    // standalone 没有控制面：推荐位恒为空，旧目录缓存不展示。
    if pointer_core::deployment_mode::is_standalone() {
        return Ok(Json(serde_json::json!({
            "skills": [],
            "experts": [],
        })));
    }
    let (skills, experts) = state.core.org_recommendations_for_ui();
    Ok(Json(serde_json::json!({ "skills": skills, "experts": experts })))
}

/// 某 agent 的最终技能启用列表（与运行时 `build_plan` 同源）。
async fn get_effective_skill_ids(
    State(state): State<ServerState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<pointer_core::chat_service::EffectiveSkillIds>, ApiError> {
    require_platform_access(&state)?;
    let agent_id = params.get("agentId").cloned().unwrap_or_default();
    let core = state.core.clone();
    let result = spawn_blocking_web(&state, move || core.effective_skill_ids_for_ui(&agent_id))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skills task failed: {e}")))??;
    Ok(Json(result))
}

async fn import_skill_zip(
    State(state): State<ServerState>,
    body: axum::body::Bytes,
) -> Result<Json<SkillImportResult>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.import_skill_zip_for_ui(&body)?))
}

async fn probe_external_skills(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::skills::external_probe::ExternalSkillsProbeResult>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(
        pointer_core::skills::external_probe::probe_external_skill_sources(
            pointer_core::env::process_io().as_ref(),
        )?,
    ))
}

#[derive(serde::Deserialize)]
struct ImportExternalSkillsBody {
    #[serde(rename = "sourceIds")]
    source_ids: Vec<String>,
}

async fn import_external_skills(
    State(state): State<ServerState>,
    Json(body): Json<ImportExternalSkillsBody>,
) -> Result<Json<SkillImportResult>, ApiError> {
    require_platform_access(&state)?;
    let host = pointer_core::env::process_io();
    let result = pointer_core::skills::external_probe::import_external_skills(
        host.as_ref(),
        &body.source_ids,
    )?;
    state.core.skills().reload_meta(Some(host.as_ref()))?;
    Ok(Json(result))
}

async fn dismiss_external_skills_prompt(
    State(state): State<ServerState>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    pointer_core::skills::external_probe::dismiss_external_skills_prompt()?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Plugin management API (P1) ----

async fn list_plugins(State(state): State<ServerState>) -> Result<Json<Vec<PluginView>>, ApiError> {
    require_platform_access(&state)?;
    // 插件列表要扫盘（用户目录 + 服务端作用域），同步 IO，进阻塞池。
    let core = state.core.clone();
    let views = spawn_blocking_web(&state, move || {
        // 服务端作用域插件只给管理员看（只读）：普通用户的插件列表里不出现。
        let is_admin = core.is_admin_session();
        let mut records = core.plugin_list();
        if is_admin {
            if let Err(err) = core.plugins.ensure_server_scanned() {
                log::warn!("plugins: server scope scan failed: {err:#}");
            }
            records.extend(core.plugins.list_server());
        }
        core.plugin_views(&records)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("plugins task failed: {e}")))?;
    Ok(Json(views))
}

/// 企业下发插件目录（含未安装项）：读本地目录缓存，不联网。
///
/// standalone 没有控制面 → 返回空列表（前端也不会请求）。
async fn list_org_plugins(
    State(state): State<ServerState>,
) -> Result<Json<Vec<OrgPluginView>>, ApiError> {
    require_platform_access(&state)?;
    if pointer_core::deployment_mode::is_standalone() {
        return Ok(Json(Vec::new()));
    }
    let core = state.core.clone();
    let views = spawn_blocking_web(&state, move || core.list_org_plugins_for_ui())
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("org plugins task failed: {e}")))?;
    Ok(Json(views))
}

/// 未下载企业插件的详情预览（从包内 manifest / SKILL.md 解析，不安装）。
async fn preview_org_plugin(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<Json<OrgPluginPreview>, ApiError> {
    require_platform_access(&state)?;
    if pointer_core::deployment_mode::is_standalone() {
        return Err(ApiError(anyhow::anyhow!("企业专家详情仅在平台模式可用")));
    }
    let preview = state
        .core
        .preview_org_plugin_for_ui(&slug)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(preview))
}

/// 按需安装一个企业插件（`optional` 的走这里；`default_on` 后台已自动下过）。
async fn install_org_plugin(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    if pointer_core::deployment_mode::is_standalone() {
        return Err(ApiError(anyhow::anyhow!("企业专家下发仅在平台模式可用")));
    }
    state
        .core
        .install_org_plugin_for_ui(&slug)
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Connector management API ----

async fn list_connectors(
    State(state): State<ServerState>,
) -> Result<Json<Vec<pointer_core::connectors::registry::ConnectorView>>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let views = spawn_blocking_web(&state, move || core.connector_views(&uid))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connectors task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(views))
}

/// 连接器：单个连接器详情（`GET /api/connectors/:connector_id`）。
///
/// 列表只返回元数据；技能名与工具名在打开详情时按需读取。
async fn get_connector(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let view = spawn_blocking_web(&state, move || core.connector_view(&uid, &connector_id))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connector detail task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(view))
}

/// 连接器：重新扫描包目录，返回扫描到的连接器数量（`POST /api/connectors/rescan`）。
async fn rescan_connectors(State(state): State<ServerState>) -> Result<Json<usize>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let count = spawn_blocking_web(&state, move || core.connector_rescan(&uid))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connector rescan task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(count))
}

/// 连接器市场：拉取远端目录并叠加当前用户的安装/启用状态。
async fn list_connector_market(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::connectors::market::ConnectorMarketCatalog>, ApiError> {
    require_platform_access(&state)?;
    // standalone 没有控制面：连接器市场为空，不向外部发请求。
    if pointer_core::deployment_mode::is_standalone() {
        return Ok(Json(Default::default()));
    }
    let uid = platform_session_user_id(&state);
    let catalog = state
        .core
        .connector_market_catalog(&uid)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(catalog))
}

/// 连接器市场头像：懒加载回源（控制面带 Bearer 拉取并缓存到本地）后返回图片字节。
///
/// `<img>` 不能带 Bearer，所以 Web 端由本地 server 代取；没有头像 / 拉取失败统一 404，
/// 让前端回退首字占位（不做负缓存）。
async fn connector_market_avatar(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let path = state
        .core
        .connector_market_avatar_path(&slug)
        .await
        .map_err(ApiError::from)?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("connector market avatar not found")));
    };
    cached_avatar_response(path, "connector market").await
}

/// 读市场头像缓存文件（无扩展名，按文件头判 MIME）并返回图片响应。
async fn cached_avatar_response(
    path: std::path::PathBuf,
    label: &str,
) -> Result<Response, ApiError> {
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("read {label} avatar failed: {e}")))?;
    let mime = avatar_mime_from_bytes(&bytes);
    Ok(media_bytes_response(bytes, mime, "avatar.png", true))
}

/// 读本地包内头像文件（按扩展名判 MIME）并返回图片响应。
async fn local_avatar_response(
    path: std::path::PathBuf,
    label: &str,
) -> Result<Response, ApiError> {
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("read {label} avatar failed: {e}")))?;
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "image/png",
    };
    Ok(media_bytes_response(bytes, mime, "avatar.png", true))
}

/// 企业技能（未安装的「可启用」项）头像：懒加载回源（控制面带 Bearer 拉取并缓存）。
async fn skill_org_avatar(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let path = state
        .core
        .skill_org_avatar_path(&slug)
        .await
        .map_err(ApiError::from)?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("skill market avatar not found")));
    };
    cached_avatar_response(path, "skill market").await
}

/// 企业插件（未安装项）头像：懒加载回源（控制面带 Bearer 拉取并缓存）。
async fn org_plugin_avatar(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let path = state
        .core
        .org_plugin_avatar_path(&slug)
        .await
        .map_err(ApiError::from)?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("plugin market avatar not found")));
    };
    cached_avatar_response(path, "plugin market").await
}

/// 已安装技能头像（包内 `avatars/*` 图片 / `assets/avatar.png`）。
async fn skill_avatar(
    State(state): State<ServerState>,
    Path(skill_id): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let path = spawn_blocking_web(&state, move || core.skill_avatar_path(&uid, &skill_id))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("skill avatar task failed: {e}")))?
        .map_err(ApiError::from)?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("skill avatar not found")));
    };
    local_avatar_response(path, "skill").await
}

/// 按文件头识别头像 MIME（市场头像缓存文件没有扩展名）。
fn avatar_mime_from_bytes(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with("<svg")
        || (text.starts_with("<?xml") && text.to_ascii_lowercase().contains("<svg"))
    {
        return "image/svg+xml";
    }
    "application/octet-stream"
}

/// 连接器市场：按 slug 下载并安装远端包。
async fn install_connector_market(
    State(state): State<ServerState>,
    Path(slug): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let view = state
        .core
        .connector_market_install(&uid, &slug)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(view))
}

#[derive(serde::Deserialize)]
struct ImportLocalConnectorBody {
    path: String,
}

/// 连接器：导入本地目录包（JSON `{ "path": "..." }`）。
async fn import_local_connector(
    State(state): State<ServerState>,
    Json(body): Json<ImportLocalConnectorBody>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let view = spawn_blocking_web(&state, move || core.connector_import_local(&uid, &body.path))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connector import task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(view))
}

/// 连接器头像（包内 `avatars/*` 图片 / `assets/avatar.png`）。
async fn connector_avatar(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let path = spawn_blocking_web(&state, move || {
        core.connector_avatar_path(&uid, &connector_id)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("connector avatar task failed: {e}")))?
    .map_err(ApiError::from)?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("connector avatar not found")));
    };
    local_avatar_response(path, "connector").await
}

async fn enable_connector(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    connector_set_enabled_handler(state, connector_id, true).await
}

async fn disable_connector(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    connector_set_enabled_handler(state, connector_id, false).await
}

async fn connector_set_enabled_handler(
    state: ServerState,
    connector_id: String,
    enabled: bool,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let cid = connector_id.clone();
    let view = spawn_blocking_web(&state, move || -> anyhow::Result<_> {
        core.connector_set_enabled(&uid, &cid, enabled)?;
        core.connector_view(&uid, &cid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("connector task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(view))
}

/// 解绑连接器：撤销远端授权、清除本地凭据并禁用。
async fn unbind_connector(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let cid = connector_id.clone();
    let view = spawn_blocking_web(&state, move || -> anyhow::Result<_> {
        core.connector_unbind(&uid, &cid)?;
        core.connector_view(&uid, &cid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("connector unbind task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(view))
}

/// 发起连接器 OAuth 授权：立即返回授权 URL + state，后台等待 loopback 回调并同步。
async fn authorize_connector(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::oauth::ConnectorAuthorizeStart>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let start = state
        .core
        .connector_authorize_spawn(&uid, &connector_id)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(start))
}

/// 连接器 token：保存 token-schema 字段（JSON map：key → value），然后自动启用。
async fn save_connector_token(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
    Json(values): Json<std::collections::HashMap<String, String>>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let cid = connector_id.clone();
    let view = spawn_blocking_web(&state, move || -> anyhow::Result<_> {
        core.connector_save_token(&uid, &cid, &values)?;
        core.connector_view(&uid, &cid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("connector token task failed: {e}")))?;
    Ok(Json(view?))
}

/// 连接器 token：清除本机 token 凭据并禁用（等价于 token 连接器的解绑）。
async fn clear_connector_token(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::registry::ConnectorView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let cid = connector_id.clone();
    let view = spawn_blocking_web(&state, move || -> anyhow::Result<_> {
        core.connector_unbind(&uid, &cid)?;
        core.connector_view(&uid, &cid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("connector token clear task failed: {e}")))?;
    Ok(Json(view?))
}

/// 连接器 CLI：同步查询连接状态与版本（5s 超时）。
async fn connector_cli_status(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliStatusView>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let view = spawn_blocking_web(&state, move || core.connector_cli_status(&uid, &connector_id))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connector cli status task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(view))
}

/// 连接器 CLI：后台安装（立即返回 started，避免 30s 路由超时）。
async fn connector_cli_install(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliActionStarted>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let started = state.core.connector_cli_install_spawn(&uid, &connector_id)?;
    Ok(Json(started))
}

/// 连接器 CLI：后台登录（立即返回 started），成功后同步连接器会话。
async fn connector_cli_auth(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliActionStarted>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let started = state.core.connector_cli_auth_spawn(&uid, &connector_id)?;
    Ok(Json(started))
}

/// 连接器 CLI：取消运行中的登录（幂等，没有运行中的任务返回 started=false）。
async fn connector_cli_auth_cancel(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliActionStarted>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let started = state.core.connector_cli_auth_cancel(&uid, &connector_id)?;
    Ok(Json(started))
}

/// 连接器 CLI：取消运行中的安装（幂等）。
async fn connector_cli_install_cancel(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliActionStarted>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let started = state.core.connector_cli_install_cancel(&uid, &connector_id)?;
    Ok(Json(started))
}

/// 连接器 CLI：同步登出并返回执行结果。
async fn connector_cli_logout(
    State(state): State<ServerState>,
    Path(connector_id): Path<String>,
) -> Result<Json<pointer_core::connectors::cli::CliCommandResult>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let core = state.core.clone();
    let out = spawn_blocking_web(&state, move || core.connector_cli_logout(&uid, &connector_id))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("connector cli logout task failed: {e}")))?
        .map_err(ApiError::from)?;
    Ok(Json(out))
}

// ---- Global MCP management API (P2b) ----

async fn list_global_mcp(
    State(state): State<ServerState>,
) -> Result<Json<GlobalMcpView>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.global_mcp_view()))
}

/// P2b：界面直接配置——保存全局 MCP server 列表（user_settings 持久化 + 热重载）。
async fn save_global_mcp(
    State(state): State<ServerState>,
    Json(servers): Json<Vec<McpServerDecl>>,
) -> Result<Json<GlobalMcpView>, ApiError> {
    require_platform_access(&state)?;
    let view = state.core.save_global_mcp_servers(servers)?;
    Ok(Json(view))
}

async fn reload_global_mcp(
    State(state): State<ServerState>,
) -> Result<Json<GlobalMcpView>, ApiError> {
    require_platform_access(&state)?;
    let view = state.core.reload_global_mcp_from_config()?;
    Ok(Json(view))
}

async fn restart_global_mcp(
    State(state): State<ServerState>,
) -> Result<Json<GlobalMcpView>, ApiError> {
    require_platform_access(&state)?;
    // 用当前配置全量重启（关旧 → 注销工具 → 重连）。
    let (decls, base_dir) = {
        let cfg = state.core.global_mcp.read();
        (cfg.decls.clone(), cfg.base_dir.clone())
    };
    state.core.reload_global_mcp(decls, base_dir)?;
    Ok(Json(state.core.global_mcp_view()))
}

#[derive(Deserialize)]
struct PluginImportBody {
    /// 源插件目录（自动识别 Pointer / Codex / Claude 候选）或 .zip 文件的绝对路径。
    source: String,
}

async fn import_plugin(
    State(state): State<ServerState>,
    Json(body): Json<PluginImportBody>,
) -> Result<Json<Vec<pointer_core::plugins::importer::ImportReport>>, ApiError> {
    require_platform_access(&state)?;
    let source = std::path::PathBuf::from(body.source.trim());
    Ok(Json(state.core.plugin_import(&source)?))
}

/// 上传 zip 字节导入插件（web 端文件上传；目录导入走 POST /api/plugins）。
async fn import_plugin_zip(
    State(state): State<ServerState>,
    body: axum::body::Bytes,
) -> Result<Json<Vec<pointer_core::plugins::importer::ImportReport>>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.plugin_import_zip(&body)?))
}

#[derive(Deserialize)]
struct PluginDiscoverBody {
    /// 用户选择的顶层目录（自动发现其中的插件候选）。
    dir: String,
}

async fn discover_plugins(
    State(state): State<ServerState>,
    Json(body): Json<PluginDiscoverBody>,
) -> Result<Json<Vec<pointer_core::plugins::importer::DiscoveredPlugin>>, ApiError> {
    require_platform_access(&state)?;
    let dir = std::path::PathBuf::from(body.dir.trim());
    Ok(Json(state.core.plugin_discover(&dir)?))
}

/// 插件头像（专家包 `avatars/*.png` / `assets/avatar.png`）。
async fn plugin_avatar(
    State(state): State<ServerState>,
    Path(plugin_id): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let core = state.core.clone();
    let path = spawn_blocking_web(&state, move || {
        let is_admin = core.is_admin_session();
        let mut records = core.plugin_list();
        if is_admin {
            if let Err(err) = core.plugins.ensure_server_scanned() {
                log::warn!("plugins: server scope scan failed: {err:#}");
            }
            records.extend(core.plugins.list_server());
        }
        records
            .into_iter()
            .find(|r| r.id == plugin_id)
            .and_then(|r| pointer_core::plugins::registry::plugin_avatar_path(&r.dir))
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("plugins task failed: {e}")))?;
    let Some(path) = path else {
        return Err(ApiError(anyhow::anyhow!("plugin avatar not found")));
    };
    local_avatar_response(path, "plugin").await
}

async fn enable_plugin(
    State(state): State<ServerState>,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginView>, ApiError> {
    require_platform_access(&state)?;
    let record = state.core.plugin_enable(&plugin_id)?;
    Ok(Json(state.core.plugin_view(&plugin_id, &record)))
}

async fn disable_plugin(
    State(state): State<ServerState>,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginView>, ApiError> {
    require_platform_access(&state)?;
    let record = state.core.plugin_disable(&plugin_id)?;
    Ok(Json(state.core.plugin_view(&plugin_id, &record)))
}

async fn uninstall_plugin(
    State(state): State<ServerState>,
    Path(plugin_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    state.core.plugin_uninstall(&plugin_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn probe_external_plugins(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::plugins::external_probe::ExternalPluginsProbeResult>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.plugin_probe_external()?))
}

#[derive(Deserialize)]
struct ImportExternalPluginBody {
    #[serde(rename = "sourceId")]
    source_id: String,
}

async fn import_external_plugin(
    State(state): State<ServerState>,
    Json(body): Json<ImportExternalPluginBody>,
) -> Result<Json<pointer_core::plugins::importer::ImportReport>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.plugin_import_external(&body.source_id)?))
}

async fn list_tools(State(state): State<ServerState>) -> Result<Json<Vec<ToolDef>>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.tools.list_defs()))
}

async fn list_agents(State(state): State<ServerState>) -> Result<Json<Vec<AgentDef>>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.core.agents().list()))
}

#[derive(Deserialize)]
struct TaskBoardSnapshotQuery {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default, rename = "taskId")]
    task_id: Option<String>,
}

async fn get_task_board_snapshot(
    Query(q): Query<TaskBoardSnapshotQuery>,
    State(state): State<ServerState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    use pointer_core::task_board::resolve_store_key_for_read;
    let parent_key = state
        .core
        .get_active_main_task_board_key(&q.conversation_id)
        .unwrap_or_else(|| q.conversation_id.clone());
    let store_key = resolve_store_key_for_read(
        state.core.task_board_store.as_ref(),
        &q.conversation_id,
        q.task_id.as_deref(),
        &parent_key,
    );
    Ok(Json(
        state.core.task_board_store.document(&store_key).to_value(),
    ))
}

/// Same as Tauri `preview_computer_annotated_screen`: last cached annotated PNG from a screen inject.
/// Requires `?conversationId=...` to select the session.
async fn preview_computer_annotated_screen(
    Query(q): Query<ConversationPreviewQuery>,
    State(state): State<ServerState>,
) -> Result<Json<ComputerAnnotatedPreview>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    state
        .core
        .computer_state
        .cached_capture_for_conversation(&q.conversation_id)
        .map(|(img, _monitor)| ComputerAnnotatedPreview {
            image_base64: pointer_core::agents::computer::screen::encode_image_to_base64(&img),
            image_mime: pointer_core::agents::computer::screen::image_data_url_mime(&img)
                .to_string(),
            caption: "Screenshot".into(),
        })
        .map(Json)
        .ok_or_else(|| {
            ApiError(anyhow::anyhow!(
                "暂无桌面截图：请先完成一次截图处理（发送 Computer 消息），或确认会话 ID 正确。"
            ))
        })
}

#[derive(Deserialize)]
struct LocateElementRequest {
    #[serde(rename = "conversationId", default)]
    conversation_id: String,
    elements: serde_json::Value,
    /// Optional path: dump the screenshot `locate_element` would see, so the
    /// evaluation harness can compare against the exact same pixels.
    #[serde(rename = "saveCapture", default)]
    save_capture: Option<String>,
    /// Optional monitor id (`xcap:N`). Without it the capture follows the cursor,
    /// which may sit on a different display than the one being evaluated.
    #[serde(rename = "monitorId", default)]
    monitor_id: Option<String>,
}

/// Run `locate_element` directly for the P0 evaluation harness.
///
/// This does not create a chat turn and does not touch conversation history; it
/// exists so `scripts/p0_locate_eval.mjs` can measure grounding accuracy without
/// driving the whole computer agent loop.
async fn locate_element_endpoint(
    State(state): State<ServerState>,
    Json(req): Json<LocateElementRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Gated: this endpoint spends real model tokens and skips the platform login
    // check, so it only exists when the operator explicitly opts in.
    if std::env::var("POINTER_P0_ENDPOINT").ok().as_deref() != Some("1") {
        return Err(ApiError(anyhow::anyhow!(
            "P0 endpoint disabled; start the server with POINTER_P0_ENDPOINT=1"
        )));
    }
    let settings = state.core.effective_settings();
    let api_key = settings.api_key.clone();
    if api_key.is_empty() {
        return Err(ApiError(anyhow::anyhow!("尚未配置 API Key")));
    }
    let provider = OpenAIProvider::new(settings, api_key);
    if let Some(mid) = req.monitor_id.clone() {
        state
            .core
            .computer_state
            .set_conversation_monitor(&req.conversation_id, Some(mid));
    }
    if let Some(path) = req.save_capture.clone() {
        let jpeg = tokio::task::spawn_blocking(|| {
            pointer_core::agents::computer::screen::screenshot_for_selection(None)
        })
        .await
        .map_err(|e| ApiError(anyhow::anyhow!(e)))?
        .map_err(ApiError::from)?
        .packet
        .jpeg;
        std::fs::write(&path, jpeg).map_err(|e| ApiError(anyhow::anyhow!(e)))?;
    }
    let args = serde_json::json!({ "elements": req.elements });
    let cancel = tokio_util::sync::CancellationToken::new();
    let out = pointer_core::agents::computer::locate::run_locate_element(
        &state.core.computer_state,
        &req.conversation_id,
        &provider,
        // The server has one provider: locate and its verifier share it, which is
        // the same default the desktop app uses when 定位校验 is left empty.
        &provider,
        &args,
        &cancel,
    )
    .await?;
    let value: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| ApiError(anyhow::anyhow!(e)))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
struct RoundScreenQuery {
    #[serde(rename = "relPath")]
    rel_path: String,
}

/// Same as Tauri `preview_computer_round_screen`: load annotated PNG from `computer-captures/` by relative path.
///
/// 截图落在 `computer-captures/{YYYY-MM-DD}/{conversation_id}/…`（见
/// `capture_debug::save_computer_capture_debug`），路径里带会话段，所以 Web 入口
/// 必须按会话归属校验：否则普通用户 B 猜中 A 的截图相对路径就能读到别人的屏幕。
/// 解析不出会话段的路径（`locate/` 调试目录、旧布局、非预期形状）一律拒绝。
async fn preview_computer_round_screen(
    State(state): State<ServerState>,
    Query(q): Query<RoundScreenQuery>,
) -> Result<Json<ComputerAnnotatedPreview>, ApiError> {
    require_platform_access(&state)?;
    require_capture_rel_access(&state, &q.rel_path)?;
    Ok(Json(
        capture_debug::read_computer_capture_preview(&q.rel_path).map_err(ApiError::from)?,
    ))
}

async fn api_ready() -> Result<&'static str, StatusCode> {
    if WEB_DIST.get().is_some() {
        Ok("ok")
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

async fn api_version() -> Json<serde_json::Value> {
    let version = pointer_core::client_env::app_version();
    Json(serde_json::json!({"version": version}))
}

#[derive(Deserialize)]
struct ChatMediaQuery {
    #[serde(rename = "storageRelPath")]
    storage_rel_path: String,
    /// Optional display name for Content-Disposition (UTF-8 via filename*).
    #[serde(default, rename = "fileName")]
    file_name: Option<String>,
    /// 会话 id。v2 附件在沙箱里是 `/data/...`，只有按会话取到环境才读得到。
    /// 缺省按本机文件读（本地档位，或调用方没有会话）。
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
}

async fn preview_chat_media(
    State(state): State<ServerState>,
    Query(q): Query<ChatMediaQuery>,
) -> Result<Json<ChatMediaPreview>, ApiError> {
    require_platform_access(&state)?;
    require_media_rel_access(&state, &q.storage_rel_path)?;
    let env = chat_media_env(&state, q.conversation_id.as_deref())?;
    let storage_rel_path = q.storage_rel_path.clone();
    // 归属已由 `require_media_rel_access` 判过；守卫要求显式操作者，带进阻塞闭包。
    let media_actor = chat_media_user_id(&state, q.conversation_id.as_deref());
    let actor = media_actor.clone();
    let preview = tokio::task::spawn_blocking(move || {
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(media_actor);
        pointer_core::media::read_chat_media_preview_in_env(
            Some(actor.as_str()),
            &storage_rel_path,
            &env,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("chat media preview task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(preview))
}

#[derive(Deserialize)]
struct MediaRefQuery {
    #[serde(rename = "mediaRef")]
    media_ref: String,
    /// Optional display name for Content-Disposition (UTF-8 via filename*).
    #[serde(default, rename = "fileName")]
    file_name: Option<String>,
    /// 会话 id。沙箱档位下媒体引用是**环境内路径**（`/data/...`），宿主上没有
    /// 这个文件，只有按会话取到环境才读得到。缺省维持宿主读取（非工作区调用方）。
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
}

/// media-ref 请求的会话环境：**只取该会话已建好的环境，不新建沙箱**。
///
/// 预览 / 下载是只读面板请求，为了读一张图去起容器（或拉起远端沙箱）代价太大；
/// 会话正在跑时环境一定在缓存里。取不到就按宿主读，维持原有行为。
fn media_ref_env(
    state: &ServerState,
    conversation_id: Option<&str>,
) -> Result<Option<std::sync::Arc<dyn pointer_core::env::Environment>>, ApiError> {
    let Some(id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    // 会话 id 是客户端可传的：先确认归属，否则普通用户能拿别人的 id 读别人的沙箱。
    require_conversation_access(state, id)?;
    Ok(pointer_core::env::session_env::env_for_conversation(id))
}

/// 聊天附件请求的执行环境：**必填**，既不按路径猜、也不回落宿主。
///
/// - 带会话 → 该会话已建好的环境（[`media_ref_env`]，只取不建沙箱）；
/// - 不带会话（或会话还没跑过回合、沙箱已被空闲淘汰）→ 该用户**数据卷的宿主视图**
///   （[`pointer_core::env::session_env::user_host_view_env`]）。附件本来就在这个
///   用户的卷里，docker / desktop 档位下 guest `/home` / `/data` 就是这两棵宿主目录
///   的挂载源，宿主视图读的是同一份字节；它只挂该用户 home / data 两棵树，不整机直通。
///   这里**不能**用 `user_ctx::get_or_create`：容器档位下它走 `ensure_user_env`
///   （不建容器），会话没跑过回合 / 容器被淘汰时直接报「还没有已创建的沙箱」，
///   附件预览就整片 500 了；而为了读一张图去建容器是 GET 不该有的副作用。
/// - 解析不出来 → 明确报错。回落宿主（整机直通）只会让「容器里才有的路径」在宿主上
///   读成「文件不存在」，错误方向完全错。
fn chat_media_env(
    state: &ServerState,
    conversation_id: Option<&str>,
) -> Result<std::sync::Arc<dyn pointer_core::env::Environment>, ApiError> {
    if let Some(env) = media_ref_env(state, conversation_id)? {
        return Ok(env);
    }
    let user_id = chat_media_user_id(state, conversation_id);
    pointer_core::env::session_env::user_host_view_env_for(
        &user_id,
        conversation_id.unwrap_or(""),
    )
    .map_err(|error| {
        ApiError(anyhow::anyhow!(
            "聊天附件缺少可用的执行环境（user={user_id}）：{error:#}"
        ))
    })
}

async fn preview_media_ref(
    State(state): State<ServerState>,
    Query(q): Query<MediaRefQuery>,
) -> Result<Json<ChatMediaPreview>, ApiError> {
    require_platform_access(&state)?;
    require_media_ref_access(&state, &q.media_ref)?;
    let conversation_id = q
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let env = media_ref_env(&state, conversation_id.as_deref())?;
    let media_ref = q.media_ref.clone();
    // 媒体守卫要求显式操作者（库内不再静默放行）：归属已在
    // `require_media_ref_access` 里判过，这里把同一个身份带进阻塞闭包。
    let media_actor = platform_session_user_id(&state);
    // 远端后端的读取走网络（阻塞），丢到阻塞线程池，别卡住 tokio worker。
    let preview = tokio::task::spawn_blocking(move || {
        // 绝对路径解析读的是线程绑定的会话；阻塞线程默认没有绑定，按会话
        // 重放缓存环境（与桌面端 `preview_media_ref` 同一口径）。
        let _session = conversation_id
            .as_deref()
            .and_then(pointer_core::env::session_env::bind_cached);
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(media_actor);
        pointer_core::media::read_media_ref_preview_in_env(&media_ref, env.as_deref())
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("media ref preview task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(preview))
}

async fn download_media_ref(
    State(state): State<ServerState>,
    Query(q): Query<MediaRefQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_media_ref_access(&state, &q.media_ref)?;
    let conversation_id = q
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let env = media_ref_env(&state, conversation_id.as_deref())?;
    let media_ref = q.media_ref.clone();
    let media_actor = platform_session_user_id(&state);
    let (body, mime_type, stored_name) = tokio::task::spawn_blocking(move || {
        // 同 `preview_media_ref`：阻塞线程按会话重放缓存环境，绝对路径才解析得动。
        let _session = conversation_id
            .as_deref()
            .and_then(pointer_core::env::session_env::bind_cached);
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(media_actor);
        pointer_core::media::media_ref_body_in_env(
            &media_ref,
            env.as_deref(),
            pointer_core::media::MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("media ref resolve task failed: {e}")))?
    .map_err(ApiError::from)?;
    let file_name = preferred_download_file_name(q.file_name.as_deref(), &stored_name);
    log::info!(
        "media-ref-download start ref={} file={} source={}",
        q.media_ref,
        file_name,
        body.source_label()
    );
    match body {
        WorkspaceMediaBody::HostPath(path) => {
            stream_media_file_response(&path, &mime_type, &file_name, false).await
        }
        WorkspaceMediaBody::Inline(bytes) => {
            Ok(media_bytes_response(bytes, &mime_type, &file_name, false))
        }
    }
}

#[derive(Deserialize)]
struct PublicMediaDownloadQuery {
    token: String,
}

/// Unauthenticated time-limited download for IM large-file links (HMAC token).
async fn public_media_download(
    Query(q): Query<PublicMediaDownloadQuery>,
) -> Result<Response, ApiError> {
    let verified = pointer_core::media::verify_and_resolve_download(&q.token).map_err(|e| {
        let msg = e.to_string();
        log::warn!("public media download rejected: {msg}");
        ApiError(e)
    })?;
    log::info!(
        "public media download stream file={} path={}",
        verified.file_name,
        verified.path.display()
    );
    let mut response = stream_media_file_response(
        &verified.path,
        &verified.mime_type,
        &verified.file_name,
        false,
    )
    .await?;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn preferred_download_file_name(preferred: Option<&str>, stored: &str) -> String {
    let preferred = preferred.map(str::trim).filter(|s| !s.is_empty());
    preferred.unwrap_or(stored).to_string()
}

fn attachment_content_disposition(file_name: &str, inline: bool) -> HeaderValue {
    let kind = if inline { "inline" } else { "attachment" };
    let safe: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if safe.is_empty() {
        "attachment".into()
    } else {
        safe
    };
    // RFC 5987 so browsers keep original UTF-8 names (e.g. Chinese filenames).
    let encoded = urlencoding::encode(file_name);
    let value = format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}");
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// Stream a file body so large downloads start before the whole file is in RAM.
async fn stream_media_file_response(
    path: &std::path::Path,
    mime_type: &str,
    file_name: &str,
    inline: bool,
) -> Result<Response, ApiError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("open media {}: {e}", path.display())))?;
    let len = match file.metadata().await {
        Ok(meta) => Some(meta.len()),
        Err(e) => {
            log::warn!(
                "media metadata failed path={} err={e}; streaming without Content-Length",
                path.display()
            );
            None
        }
    };
    let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::new(file));
    Ok(media_response(body, len, mime_type, file_name, inline))
}

/// 已在内存里的媒体字节（远端后端宿主上没有文件，没有可流式打开的句柄）。
fn media_bytes_response(
    bytes: Vec<u8>,
    mime_type: &str,
    file_name: &str,
    inline: bool,
) -> Response {
    let len = bytes.len() as u64;
    media_response(
        axum::body::Body::from(bytes),
        Some(len),
        mime_type,
        file_name,
        inline,
    )
}

/// 组媒体响应头：Content-Type / Content-Disposition（+ 已知长度时的 Content-Length）。
fn media_response(
    body: axum::body::Body,
    len: Option<u64>,
    mime_type: &str,
    file_name: &str,
    inline: bool,
) -> Response {
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        attachment_content_disposition(file_name, inline),
    );
    if let Some(len) = len {
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            response.headers_mut().insert(header::CONTENT_LENGTH, v);
        }
    }
    response
}

async fn download_chat_media(
    State(state): State<ServerState>,
    Query(q): Query<ChatMediaQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_media_rel_access(&state, &q.storage_rel_path)?;
    let env = chat_media_env(&state, q.conversation_id.as_deref())?;
    let storage_rel_path = q.storage_rel_path.clone();
    let media_actor = chat_media_user_id(&state, q.conversation_id.as_deref());
    let actor = media_actor.clone();
    let (body, mime_type, stored_name) = tokio::task::spawn_blocking(move || {
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(media_actor);
        pointer_core::media::chat_media_body_in_env(
            Some(actor.as_str()),
            &storage_rel_path,
            env.as_ref(),
            pointer_core::media::MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("chat media download task failed: {e}")))?
    .map_err(ApiError::from)?;
    let file_name = preferred_download_file_name(q.file_name.as_deref(), &stored_name);
    log::info!(
        "chat media download file={} source={}",
        file_name,
        body.source_label()
    );
    match body {
        WorkspaceMediaBody::HostPath(path) => {
            stream_media_file_response(&path, &mime_type, &file_name, false).await
        }
        WorkspaceMediaBody::Inline(bytes) => {
            Ok(media_bytes_response(bytes, &mime_type, &file_name, false))
        }
    }
}

async fn stream_chat_media(
    State(state): State<ServerState>,
    Query(q): Query<ChatMediaQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_media_rel_access(&state, &q.storage_rel_path)?;
    let env = chat_media_env(&state, q.conversation_id.as_deref())?;
    let storage_rel_path = q.storage_rel_path.clone();
    let media_actor = chat_media_user_id(&state, q.conversation_id.as_deref());
    let actor = media_actor.clone();
    let (body, mime_type, stored_name) = tokio::task::spawn_blocking(move || {
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(media_actor);
        pointer_core::media::chat_media_body_in_env(
            Some(actor.as_str()),
            &storage_rel_path,
            env.as_ref(),
            pointer_core::media::MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("chat media stream task failed: {e}")))?
    .map_err(ApiError::from)?;
    let file_name = preferred_download_file_name(q.file_name.as_deref(), &stored_name);
    log::info!(
        "chat media stream file={} source={}",
        file_name,
        body.source_label()
    );
    match body {
        WorkspaceMediaBody::HostPath(path) => {
            stream_media_file_response(&path, &mime_type, &file_name, true).await
        }
        WorkspaceMediaBody::Inline(bytes) => {
            Ok(media_bytes_response(bytes, &mime_type, &file_name, true))
        }
    }
}

#[derive(serde::Serialize)]
struct SaveChatAttachmentResponse {
    #[serde(rename = "storageRelPath", skip_serializing_if = "Option::is_none")]
    storage_rel_path: Option<String>,
    #[serde(rename = "nextOffset", skip_serializing_if = "Option::is_none")]
    next_offset: Option<u64>,
}

/// `POST /api/chat/save-attachment` — multipart fields:
/// `conversationId`, `attachmentId`, `fileName` (optional if file has filename), `file`.
/// Chunked mode adds `offset`, `totalSize`, `isLast`; non-final chunks return
/// `{ "nextOffset": N }`, the final chunk returns `{ "storageRelPath": "..." }`.
async fn save_chat_attachment(
    State(state): State<ServerState>,
    mut multipart: Multipart,
) -> Result<Json<SaveChatAttachmentResponse>, ApiError> {
    require_platform_access(&state)?;
    let mut conversation_id = String::new();
    let mut attachment_id = String::new();
    let mut file_name = String::new();
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut chunk_offset: Option<u64> = None;
    let mut chunk_total_size: Option<u64> = None;
    let mut chunk_is_last: Option<bool> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("multipart: {e}")))?
    {
        match field.name() {
            Some("conversationId") => {
                conversation_id = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("conversationId: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("attachmentId") => {
                attachment_id = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("attachmentId: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("fileName") => {
                file_name = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("fileName: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("offset") => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("offset: {e}")))?;
                chunk_offset = Some(
                    text.trim()
                        .parse::<u64>()
                        .map_err(|e| ApiError(anyhow::anyhow!("invalid offset: {e}")))?,
                );
            }
            Some("totalSize") => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("totalSize: {e}")))?;
                chunk_total_size = Some(
                    text.trim()
                        .parse::<u64>()
                        .map_err(|e| ApiError(anyhow::anyhow!("invalid totalSize: {e}")))?,
                );
            }
            Some("isLast") => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("isLast: {e}")))?;
                chunk_is_last = Some(matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                ));
            }
            Some("file") => {
                if file_name.is_empty() {
                    if let Some(name) = field.file_name().map(str::to_string) {
                        file_name = name;
                    }
                }
                file_bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| ApiError(anyhow::anyhow!("file bytes: {e}")))?
                        .to_vec(),
                );
            }
            _ => {}
        }
    }

    if conversation_id.is_empty() || attachment_id.is_empty() {
        return Err(ApiError(anyhow::anyhow!(
            "conversationId and attachmentId required"
        )));
    }
    require_conversation_access(&state, &conversation_id)?;
    if file_name.is_empty() {
        return Err(ApiError(anyhow::anyhow!(
            "fileName required (field or multipart filename)"
        )));
    }
    let bytes = file_bytes.ok_or_else(|| ApiError(anyhow::anyhow!("file field required")))?;
    let uid = state
        .core
        .active_platform_auth()
        .platform_user_id()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError(anyhow::anyhow!("platform_login_required")))?;

    let chunk_mode =
        chunk_offset.is_some() || chunk_total_size.is_some() || chunk_is_last.is_some();
    if !chunk_mode {
        pointer_core::media::ensure_composer_attachment_size(bytes.len() as u64, &file_name)
            .map_err(ApiError::from)?;
        state
            .core
            .session_index
            .ensure_session_user_id(&conversation_id, &uid)
            .map_err(ApiError::from)?;
        log::info!(
            "save-attachment multipart conv={} id={} name={} bytes={}",
            conversation_id,
            attachment_id,
            file_name,
            bytes.len()
        );
        let storage_rel_path = pointer_core::media::save_attachment_bytes(
            &conversation_id,
            &attachment_id,
            &bytes,
            &file_name,
        )
        .map_err(ApiError::from)?;
        return Ok(Json(SaveChatAttachmentResponse {
            storage_rel_path: Some(storage_rel_path),
            next_offset: None,
        }));
    }

    let (Some(offset), Some(total_size), Some(is_last)) =
        (chunk_offset, chunk_total_size, chunk_is_last)
    else {
        return Err(ApiError(anyhow::anyhow!(
            "offset, totalSize and isLast are required for chunked upload"
        )));
    };
    if offset > 0 {
        let root = attachment_upload::temp_root();
        let check_conv = conversation_id.clone();
        let check_att = attachment_id.clone();
        let completed = tokio::task::spawn_blocking(move || {
            attachment_upload::completed_upload(&root, &check_conv, &check_att)
        })
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("join upload check: {e}")))?
        .map_err(ApiError::from)?;
        if let Some(storage_rel_path) = completed {
            return Ok(Json(SaveChatAttachmentResponse {
                storage_rel_path: Some(storage_rel_path),
                next_offset: None,
            }));
        }
    }
    pointer_core::media::ensure_composer_attachment_size(total_size, &file_name)
        .map_err(ApiError::from)?;
    let end = offset
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| ApiError(anyhow::anyhow!("upload offset overflow")))?;
    if end > total_size {
        return Err(ApiError(anyhow::anyhow!(
            "upload_offset_invalid: chunk end {end} exceeds total {total_size}"
        )));
    }
    if is_last && end != total_size {
        return Err(ApiError(anyhow::anyhow!(
            "upload_size_mismatch: last chunk ends at {end}, want {total_size}"
        )));
    }
    state
        .core
        .session_index
        .ensure_session_user_id(&conversation_id, &uid)
        .map_err(ApiError::from)?;

    let root = attachment_upload::temp_root();
    let next_offset = {
        let append_root = root.clone();
        let append_conv = conversation_id.clone();
        let append_att = attachment_id.clone();
        tokio::task::spawn_blocking(move || {
            attachment_upload::append_chunk(
                &append_root,
                &append_conv,
                &append_att,
                offset,
                total_size,
                &bytes,
            )
        })
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("join upload append: {e}")))?
        .map_err(ApiError::from)?
    };
    let finalize = is_last || next_offset >= total_size;
    if !finalize {
        log::info!(
            "save-attachment chunk conv={} id={} offset={} next={} total={}",
            conversation_id,
            attachment_id,
            offset,
            next_offset,
            total_size
        );
        return Ok(Json(SaveChatAttachmentResponse {
            storage_rel_path: None,
            next_offset: Some(next_offset),
        }));
    }
    let finalize_root = root.clone();
    let finalize_conv = conversation_id.clone();
    let finalize_att = attachment_id.clone();
    let finalize_name = file_name.clone();
    let storage_rel_path = tokio::task::spawn_blocking(move || {
        attachment_upload::finalize_upload(
            &finalize_root,
            &finalize_conv,
            &finalize_att,
            &finalize_name,
            total_size,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("join upload finalize: {e}")))?
    .map_err(ApiError::from)?;
    log::info!(
        "save-attachment chunked conv={} id={} name={} bytes={}",
        conversation_id,
        attachment_id,
        file_name,
        total_size
    );
    Ok(Json(SaveChatAttachmentResponse {
        storage_rel_path: Some(storage_rel_path),
        next_offset: None,
    }))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadVideoOssResponse {
    remote_url: String,
    oss_object_key: String,
    storage_rel_path: Option<String>,
}

async fn upload_composer_video_oss(
    State(state): State<ServerState>,
    mut multipart: Multipart,
) -> Result<Json<UploadVideoOssResponse>, ApiError> {
    require_platform_access(&state)?;
    let mut conversation_id = String::new();
    let mut attachment_id = String::new();
    let mut file_name = String::new();
    let mut mime_type = String::from("video/mp4");
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut compress = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("multipart: {e}")))?
    {
        match field.name() {
            Some("conversationId") => {
                conversation_id = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("conversationId: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("attachmentId") => {
                attachment_id = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("attachmentId: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("fileName") => {
                file_name = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("fileName: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("mimeType") => {
                let t = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("mimeType: {e}")))?
                    .trim()
                    .to_string();
                if !t.is_empty() {
                    mime_type = t;
                }
            }
            Some("compress") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("compress: {e}")))?
                    .trim()
                    .to_ascii_lowercase();
                compress = matches!(v.as_str(), "1" | "true" | "yes");
            }
            Some("file") => {
                file_bytes = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| ApiError(anyhow::anyhow!("file bytes: {e}")))?
                        .to_vec(),
                );
            }
            _ => {}
        }
    }

    if attachment_id.is_empty() || file_name.is_empty() {
        return Err(ApiError(anyhow::anyhow!(
            "attachmentId and fileName required"
        )));
    }
    require_conversation_access(&state, &conversation_id)?;
    let bytes = file_bytes.ok_or_else(|| ApiError(anyhow::anyhow!("file field required")))?;
    let settings = state.core.effective_settings();
    let last_pct = std::sync::Arc::new(std::sync::Mutex::new(0u32));
    let attachment_id_log = attachment_id.clone();
    let on_progress: std::sync::Arc<dyn Fn(u64, u64) + Send + Sync> =
        std::sync::Arc::new(move |loaded, total| {
            let pct = if total == 0 {
                0
            } else {
                ((loaded.saturating_mul(100)) / total).min(100) as u32
            };
            let mut last = last_pct.lock().expect("progress mutex");
            if pct != *last {
                *last = pct;
                log::info!("upload-video-oss {attachment_id_log}: {pct}% ({loaded}/{total})");
            }
        });
    let result = pointer_core::media::upload_composer_video_bytes(
        &settings.media_oss,
        &attachment_id,
        &bytes,
        &file_name,
        &mime_type,
        compress,
        Some(conversation_id.trim()).filter(|c| !c.is_empty()),
        0,
        on_progress,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(Json(UploadVideoOssResponse {
        remote_url: result.remote_url,
        oss_object_key: result.object_key,
        storage_rel_path: result.storage_rel_path,
    }))
}

fn monitor_list_uses_host_display(tier: Option<pointer_core::env::provider::Tier>) -> bool {
    matches!(tier, None | Some(pointer_core::env::provider::Tier::Local))
}

fn list_host_monitors_or_empty(
    uid: &str,
    lister: impl FnOnce() -> anyhow::Result<Vec<ComputerMonitor>>,
) -> Vec<ComputerMonitor> {
    match lister() {
        Ok(monitors) => monitors,
        Err(err) => {
            log::warn!(
                "list_computer_monitors: host monitor enumeration failed uid={uid}: {err:#}; returning empty list"
            );
            Vec::new()
        }
    }
}

async fn list_computer_monitors(
    State(state): State<ServerState>,
) -> Result<Json<Vec<ComputerMonitor>>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let tier = pointer_core::env::tier_for_user(&uid);
    if !monitor_list_uses_host_display(tier) {
        log::info!(
            "list_computer_monitors: skip host enumeration uid={uid} tier={tier:?} (desktop comes from session environment)"
        );
        return Ok(Json(Vec::new()));
    }
    if !pointer_core::agents::computer::screen::host_display_available() {
        log::warn!(
            "list_computer_monitors: host display unavailable uid={uid} tier={tier:?}: {}; returning empty list; hint: container deployments should set environment.admin_tier=inherit or accounts.<uid>=desktop",
            pointer_core::agents::computer::screen::host_display_probe_error().unwrap_or("unknown")
        );
        return Ok(Json(Vec::new()));
    }
    let monitors = tokio::task::spawn_blocking(move || {
        list_host_monitors_or_empty(&uid, pointer_core::agents::computer::screen::list_monitors)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("list monitors task failed: {e}")))?;
    Ok(Json(monitors))
}

#[derive(Deserialize)]
struct SetMonitorPayload {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default, rename = "monitorId")]
    monitor_id: Option<String>,
}

async fn set_computer_conversation_monitor(
    State(state): State<ServerState>,
    Json(payload): Json<SetMonitorPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &payload.conversation_id)?;
    state
        .core
        .computer_state
        .set_conversation_monitor(&payload.conversation_id, payload.monitor_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn confirm_computer_monitor_pick(
    State(state): State<ServerState>,
    axum::extract::Path(conversation_id): axum::extract::Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    if state.core.confirm_computer_monitor_pick(&conversation_id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::from(anyhow::anyhow!("no pending monitor pick")))
    }
}

async fn cancel_computer_monitor_pick(
    State(state): State<ServerState>,
    axum::extract::Path(conversation_id): axum::extract::Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    if state.core.cancel_computer_monitor_pick(&conversation_id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::from(anyhow::anyhow!("no pending monitor pick")))
    }
}

/// pointer-server web: conversation history requires a logged-in browser session.
fn require_platform_login(state: &ServerState) -> Result<(), ApiError> {
    if state.core.active_platform_auth().session_view().logged_in {
        return Ok(());
    }
    if pointer_core::deployment_mode::is_standalone() {
        return Err(ApiError(anyhow::anyhow!("local_login_required")));
    }
    Err(ApiError(anyhow::anyhow!("platform_login_required")))
}

fn require_allowed_platform_user(state: &ServerState) -> Result<(), ApiError> {
    if pointer_core::deployment_mode::is_standalone()
        && pointer_core::web_request_auth::is_local_scoped_session()
    {
        return Ok(());
    }
    if !pointer_core::server_access::access_restriction_enabled() {
        return Ok(());
    }
    let user_id = state
        .core
        .active_platform_auth()
        .platform_user_id()
        .ok_or_else(|| ApiError(anyhow::anyhow!("platform_login_required")))?;
    pointer_core::server_access::ensure_user_allowed(&user_id).map_err(|_| {
        log::warn!("server_access: rejected API request for user_id={user_id}");
        ApiError(anyhow::anyhow!("server_access_denied"))
    })
}

pub(crate) fn require_platform_access(state: &ServerState) -> Result<(), ApiError> {
    require_platform_login(state)?;
    require_allowed_platform_user(state)
}

/// Current browser session user id (SSO `sub` / OAuth id / `local-admin`), or empty.
pub(crate) fn platform_session_user_id(state: &ServerState) -> String {
    state
        .core
        .active_platform_auth()
        .platform_user_id()
        .unwrap_or_default()
}

/// 聊天媒体按会话 owner 的用户树解析（`data:workspaces/...` 没有会话段）。
fn chat_media_user_id(state: &ServerState, conversation_id: Option<&str>) -> String {
    pointer_core::user_storage::media_actor_for_conversation(
        &platform_session_user_id(state),
        conversation_id,
    )
}

/// Web 入口统一的会话归属校验。
///
/// 会话 id 是客户端可传的，而 `session_inner` 用**会话行 uid** 解析整条回合的运行身份
/// （档位 / 工作区 / 凭据 / 设置）。所以任何按会话 id 取数或跑回合的 Web 路由，
/// 入口处都要先确认这个会话属于当前请求身份，否则普通用户 B 传 A 的会话 id
/// 就能以 A 的身份跑完整个回合。
///
/// 规则见 [`conversation_access_decision`]；这里只负责取「会话行 uid」和「请求身份」。
pub(crate) fn require_conversation_access(
    state: &ServerState,
    conversation_id: &str,
) -> Result<(), ApiError> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        return Ok(());
    }
    let stored = stored_conversation_user_id(conversation_id);
    conversation_access_decision(
        conversation_id,
        &platform_session_user_id(state),
        stored.as_deref(),
        state.core.is_admin_session(),
    )
}

/// 会话行 uid；没有这一行或读库失败都返回 `None`（等价于「归属为空」）。
pub(crate) fn stored_conversation_user_id(conversation_id: &str) -> Option<String> {
    match pointer_core::conversation_store::global_store()
        .and_then(|store| store.session_user_id(conversation_id))
    {
        Ok(uid) => non_empty_uid(&uid),
        Err(e) => {
            log::warn!(
                "conversation access: 读取会话归属失败 conversation_id={conversation_id}: {e:#}"
            );
            None
        }
    }
}

fn non_empty_uid(uid: &str) -> Option<String> {
    let uid = uid.trim();
    (!uid.is_empty()).then(|| uid.to_string())
}

/// 截图键里的会话段。新键是 `data:captures/{日期}/{会话}/{文件}`，
/// 旧键是 `{日期}/{会话}/{文件}`。解析不出就拒绝，不能当成没有归属放行。
fn capture_rel_conversation_id(rel: &str) -> Option<String> {
    pointer_core::agents::computer::capture_debug::capture_conversation_id(rel)
}

/// 解析会话段，解析不出就报错（**不**放行）。
fn capture_rel_conversation_id_required(rel: &str) -> Result<String, ApiError> {
    capture_rel_conversation_id(rel).ok_or_else(|| {
        ApiError(anyhow::anyhow!(
            "invalid_capture_rel_path: 截图路径不符合预期格式（应为 YYYY-MM-DD/conversation_id/…）：{rel}"
        ))
    })
}

/// `computer-captures/` 截图的归属校验：会话段必须属于当前请求身份（管理员代看放行）。
fn require_capture_rel_access(state: &ServerState, rel: &str) -> Result<(), ApiError> {
    let conversation_id = capture_rel_conversation_id_required(rel)?;
    require_conversation_access(state, &conversation_id)
}

/// 归属判定（纯函数，单测直接喂会话行 uid）。
///
/// - 会话行 uid 为空（历史 / IM / cron / webhook 建的会话）→ 放行：下游按请求身份解析，
///   不会因为「归属为空」借到别人的权限。
/// - 会话行 uid == 请求身份 → 放行。
/// - 不等且请求方是管理员 → 放行（管理员代看代操作是既有能力，与 `ListScope::All` 同口径）。
/// - 其余（含请求身份为空）→ 403，且不产生任何副作用。
fn conversation_access_decision(
    conversation_id: &str,
    request_user_id: &str,
    stored_user_id: Option<&str>,
    is_admin: bool,
) -> Result<(), ApiError> {
    let Some(stored) = stored_user_id.and_then(non_empty_uid) else {
        return Ok(());
    };
    if non_empty_uid(request_user_id).as_deref() == Some(stored.as_str()) {
        return Ok(());
    }
    if is_admin {
        log::info!(
            "conversation access: admin override conversation_id={conversation_id} owner={stored}"
        );
        return Ok(());
    }
    log::warn!(
        "conversation access: 拒绝跨用户访问 conversation_id={conversation_id} \
         request_user_id={request_user_id:?} owner={stored}"
    );
    Err(ApiError(anyhow::anyhow!(
        "conversation_access_denied: 会话不属于当前用户（conversation_id={conversation_id}）"
    )))
}

/// 会话媒体路径的归属校验。
///
/// `conversation-media` 新布局是 `{user_segment}/{conv}/{file}`，user 段就是上传者身份；
/// 旧布局（两段）没有身份段，按历史数据放行。`session-sandboxes/{user}/…` 的身份段在第 2 段，
/// `generated-media/` 是进程生成物，没有归属。
fn require_media_rel_access(state: &ServerState, rel: &str) -> Result<(), ApiError> {
    let rel = rel.trim().trim_start_matches('/');
    let user_segment = match media_rel_user_segment(rel) {
        Ok(segment) => segment,
        // 解析不了就不是会话媒体路径（下游的路径校验会拒绝），不在这里猜。
        Err(MediaRelSegmentError::NotMedia) => return Ok(()),
        // 是用户卷路径但查不到会话归属：读路径同样查不到，这里直接拒绝，不猜。
        Err(MediaRelSegmentError::UnresolvedOwner(error)) => {
            log::warn!("media access: 会话归属查询失败 rel={rel}: {error:#}");
            return Err(ApiError(anyhow::anyhow!(
                "conversation_access_denied: 无法确认媒体归属（rel={rel}）"
            )));
        }
    };
    media_segment_decision(
        rel,
        user_segment.as_deref(),
        &platform_session_user_id(state),
        state.core.is_admin_session(),
    )
}

/// `mediaRef` 可以是 `pointer-media://` URI、app-data 相对路径或绝对路径：
/// 能落到会话媒体目录里的都要过归属校验。
fn require_media_ref_access(state: &ServerState, media_ref: &str) -> Result<(), ApiError> {
    let trimmed = media_ref.trim();
    let rel = trimmed
        .strip_prefix(pointer_core::media::MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(trimmed);
    if rel.is_empty() {
        return Ok(());
    }
    if !pointer_core::media::is_user_filesystem_path(rel) {
        return require_media_rel_access(state, rel);
    }
    // 绝对 / `~/` 路径：只有落在 `conversation-media/` 里才按会话媒体判归属。
    let Ok(path) = pointer_core::media::resolve::resolve_local_media_path(rel) else {
        return Ok(());
    };
    match pointer_core::media::store::conversation_media_abs_to_rel(&path) {
        Some(rel) => require_media_rel_access(state, &rel),
        None => Ok(()),
    }
}

/// 媒体相对路径的分类失败原因。
#[derive(Debug)]
enum MediaRelSegmentError {
    /// 不是可分类的会话媒体路径（下游路径校验会拒绝）。
    NotMedia,
    /// 是用户卷路径，但会话归属查不出来（存储不可用）→ 必须拒绝。
    UnresolvedOwner(anyhow::Error),
}

/// 从媒体相对路径里取出身份段（`None` = 没有身份段，按历史数据放行）。
///
/// `data:` / `home:` 用户卷路径（附件写入格式）没有「身份段」：第 1 段是根类型
/// （`data:attachments`）。这类路径的归属在 rel 自带的**会话段**上，按会话查所有者。
fn media_rel_user_segment(rel: &str) -> Result<Option<String>, MediaRelSegmentError> {
    use pointer_core::media::store::{
        is_app_data_subtree_rel, GENERATED_MEDIA_PREFIX, SESSION_SANDBOXES_PREFIX,
    };
    if rel.is_empty() {
        return Err(MediaRelSegmentError::NotMedia);
    }
    if rel.starts_with(GENERATED_MEDIA_PREFIX) {
        return Ok(None);
    }
    if let Some(rest) = rel.strip_prefix(SESSION_SANDBOXES_PREFIX) {
        return Ok(rest
            .split('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string));
    }
    if is_app_data_subtree_rel(rel) {
        return Err(MediaRelSegmentError::NotMedia);
    }
    if let Ok(stored) = pointer_core::user_data_paths::UserRelPath::decode(rel) {
        // New id-bucket layout (`data:attachments/{id[..4]}/{id}_{name}`): the
        // bucket is an id prefix, not a conversation — owner comes from the table.
        if let Some(id) = pointer_core::media::layout::bucketed_attachment_id_from_user_rel(&stored)
        {
            return user_rel_owner_segment_for_bucket(&id)
                .map(Some)
                .map_err(MediaRelSegmentError::UnresolvedOwner);
        }
        return user_rel_owner_segment(&stored).map_err(MediaRelSegmentError::UnresolvedOwner);
    }
    let parsed = pointer_core::media::layout::parse_storage_rel(rel)
        .map_err(|_| MediaRelSegmentError::NotMedia)?;
    if parsed.legacy {
        return Ok(None);
    }
    Ok(Some(parsed.user_segment))
}

/// 用户卷路径（`data:` / `home:`）的归属段。
///
/// `Ok(None)` = rel 里没有会话段（例如 `data:memories/…`）：维持「无身份段」语义，
/// 不改变其它行为。有会话段时按会话查所有者，返回其 `user_storage_segment`
/// ——匿名会话（所有者 uid 为空）得到 `_anonymous`，与既有共享语义一致。
fn user_rel_owner_segment(
    stored: &pointer_core::user_data_paths::UserRelPath,
) -> anyhow::Result<Option<String>> {
    user_rel_owner_segment_with(stored, pointer_core::user_storage::session_user_id_for_conversation)
}

/// Id-bucketed attachment rel 的归属段：按附件 id 查 `attachments` 表的 owner。
fn user_rel_owner_segment_for_bucket(id: &str) -> anyhow::Result<String> {
    user_rel_owner_segment_for_bucket_with(id, pointer_core::media::scope::attachment_owner_user_id)
}

/// [`user_rel_owner_segment_for_bucket`] 的显式查表版本（测试用，避免依赖会话库）。
fn user_rel_owner_segment_for_bucket_with(
    id: &str,
    lookup: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<String> {
    let uid = lookup(id)?;
    Ok(pointer_core::user_storage::user_storage_segment(&uid))
}

/// [`user_rel_owner_segment`] 的显式查表版本（测试用，避免依赖会话库）。
fn user_rel_owner_segment_with(
    stored: &pointer_core::user_data_paths::UserRelPath,
    lookup: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<Option<String>> {
    let conv = pointer_core::media::store::conversation_segment_from_user_rel(stored);
    if conv.is_empty() {
        return Ok(None);
    }
    let uid = lookup(&conv)?;
    Ok(Some(pointer_core::user_storage::user_storage_segment(&uid)))
}

/// 媒体身份段判定（纯函数）。`None` / `_anonymous` / 本人 / 管理员 → 放行。
fn media_segment_decision(
    rel: &str,
    user_segment: Option<&str>,
    request_user_id: &str,
    is_admin: bool,
) -> Result<(), ApiError> {
    let Some(segment) = user_segment.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if segment == pointer_core::session_sandbox::ANONYMOUS_SEGMENT {
        return Ok(());
    }
    if segment == pointer_core::user_storage::user_storage_segment(request_user_id) {
        return Ok(());
    }
    if is_admin {
        log::info!("media access: admin override rel={rel} owner_segment={segment}");
        return Ok(());
    }
    log::warn!(
        "media access: 拒绝跨用户读取 rel={rel} request_user_id={request_user_id:?} \
         owner_segment={segment}"
    );
    Err(ApiError(anyhow::anyhow!(
        "conversation_access_denied: 媒体文件不属于当前用户（rel={rel}）"
    )))
}

#[cfg(test)]
mod conversation_access_tests {
    use super::*;

    fn status_of(err: ApiError) -> StatusCode {
        err.into_response().status()
    }

    /// 普通用户 B 拿着 A 的会话 id 跑回合：必须 403。
    /// `send_chat` 入口处第一句就是这条校验，`?` 直接返回——`dispatcher.dispatch`
    /// 拿不到 `TriggerRequest`，整个回合不会发车（无副作用）。
    #[test]
    fn other_users_conversation_is_forbidden() {
        let err = conversation_access_decision("conv-a", "user-b", Some("user-a"), false)
            .expect_err("cross-user access must be rejected");
        assert_eq!(status_of(err), StatusCode::FORBIDDEN);
    }

    #[test]
    fn own_conversation_is_allowed() {
        assert!(conversation_access_decision("conv-a", "user-a", Some("user-a"), false).is_ok());
    }

    /// 管理员代看代操作是既有能力（`ListScope::All` 同口径）。
    #[test]
    fn admin_can_use_another_users_conversation() {
        assert!(conversation_access_decision("conv-a", "admin", Some("user-a"), true).is_ok());
    }

    /// 会话行 uid 为空：历史 / IM / cron / webhook 建的会话，按请求身份解析，放行。
    #[test]
    fn conversation_without_owner_is_allowed() {
        assert!(conversation_access_decision("conv-a", "user-b", None, false).is_ok());
        assert!(conversation_access_decision("conv-a", "user-b", Some(""), false).is_ok());
        assert!(conversation_access_decision("conv-a", "user-b", Some("   "), false).is_ok());
    }

    /// 取不到请求身份（空 uid）时不放行有归属的会话——放行等于提权。
    #[test]
    fn unknown_request_identity_fails_closed() {
        let err = conversation_access_decision("conv-a", "", Some("user-a"), false)
            .expect_err("empty request identity must not borrow the owner");
        assert_eq!(status_of(err), StatusCode::FORBIDDEN);
        assert!(conversation_access_decision("conv-a", "  ", Some("user-a"), false).is_err());
    }

    /// 与 `normalize_session_user_id` 同口径：比较前 trim。
    #[test]
    fn owner_comparison_is_trimmed() {
        assert!(
            conversation_access_decision("conv-a", " user-a ", Some("user-a\n"), false).is_ok()
        );
    }

    // ---- computer 截图（computer-captures/）归属 ----

    /// 正常写盘布局 `{YYYY-MM-DD}/{conversation_id}/{file}` 能解析出会话段；
    /// 分隔符归一、子目录（文件名之后再分层）也认。
    #[test]
    fn capture_rel_path_resolves_conversation_segment() {
        assert_eq!(
            capture_rel_conversation_id("2026-11-21/conv-a/round_1_1729_screen.jpg").as_deref(),
            Some("conv-a")
        );
        assert_eq!(
            capture_rel_conversation_id("  /2026-11-21/conv-a/sub/round_1_screen.jpg  ").as_deref(),
            Some("conv-a")
        );
        assert_eq!(
            capture_rel_conversation_id(r"2026-11-21\conv-a\round_1_screen.jpg").as_deref(),
            Some("conv-a")
        );
        assert_eq!(
            capture_rel_conversation_id("data:captures/2026-11-21/conv-a/round_1_screen.jpg")
                .as_deref(),
            Some("conv-a")
        );
        assert!(capture_rel_conversation_id("/Users/someone/secret.pdf").is_none());
    }

    /// 解析不出会话段的路径必须**拒绝**（不是放行）：`locate/` 调试目录、旧的两段布局、
    /// 缺文件名、`..` 穿越、空路径。
    #[test]
    fn capture_rel_path_without_conversation_segment_is_rejected() {
        for rel in [
            "",
            "   ",
            "round_1_screen.jpg",
            "conv-a/round_1_screen.jpg",
            "locate/69fc0b0c_010_001_screen.jpg",
            "2026-11-21/conv-a",
            "2026-11-21/../conv-a/screen.jpg",
            "2026-11-21//screen.jpg",
            "20261121/conv-a/screen.jpg",
        ] {
            assert!(
                capture_rel_conversation_id(rel).is_none(),
                "{rel:?} 必须解析不出会话段（调用方据此拒绝，而不是放行）"
            );
        }
    }
    /// 解析出的会话段走统一的归属判定：普通用户 B 读 A 的截图 → 403，本人 / 管理员 → 放行。
    #[test]
    fn capture_rel_path_ownership_follows_conversation_access() {
        let conversation_id =
            capture_rel_conversation_id("2026-11-21/conv-a/round_1_1729_screen.jpg")
                .expect("正常布局必须解析出会话段");
        let err = conversation_access_decision(&conversation_id, "user-b", Some("user-a"), false)
            .expect_err("跨用户读截图必须拒绝");
        assert_eq!(status_of(err), StatusCode::FORBIDDEN);
        assert!(
            conversation_access_decision(&conversation_id, "user-a", Some("user-a"), false).is_ok()
        );
        assert!(
            conversation_access_decision(&conversation_id, "admin", Some("user-a"), true).is_ok()
        );
    }

    /// 解析不出会话段 → 400（请求形状不对），而不是读文件。
    #[test]
    fn capture_rel_path_unparseable_is_bad_request() {
        let err = capture_rel_conversation_id_required("locate/69fc0b0c_010_001_screen.jpg")
            .expect_err("locate 目录没有会话段，必须拒绝");
        assert_eq!(status_of(err), StatusCode::BAD_REQUEST);
    }

    /// computer 路由的登录校验必须留在 handler 里，且在归属校验之前。
    ///
    /// 用源码扫描而不是发 HTTP：handler 需要完整 `ServerState`（dispatcher / gateway /
    /// 会话存储 / 各登录态），单测里搭不出来。这里锁的是「守卫存在且排在归属校验前面」，
    /// 新增 computer 路由漏掉 `require_platform_access` 会立刻失败。
    ///
    /// `/api/computer/locate` 是刻意例外：P0 评测端点由 `POINTER_P0_ENDPOINT=1` 显式开启，
    /// 评测脚本不带登录凭据（`scripts/p0_locate_eval.mjs`），加了登录校验脚本就跑不了。
    #[test]
    fn computer_routes_guard_login_before_ownership() {
        let source = include_str!("main.rs");
        for handler in [
            "preview_computer_annotated_screen",
            "preview_computer_round_screen",
            "list_computer_monitors",
            "set_computer_conversation_monitor",
            "confirm_computer_monitor_pick",
            "cancel_computer_monitor_pick",
        ] {
            let marker = format!("async fn {handler}(");
            let start = source
                .find(&marker)
                .unwrap_or_else(|| panic!("{handler} 不在 main.rs 里了"));
            let body_start = start
                + source[start..]
                    .find("{\n")
                    .unwrap_or_else(|| panic!("{handler} 找不到函数体"));
            let body = &source[body_start..];
            let body_end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
            let body = &body[..body_end];
            let guard = body
                .find("require_platform_access(&state)?")
                .unwrap_or_else(|| panic!("{handler} 缺少 require_platform_access(&state)?"));
            for ownership in [
                "require_conversation_access(",
                "require_capture_rel_access(",
            ] {
                if let Some(pos) = body.find(ownership) {
                    assert!(
                        guard < pos,
                        "{handler}: 登录校验必须排在归属校验（{ownership}）之前"
                    );
                }
            }
        }
    }

    // ---- 媒体路径归属 ----

    #[test]
    fn media_rel_segment_follows_the_layout() {
        // 新布局 `{user}/{conv}/{file}`
        assert_eq!(
            media_rel_user_segment("user-a/conv-1/a.png")
                .unwrap()
                .as_deref(),
            Some("user-a")
        );
        // 旧布局（两段）没有身份段
        assert_eq!(media_rel_user_segment("conv-1/a.png").unwrap(), None);
        // 沙箱附件：身份段在第 2 段
        assert_eq!(
            media_rel_user_segment("session-sandboxes/user-a/conv-1/attachments/x.png")
                .unwrap()
                .as_deref(),
            Some("user-a")
        );
        // 进程生成物没有归属
        assert_eq!(
            media_rel_user_segment("generated-media/charts/a.png").unwrap(),
            None
        );
        assert!(media_rel_user_segment("").is_err());
    }

    /// `data:` / `home:` 用户卷路径：第 1 段是根类型，归属在会话段上。
    #[test]
    fn user_rel_owner_segment_follows_the_conversation_segment() {
        use pointer_core::user_data_paths::UserRelPath;
        use pointer_core::user_storage::user_storage_segment;

        let owner = user_storage_segment("user-a");
        for (rel, expected_conv) in [
            ("data:attachments/conv-a/pic.png", "conv-a"),
            ("data:media/chat/conv-a/clip.mp4", "conv-a"),
            ("data:media/generated/conv-a/out.png", "conv-a"),
            ("data:captures/2026-01-01/conv-a/shot.png", "conv-a"),
            ("home:attachments/conv-a/pic.png", "conv-a"),
        ] {
            let stored = UserRelPath::decode(rel).expect("decode user rel");
            let segment = user_rel_owner_segment_with(&stored, |conv| {
                assert_eq!(conv, expected_conv, "会话段取错 rel={rel}");
                Ok("user-a".to_string())
            })
            .expect("owner segment");
            assert_eq!(segment.as_deref(), Some(owner.as_str()), "rel={rel}");
        }

        // 没有会话段（`data:memories/…`）：保持「无身份段」语义，且不查库。
        let stored = UserRelPath::decode("data:memories/x.md").expect("decode");
        assert_eq!(
            user_rel_owner_segment_with(&stored, |_| panic!("不该查会话归属")).expect("none"),
            None
        );
    }

    /// 新 id 分桶附件路径：归属按附件 id 查表，不把 bucket 当会话 id。
    #[test]
    fn bucketed_attachment_rel_owner_comes_from_the_table() {
        use pointer_core::media::layout::bucketed_attachment_id_from_user_rel;
        use pointer_core::media::store::conversation_segment_from_user_rel;
        use pointer_core::user_data_paths::UserRelPath;
        use pointer_core::user_storage::user_storage_segment;

        let stored = UserRelPath::decode("data:attachments/ab12/ab1234567890_pic.png")
            .expect("decode user rel");
        let id = bucketed_attachment_id_from_user_rel(&stored).expect("bucket id");
        assert_eq!(id, "ab1234567890");
        assert_eq!(conversation_segment_from_user_rel(&stored), "");
        assert_eq!(
            user_rel_owner_segment_with(&stored, |_| panic!("bucket must not be a conversation"))
                .expect("no conv segment"),
            None
        );

        let segment = user_rel_owner_segment_for_bucket_with(&id, |lookup_id| {
            assert_eq!(lookup_id, "ab1234567890");
            Ok("user-a".to_string())
        })
        .expect("owner segment");
        assert_eq!(segment, user_storage_segment("user-a"));

        // Non-bucket legacy path still resolves through the conversation segment.
        let legacy = UserRelPath::decode("data:attachments/conv-a/ab1234567890_pic.png")
            .expect("decode legacy");
        assert!(bucketed_attachment_id_from_user_rel(&legacy).is_none());
    }

    /// 用户卷路径不再被 `parse_storage_rel` 误判成「第 1 段是身份」。
    ///
    /// 回归背景：`data:attachments/{conv}/{file}` 曾解析出身份段 `data:attachments`，
    /// 非管理员读自己的附件被判 403。真实归属查询要会话库（单测里没有），
    /// 会话段→身份段的换算由 [`user_rel_owner_segment_follows_the_conversation_segment`] 覆盖。
    #[test]
    fn user_rel_is_not_read_as_its_own_identity_segment() {
        assert_eq!(
            media_rel_user_segment("data:memories/x.md").unwrap(),
            None,
            "无会话段的用户卷路径必须按「无身份段」处理"
        );
    }

    /// A 的会话附件：A 放行、B 403、管理员放行、空身份拒绝。
    #[test]
    fn user_volume_media_is_owned_by_the_conversation_owner() {
        use pointer_core::user_data_paths::UserRelPath;

        let rel = "data:attachments/conv-a/pic.png";
        let stored = UserRelPath::decode(rel).expect("decode");
        let segment = user_rel_owner_segment_with(&stored, |conv| {
            assert_eq!(conv, "conv-a");
            Ok("user-a".to_string())
        })
        .expect("owner")
        .expect("segment");

        assert!(media_segment_decision(rel, Some(&segment), "user-a", false).is_ok());
        assert_eq!(
            status_of(
                media_segment_decision(rel, Some(&segment), "user-b", false)
                    .expect_err("cross-user user-volume read must be rejected")
            ),
            StatusCode::FORBIDDEN
        );
        assert!(media_segment_decision(rel, Some(&segment), "admin", true).is_ok());
        assert!(media_segment_decision(rel, Some(&segment), "", false).is_err());
        // 匿名会话的所有者段仍是共享语义。
        let anon = user_rel_owner_segment_with(&stored, |_| Ok(String::new()))
            .expect("anon")
            .expect("segment");
        assert_eq!(
            anon,
            pointer_core::session_sandbox::ANONYMOUS_SEGMENT.to_string()
        );
        assert!(media_segment_decision(rel, Some(&anon), "user-b", false).is_ok());
    }

    #[test]
    fn media_owner_decision_rejects_cross_user() {
        let err = media_segment_decision("user-a/conv-1/a.png", Some("user-a"), "user-b", false)
            .expect_err("cross-user media read must be rejected");
        assert_eq!(status_of(err), StatusCode::FORBIDDEN);
    }

    /// 附件 GET 的回落必须是「该用户数据卷的宿主视图」。
    ///
    /// 回归背景：曾回落 `user_ctx::get_or_create`，容器档位下它走 `ensure_user_env`
    /// （不建容器），会话没跑过回合 / 沙箱被空闲淘汰时直接报「还没有已创建的沙箱」，
    /// 附件预览 / 下载 / 流播整片 500。这里锁住回落形态，防止再改回去。
    #[test]
    fn chat_media_env_falls_back_to_the_user_volume_host_view() {
        let source = include_str!("main.rs");
        let start = source
            .find("fn chat_media_env(")
            .expect("chat_media_env 不在 main.rs 里了");
        let body = &source[start..];
        let end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
        let body = &body[..end];
        assert!(
            body.contains("user_host_view_env_for("),
            "回落必须是用户数据卷的宿主视图（只挂该用户 home，匿名会话按 conversation 隔离）"
        );
        assert!(
            !body.contains("get_or_create"),
            "回落不能建环境：容器档位下 `get_or_create` 报「还没有已创建的沙箱」→ 500"
        );
    }

    /// 聊天媒体的 `data:workspaces/...` 没有会话段，三个接口都必须按会话 owner
    /// 解析用户树，不能直接用当前 Web 登录身份（`local-admin` / 管理员会读错树）。
    #[test]
    fn chat_media_handlers_resolve_actor_from_conversation_owner() {
        let source = include_str!("main.rs");
        for name in ["preview_chat_media", "download_chat_media", "stream_chat_media"] {
            let start = source
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} 不在 main.rs 里了"));
            let body = &source[start..];
            let end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
            let body = &body[..end];
            assert!(
                body.contains("chat_media_user_id(&state"),
                "{name} 必须按会话 owner 解析媒体 actor"
            );
        }
    }

    /// media-ref 预览/下载的阻塞线程必须按会话重放缓存环境。
    ///
    /// 回归背景：`preview_media_ref` 的绝对路径解析走 `resolve_local_media_path`
    /// → `accept_host_media_path`，读的是线程绑定的会话。桌面端命令已补
    /// `bind_cached`，Web 端当时漏了，刷新后的图片附件退化成文件胶囊。
    #[test]
    fn media_ref_handlers_bind_cached_conversation_env() {
        let source = include_str!("main.rs");
        for name in ["preview_media_ref", "download_media_ref"] {
            let start = source
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} 不在 main.rs 里了"));
            let body = &source[start..];
            let end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
            let body = &body[..end];
            let spawn = body
                .find("tokio::task::spawn_blocking(move ||")
                .unwrap_or_else(|| panic!("{name} 找不到阻塞闭包"));
            let blocking = &body[spawn..];
            assert!(
                blocking.contains("bind_cached"),
                "{name} 必须在阻塞闭包内按会话重放缓存环境（bind_cached）"
            );
        }
    }

    #[test]
    fn media_owner_decision_allows_own_shared_and_admin() {
        assert!(media_segment_decision("rel", Some("user-a"), "user-a", false).is_ok());
        assert!(media_segment_decision("rel", Some("_anonymous"), "user-b", false).is_ok());
        assert!(media_segment_decision("rel", None, "user-b", false).is_ok());
        assert!(media_segment_decision("rel", Some("user-a"), "admin", true).is_ok());
    }

    /// 空请求身份读别人有身份段的媒体：同样是提权，拒绝。
    #[test]
    fn media_owner_decision_fails_closed_without_identity() {
        assert!(media_segment_decision("rel", Some("user-a"), "", false).is_err());
    }
}

/// Sidebar / project list visibility: platform admin sees all users' rows.
///
/// 管理员判定走 `AppState::is_admin_session`（与设置入口、平台设置写入同一处），
/// 这里只把它翻译成 `ListScope`。
fn platform_list_scope(state: &ServerState) -> pointer_core::conversation_store::ListScope {
    let auth = state.core.active_platform_auth();
    pointer_core::conversation_store::ListScope::from_viewer(
        state.core.is_admin_session(),
        &auth.platform_user_id().unwrap_or_default(),
    )
}

pub(crate) fn require_platform_access_status(state: &ServerState) -> Result<(), StatusCode> {
    require_platform_access(state).map_err(|e| {
        let msg = e.0.to_string();
        if msg.contains("server_access_denied") {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::UNAUTHORIZED
        }
    })
}

async fn load_conversations(
    State(state): State<ServerState>,
) -> Result<Json<Vec<Conversation>>, ApiError> {
    require_platform_access(&state)?;
    // 会话读写是 sqlite（同步），进阻塞池：首屏会并发拉列表，别占 async worker。
    let conversations = tokio::task::spawn_blocking(storage::load_conversations)
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("conversations task failed: {e}")))?
        .map_err(ApiError)?;
    let messages: usize = conversations.iter().map(|c| c.messages.len()).sum();
    log::info!(
        "server: load_conversations conversations={} messages={messages}",
        conversations.len()
    );
    Ok(Json(conversations))
}

#[derive(Deserialize)]
struct ConversationMetasQuery {
    /// Cursor `updated_at_ms` (exclusive). Omit for the first page.
    cursor_updated_at: Option<i64>,
    /// Cursor `id` (exclusive, paired with `cursor_updated_at`).
    cursor_id: Option<String>,
    /// Page size (1..=500, default 50).
    limit: Option<i64>,
}

/// `GET /api/conversations/:id/summons` — 会话级召唤状态（专家插件已落库，技能为内存态一次性引用）。
async fn get_conversation_summons(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
) -> Result<Json<pointer_core::chat_service::SessionSummons>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    Ok(Json(state.core.session_summons(&conversation_id)))
}

/// `PUT /api/conversations/:id/summons` — 写入会话级召唤；空召唤等价清除。
async fn set_conversation_summons(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    Json(summons): Json<pointer_core::chat_service::SessionSummons>,
) -> Result<Json<pointer_core::chat_service::SessionSummons>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    Ok(Json(
        state.core.set_session_summons(&conversation_id, summons),
    ))
}

/// `GET /api/conversations/:id/meta` — single conversation meta (ListScope-aware).
/// Returns `null` when missing or outside the caller's sidebar visibility scope.
async fn load_conversation_meta_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
) -> Result<Json<Option<pointer_core::models::ConversationMeta>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let scope = platform_list_scope(&state);
    let id_for_task = conversation_id.clone();
    let meta = tokio::task::spawn_blocking(move || {
        storage::load_conversation_meta(&scope, &id_for_task)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation meta task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: load_conversation_meta id={} found={}",
        conversation_id,
        meta.is_some()
    );
    Ok(Json(meta))
}

/// `GET /api/conversations/meta` — cursor-paginated meta-only list (no messages).
/// Sort order: `(updated_at_ms DESC, id DESC)`. Pass `cursor_updated_at` +
/// `cursor_id` from the last row of the previous page to fetch the next.
async fn load_conversation_metas(
    State(state): State<ServerState>,
    Query(q): Query<ConversationMetasQuery>,
) -> Result<Json<Vec<pointer_core::models::ConversationMeta>>, ApiError> {
    require_platform_access(&state)?;
    let limit = q.limit.unwrap_or(50);
    let cursor = match (q.cursor_updated_at, q.cursor_id) {
        (Some(ts), Some(id)) => Some((ts, id)),
        (Some(_), None) | (None, Some(_)) => {
            return Err(ApiError::from(anyhow::anyhow!(
                "cursor_updated_at and cursor_id must both be set or both be omitted"
            )))
        }
        (None, None) => None,
    };
    let cursor_dbg = match &cursor {
        Some((ts, id)) => format!("({}, {})", ts, id),
        None => "none".to_string(),
    };
    let scope = platform_list_scope(&state);
    let metas = tokio::task::spawn_blocking(move || {
        storage::load_conversation_metas(&scope, cursor, limit)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation metas task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: load_conversation_metas cursor={} limit={} returned {} rows",
        cursor_dbg,
        limit,
        metas.len()
    );
    Ok(Json(metas))
}

#[derive(Deserialize)]
struct ProjectsQuery {
    cursor_last_activity_at: Option<i64>,
    cursor_id: Option<String>,
    limit: Option<i64>,
}

async fn load_sidebar_projects(
    State(state): State<ServerState>,
) -> Result<Json<Vec<pointer_core::models::Project>>, ApiError> {
    require_platform_access(&state)?;
    let scope = platform_list_scope(&state);
    let projects = tokio::task::spawn_blocking(move || storage::load_sidebar_projects(&scope))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("projects task failed: {e}")))?
        .map_err(ApiError)?;
    Ok(Json(projects))
}

async fn load_projects(
    State(state): State<ServerState>,
    Query(q): Query<ProjectsQuery>,
) -> Result<Json<pointer_core::models::ProjectPage>, ApiError> {
    require_platform_access(&state)?;
    let scope = platform_list_scope(&state);
    let cursor = match (q.cursor_last_activity_at, q.cursor_id) {
        (Some(last_activity_at), Some(id)) => Some(pointer_core::models::ProjectCursor {
            last_activity_at,
            id,
        }),
        (None, None) => None,
        _ => {
            return Err(ApiError::from(anyhow::anyhow!(
                "project cursor fields must both be set or omitted"
            )))
        }
    };
    let limit = q.limit.unwrap_or(20);
    let page = tokio::task::spawn_blocking(move || storage::load_projects(&scope, cursor, limit))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("projects task failed: {e}")))?
        .map_err(ApiError)?;
    Ok(Json(page))
}

#[derive(Deserialize)]
struct CreateWorktreeRequest {
    conversation_id: String,
    /// Optional hint only. Preferred source is the conversation workspace.
    #[serde(default)]
    source_workspace_root: Option<String>,
    #[serde(default)]
    base: Option<String>,
}

async fn create_worktree(
    State(state): State<ServerState>,
    Json(input): Json<CreateWorktreeRequest>,
) -> Result<Json<pointer_core::worktree::ManagedWorktree>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &input.conversation_id)?;
    let created = tokio::task::spawn_blocking(move || {
        pointer_core::worktree::session::create_for_conversation(
            &input.conversation_id,
            input.source_workspace_root.as_deref(),
            input.base.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!(e)))?
    .map_err(ApiError::from)?;
    Ok(Json(created))
}

#[derive(Deserialize)]
struct WorktreeInspectQuery {
    #[serde(rename = "workspaceRoot")]
    workspace_root: String,
    #[serde(rename = "conversationId")]
    conversation_id: Option<String>,
}

async fn inspect_worktree(
    State(state): State<ServerState>,
    Query(q): Query<WorktreeInspectQuery>,
) -> Result<Json<Option<pointer_core::worktree::WorktreeInfo>>, ApiError> {
    require_platform_access(&state)?;
    let info = tokio::task::spawn_blocking(move || {
        pointer_core::worktree::session::inspect_workspace(
            &q.workspace_root,
            q.conversation_id.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!(e)))?
    .map_err(ApiError::from)?;
    Ok(Json(info))
}

#[derive(Deserialize)]
struct CreateProjectRequest {
    name: String,
    workspace_root: String,
}

#[derive(Deserialize)]
struct WorkspaceBrowseQuery {
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkspaceCreateDirBody {
    parent: String,
    name: String,
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkspaceSelectBody {
    path: String,
    #[serde(default)]
    conversation_id: Option<String>,
}

async fn workspace_policy(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::workspace_resolve::WorkspacePolicy>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    // 工作区策略要读用户设置（同步文件 IO），进阻塞池。
    let policy = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_service::policy_for_user(&uid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("workspace policy task failed: {e}")))?
    .map_err(ApiError::from)?;
    Ok(Json(policy))
}

async fn workspace_list_dirs(
    State(state): State<ServerState>,
    Query(q): Query<WorkspaceBrowseQuery>,
) -> Result<Json<pointer_core::workspace_service::WorkspaceListResult>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    if let Some(cid) = q
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_conversation_access(&state, cid)?;
    }
    let cid = q
        .conversation_id
        .clone()
        .unwrap_or_else(|| format!("browse-{}", uid));
    let env =
        pointer_core::workspace_service::browse_env_for_user(&cid, &uid).map_err(ApiError::from)?;
    let parent = q.parent.clone();
    let result = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_service::list_directories(&uid, parent.as_deref(), env)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!(e)))?
    .map_err(ApiError::from)?;
    Ok(Json(result))
}

async fn workspace_create_dir(
    State(state): State<ServerState>,
    Json(body): Json<WorkspaceCreateDirBody>,
) -> Result<Json<pointer_core::workspace_service::WorkspaceDirEntry>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    if let Some(cid) = body
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_conversation_access(&state, cid)?;
    }
    let cid = body
        .conversation_id
        .clone()
        .unwrap_or_else(|| format!("browse-{}", uid));
    let env =
        pointer_core::workspace_service::browse_env_for_user(&cid, &uid).map_err(ApiError::from)?;
    let result = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_service::create_directory(&uid, &body.parent, &body.name, env)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!(e)))?
    .map_err(ApiError::from)?;
    Ok(Json(result))
}

async fn workspace_select(
    State(state): State<ServerState>,
    Json(body): Json<WorkspaceSelectBody>,
) -> Result<Json<pointer_core::workspace_service::WorkspaceSelectResult>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    if let Some(cid) = body
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_conversation_access(&state, cid)?;
    }
    let cid = body
        .conversation_id
        .clone()
        .unwrap_or_else(|| format!("browse-{}", uid));
    let env =
        pointer_core::workspace_service::browse_env_for_user(&cid, &uid).map_err(ApiError::from)?;
    let selection = pointer_core::workspace_resolve::WorkspaceSelection {
        path: body.path.clone(),
    };
    let result = tokio::task::spawn_blocking(move || {
        pointer_core::workspace_service::select_workspace(&uid, &selection, env)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!(e)))?
    .map_err(ApiError::from)?;
    Ok(Json(result))
}

async fn create_project(
    State(state): State<ServerState>,
    Json(input): Json<CreateProjectRequest>,
) -> Result<Json<pointer_core::models::ProjectCreationResult>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let cid = format!("browse-{uid}");
    let env =
        pointer_core::workspace_service::browse_env_for_user(&cid, &uid).map_err(ApiError::from)?;
    let resolved_path = pointer_core::workspace_service::resolve_create_project_workspace(
        &uid,
        &input.name,
        &input.workspace_root,
        env.clone(),
    )
    .map_err(ApiError::from)?;
    let selected = pointer_core::workspace_service::select_workspace(
        &uid,
        &pointer_core::workspace_resolve::WorkspaceSelection {
            path: resolved_path,
        },
        env,
    )
    .map_err(ApiError::from)?;
    let project = tokio::task::spawn_blocking(move || {
        storage::create_project(&input.name, &selected.path, &uid)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("project task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(project))
}

async fn load_project(
    State(state): State<ServerState>,
    Path(project_id): Path<String>,
) -> Result<Json<Option<pointer_core::models::Project>>, ApiError> {
    require_platform_access(&state)?;
    let scope = platform_list_scope(&state);
    let project = tokio::task::spawn_blocking(move || storage::load_project(&project_id, &scope))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("project task failed: {e}")))?
        .map_err(ApiError)?;
    Ok(Json(project))
}

#[derive(Deserialize)]
struct UpdateProjectRequest {
    name: Option<String>,
    workspace_root: Option<String>,
    is_pinned: Option<bool>,
    is_archived: Option<bool>,
}

async fn update_project(
    State(state): State<ServerState>,
    Path(project_id): Path<String>,
    Json(input): Json<UpdateProjectRequest>,
) -> Result<Json<pointer_core::models::Project>, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    let workspace_root = match input.workspace_root {
        Some(path) => {
            let cid = format!("browse-{uid}");
            let env = pointer_core::workspace_service::browse_env_for_user(&cid, &uid)
                .map_err(ApiError::from)?;
            let selected = pointer_core::workspace_service::select_workspace(
                &uid,
                &pointer_core::workspace_resolve::WorkspaceSelection { path },
                env,
            )
            .map_err(ApiError::from)?;
            Some(selected.path)
        }
        None => None,
    };
    let project = tokio::task::spawn_blocking(move || {
        storage::update_project(
            &project_id,
            &uid,
            input.name.as_deref(),
            workspace_root.as_deref(),
            input.is_pinned,
            input.is_archived,
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("project task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(project))
}

async fn delete_project(
    State(state): State<ServerState>,
    Path(project_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    let uid = platform_session_user_id(&state);
    tokio::task::spawn_blocking(move || storage::delete_project(&project_id, &uid))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("project task failed: {e}")))?
        .map_err(ApiError)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn load_project_conversation_metas(
    State(state): State<ServerState>,
    Path(project_id): Path<String>,
    Query(q): Query<ConversationMetasQuery>,
) -> Result<Json<Vec<pointer_core::models::ConversationMeta>>, ApiError> {
    require_platform_access(&state)?;
    let scope = platform_list_scope(&state);
    let cursor = match (q.cursor_updated_at, q.cursor_id) {
        (Some(ts), Some(id)) => Some((ts, id)),
        (None, None) => None,
        _ => {
            return Err(ApiError::from(anyhow::anyhow!(
                "cursor fields must both be set or omitted"
            )))
        }
    };
    let limit = q.limit.unwrap_or(20);
    let metas = tokio::task::spawn_blocking(move || {
        storage::load_project_conversation_metas(&project_id, &scope, cursor, limit)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("project conversations task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(metas))
}

#[derive(serde::Deserialize)]
struct ConversationSearchQuery {
    q: String,
    limit: Option<i64>,
}

/// `GET /api/conversations/search?q=...` — FTS sidebar search (messages + title/preview).
async fn search_conversations_handler(
    State(state): State<ServerState>,
    Query(q): Query<ConversationSearchQuery>,
) -> Result<Json<Vec<pointer_core::models::ConversationSearchHit>>, ApiError> {
    require_platform_access(&state)?;
    let limit = q.limit.unwrap_or(50);
    let scope = platform_list_scope(&state);
    let query = q.q.clone();
    let hits = tokio::task::spawn_blocking(move || {
        storage::search_conversations(&scope, &query, limit)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation search task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: search_conversations q={:?} limit={} returned {} rows",
        q.q.trim(),
        limit,
        hits.len()
    );
    Ok(Json(hits))
}

#[derive(serde::Deserialize)]
struct ConversationSearchMatchesQuery {
    q: String,
}

async fn list_conversation_search_matches_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    Query(q): Query<ConversationSearchMatchesQuery>,
) -> Result<Json<Vec<pointer_core::models::ConversationSearchMatch>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let scope = platform_list_scope(&state);
    let query = q.q.clone();
    let matches = tokio::task::spawn_blocking(move || {
        storage::list_conversation_search_matches(&scope, &conversation_id, &query)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation search task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(matches))
}

async fn list_conversation_outline_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
) -> Result<Json<Vec<pointer_core::models::ConversationOutlineItem>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let outline_t = std::time::Instant::now();
    let scope = platform_list_scope(&state);
    let cid_for_task = conversation_id.clone();
    let items = tokio::task::spawn_blocking(move || {
        storage::list_conversation_outline(&scope, &cid_for_task)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation outline task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: list_conversation_outline conversation_id={} returned {} rows",
        conversation_id,
        items.len()
    );
    pointer_core::logging::log_phase_elapsed_extra(
        "server_list_conversation_outline",
        &conversation_id,
        outline_t.elapsed().as_millis(),
        &format!("rows={}", items.len()),
    );
    Ok(Json(items))
}

#[derive(Deserialize)]
struct SetMessageMilestoneRequest {
    milestone: bool,
}

async fn set_message_milestone_handler(
    State(state): State<ServerState>,
    Path((conversation_id, message_id)): Path<(String, String)>,
    Json(body): Json<SetMessageMilestoneRequest>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let scope = platform_list_scope(&state);
    let milestone = body.milestone;
    let (cid_for_task, mid_for_task) = (conversation_id.clone(), message_id.clone());
    tokio::task::spawn_blocking(move || {
        storage::set_message_milestone(&scope, &cid_for_task, &mid_for_task, milestone)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation milestone task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: set_message_milestone conversation_id={conversation_id} message_id={message_id} milestone={}",
        body.milestone
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/conversations/:id/messages` — full list when no page query params;
/// turn window (`MessagePage`) when `limitTurns` / `beforePosition` /
/// `afterPosition` / `aroundMessageId` set.
#[derive(Deserialize)]
struct ConversationMessagesQuery {
    #[serde(default, rename = "limitTurns")]
    limit_turns: Option<u32>,
    #[serde(default, rename = "beforePosition")]
    before_position: Option<i64>,
    #[serde(default, rename = "afterPosition")]
    after_position: Option<i64>,
    #[serde(default, rename = "aroundMessageId")]
    around_message_id: Option<String>,
    #[serde(default, rename = "includeScopedSubMessages")]
    include_scoped_sub_messages: Option<bool>,
}

fn conversation_messages_wants_page(q: &ConversationMessagesQuery) -> bool {
    q.limit_turns.is_some()
        || q.before_position.is_some()
        || q.after_position.is_some()
        || q.around_message_id
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// `GET /api/conversations/:id/messages/:messageId` — one transcript row, or null.
async fn load_conversation_message_handler(
    State(state): State<ServerState>,
    Path((conversation_id, message_id)): Path<(String, String)>,
) -> Result<Json<Option<pointer_core::models::ChatMessage>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    if message_id.trim().is_empty() || message_id == "append" {
        log::warn!(
            "server: load_conversation_message rejected conversation_id={conversation_id} message_id={message_id}"
        );
        return Ok(Json(None));
    }
    let id_for_task = conversation_id.clone();
    let msg_for_task = message_id.clone();
    let message = tokio::task::spawn_blocking(move || {
        storage::load_conversation_message(&id_for_task, &msg_for_task)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation message task failed: {e}")))?
    .map_err(ApiError)?;
    if message.is_none() {
        log::warn!(
            "server: load_conversation_message missing conversation_id={conversation_id} message_id={message_id}"
        );
    } else {
        log::info!(
            "server: load_conversation_message conversation_id={conversation_id} message_id={message_id}"
        );
    }
    Ok(Json(message))
}

async fn load_conversation_messages_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    Query(q): Query<ConversationMessagesQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    if conversation_messages_wants_page(&q) {
        let opts = pointer_core::conversation_store::LoadMessagesPageOpts {
            limit_turns: q.limit_turns,
            before_position: q.before_position,
            after_position: q.after_position,
            around_message_id: q.around_message_id,
            include_scoped_sub_messages: q.include_scoped_sub_messages.unwrap_or(false),
        };
        // 消息分页是 sqlite 同步读，进阻塞池。
        let id_for_task = conversation_id.clone();
        let page = tokio::task::spawn_blocking(move || {
            storage::load_conversation_messages_page(&id_for_task, &opts)
        })
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("conversation messages task failed: {e}")))?
        .map_err(ApiError)?;
        log::info!(
            "server: load_conversation_messages_page conversation_id={} returned {} rows total={}",
            conversation_id,
            page.messages.len(),
            page.message_count
        );
        return Ok(Json(page).into_response());
    }
    let id_for_task = conversation_id.clone();
    let messages = tokio::task::spawn_blocking(move || {
        storage::load_conversation_messages(&id_for_task)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation messages task failed: {e}")))?
    .map_err(ApiError)?;
    log::info!(
        "server: load_conversation_messages conversation_id={} returned {} rows",
        conversation_id,
        messages.len()
    );
    Ok(Json(messages).into_response())
}

#[derive(Deserialize)]
struct ScopedSubMessagesQuery {
    #[serde(default, rename = "anchorMessageId")]
    anchor_message_id: String,
    #[serde(default, rename = "traceId")]
    trace_id: String,
    #[serde(default, rename = "agentInstanceId")]
    agent_instance_id: Option<String>,
}

async fn load_scoped_sub_messages_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    Query(q): Query<ScopedSubMessagesQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let instance = q
        .agent_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let anchor = q.anchor_message_id.trim().to_string();
    let trace = q.trace_id.trim().to_string();
    let id_for_task = conversation_id.clone();
    let messages = tokio::task::spawn_blocking(move || {
        storage::load_scoped_sub_messages_for_trace(
            &id_for_task,
            &anchor,
            &trace,
            instance.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation messages task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(messages).into_response())
}

async fn save_conversation_meta(
    State(state): State<ServerState>,
    Json(metas): Json<Vec<pointer_core::models::ConversationMeta>>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    // 批量改名 / 工作区设置：逐条校验归属，任何一条不属于当前身份就整批拒绝。
    for meta in &metas {
        require_conversation_access(&state, &meta.id)?;
    }
    let platform_user_id = state.core.active_platform_auth().platform_user_id();
    tokio::task::spawn_blocking(move || {
        storage::save_conversation_meta_with_platform_user(&metas, platform_user_id.as_deref())
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation meta task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_conversation_handler(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let id_for_task = conversation_id.clone();
    tokio::task::spawn_blocking(move || storage::delete_conversation(&id_for_task))
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("conversation delete task failed: {e}")))?
        .map_err(ApiError)?;
    // 会话删了，内存态召唤状态与 skill/agent overlay 一并清掉（不留孤儿）。
    state.core.clear_session_summons(&conversation_id);
    log::info!("server: deleted conversation id={conversation_id}");
    Ok(StatusCode::NO_CONTENT)
}

async fn append_conversation_messages(
    State(state): State<ServerState>,
    axum::extract::Path(conversation_id): axum::extract::Path<String>,
    Json(messages): Json<Vec<pointer_core::models::ChatMessage>>,
) -> Result<Json<Vec<pointer_core::conversation_store::AppendedMessageRow>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let id_for_task = conversation_id.clone();
    let appended = tokio::task::spawn_blocking(move || {
        storage::append_conversation_messages(&id_for_task, &messages)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation append task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(appended))
}

/// Drop transient rows (a failed turn's error card) once a later turn succeeds.
async fn delete_conversation_messages(
    State(state): State<ServerState>,
    axum::extract::Path(conversation_id): axum::extract::Path<String>,
    Json(message_ids): Json<Vec<String>>,
) -> Result<Json<u32>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let id_for_task = conversation_id.clone();
    let deleted = tokio::task::spawn_blocking(move || {
        storage::delete_conversation_messages(&id_for_task, &message_ids)
    })
    .await
    .map_err(|e| ApiError(anyhow::anyhow!("conversation delete task failed: {e}")))?
    .map_err(ApiError)?;
    Ok(Json(deleted))
}

/// Build the `TriggerRequest` for `POST /api/chat`.
///
/// Split out of [`send_chat`] so the request assembly — in particular
/// `access_host`, which decides 内网/外网 for downstream skills — can be tested
/// without standing up `ServerState` (twelve fields, including a live
/// dispatcher and the whole `AppState`).
fn send_chat_trigger_request(
    payload: SendChatPayload,
    web_session_auth: Option<pointer_core::web_request_auth::WebSessionAuth>,
    headers: &HeaderMap,
) -> TriggerRequest {
    TriggerRequest {
        turn_summons: None,
        run_id: None,
        idempotency_key: None,
        conversation_id: Some(payload.conversation_id),
        trigger_source: TriggerSource::HttpRuns,
        trigger_meta: TriggerMeta::empty(),
        lane: None,
        messages: payload.messages,
        agent_skill_state: payload.agent_skill_state,
        lead_agent_id: payload.lead_agent_id,
        performance_mode: payload.performance_mode,
        tool_rounds_used_single_start: payload.tool_rounds_used,
        workspace_root: payload.workspace_root,
        workspace_inherit_disabled: payload.workspace_inherit_disabled,
        deliver: DeliverTarget::None,
        web_session_auth,
        access_host: access_host::request_access_host(headers),
    }
}

async fn send_chat(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(payload): Json<SendChatPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    // 归属校验必须在 `dispatch` 之前：校验失败直接 `?` 返回，回合根本不会发车。
    require_conversation_access(&state, &payload.conversation_id)?;
    let web_session_auth =
        web_session::lookup_session_auth(&state.web_sessions, &headers).or_else(|| {
            pointer_core::web_request_auth::capture_web_session_auth(&state.core.platform_auth)
        });
    if web_session_auth.is_none() {
        log::warn!(
            "send_chat: no browser session auth (conversation_id={})",
            payload.conversation_id
        );
    }
    let req = send_chat_trigger_request(payload, web_session_auth, &headers);
    if let Err(e) = state.dispatcher.dispatch(req).await {
        log::error!("send_chat: dispatch failed: {e:#}");
    }
    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod send_chat_trigger_request_tests {
    use super::*;
    use axum::http::HeaderValue;

    fn payload() -> SendChatPayload {
        serde_json::from_value(serde_json::json!({
            "conversationId": "c1",
            "messages": [{
                "id": "m1",
                "role": "user",
                "content": "hi",
                "status": "complete",
                "createdAt": 0
            }]
        }))
        .expect("minimal SendChatPayload")
    }

    /// 外网域名走代理时，`X-Forwarded-Host` 才是用户真正访问的域名。
    /// 这一跳错了，技能脚本会拿到内网地址，外网用户点进去打不开。
    #[test]
    fn forwarded_host_reaches_the_trigger_request() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("pointer.hospital.example"),
        );
        let req = send_chat_trigger_request(payload(), None, &headers);
        assert_eq!(req.access_host.as_deref(), Some("pointer.hospital.example"));
    }

    #[test]
    fn host_header_is_the_fallback() {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("10.0.0.5:8787"));
        let req = send_chat_trigger_request(payload(), None, &headers);
        assert_eq!(req.access_host.as_deref(), Some("10.0.0.5"));
    }

    /// 没有 HTTP 上下文时必须留空——下游技能据此回退，不能猜一个默认域名。
    #[test]
    fn missing_headers_leave_access_host_empty() {
        let req = send_chat_trigger_request(payload(), None, &HeaderMap::new());
        assert_eq!(req.access_host, None);
    }

    /// 其余字段照旧搬运，别在抽函数时搬丢了。
    #[test]
    fn other_fields_still_come_from_the_payload() {
        let req = send_chat_trigger_request(payload(), None, &HeaderMap::new());
        assert_eq!(req.conversation_id.as_deref(), Some("c1"));
        assert_eq!(req.trigger_source, TriggerSource::HttpRuns);
        assert_eq!(req.messages.len(), 1);
    }
}

// ---- Phase 4: HTTP Runs API + generic webhook ----

/// `POST /api/runs` — accept a unified run request. The caller supplies the
/// full message history (same contract as `POST /api/chat`); `trigger_source`
/// is forced to `HttpRuns` regardless of the request body. Returns a
/// `RunHandle` (run id + accept status). Subscribe to
/// `GET /api/runs/:id/events` for progress.
///
/// Optional hermes-style `"deliver": "feishu:ou_xxx"` string in the JSON body
/// is applied into `trigger_meta.extra.deliver` (structured `DeliverTarget` in
/// the body is ignored / forced to the string-derived marker).
async fn create_run(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(mut raw): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<RunHandle>), ApiError> {
    require_platform_access(&state)?;
    let deliver_str = match raw.get("deliver") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    // TriggerRequest.deliver is a tagged enum; replace string with None so
    // serde succeeds, then apply the hermes string via apply_deliver_string.
    if deliver_str.is_some() {
        raw["deliver"] = serde_json::json!({ "kind": "none" });
    }
    let mut body: TriggerRequest = serde_json::from_value(raw)
        .map_err(|e| ApiError(anyhow::anyhow!("invalid run request body: {e}")))?;
    body.trigger_source = TriggerSource::HttpRuns;
    body.trigger_meta.webhook_source = None;
    body.deliver = pointer_core::dispatcher::apply_deliver_string(
        &mut body.trigger_meta,
        deliver_str.as_deref(),
    );
    body.web_session_auth = web_session::lookup_session_auth(&state.web_sessions, &headers)
        .or_else(|| {
            pointer_core::web_request_auth::capture_web_session_auth(&state.core.platform_auth)
        });
    if let Some(conversation_id) = body.conversation_id.clone() {
        // 与 `POST /api/chat` 同一口径：跑回合前先确认会话归属。
        require_conversation_access(&state, &conversation_id)?;
    }
    let handle = state
        .dispatcher
        .dispatch(body)
        .await
        .map_err(ApiError::from)?;
    log::info!(
        "runs-api: accepted run_id={} conv={} status={:?} deliver={:?}",
        handle.run_id,
        handle.reused_run_id.as_deref().unwrap_or("new"),
        handle.status,
        deliver_str,
    );
    Ok((StatusCode::ACCEPTED, Json(handle)))
}

/// `GET /api/dispatcher/queue` — lane queue snapshot for settings UI.
async fn get_dispatcher_queue_snapshot(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::dispatcher::RunQueueSnapshot>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(state.dispatcher.queue_snapshot()))
}

/// Read-only view of a persisted run record (mirrors `RunRecord` minus the
/// raw JSON blobs). Returned by `GET /api/runs/:id`.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RunView {
    run_id: String,
    conversation_id: String,
    trigger_source: String,
    status: String,
    created_at_ms: i64,
    started_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
    error: Option<String>,
}

impl RunView {
    fn from_record(rec: &pointer_core::conversation_store::runs::RunRecord) -> Self {
        Self {
            run_id: rec.run_id.clone(),
            conversation_id: rec.conversation_id.clone(),
            trigger_source: rec.trigger_source.clone(),
            status: rec.status.clone(),
            created_at_ms: rec.created_at_ms,
            started_at_ms: rec.started_at_ms,
            finished_at_ms: rec.finished_at_ms,
            error: rec.error.clone(),
        }
    }
}

/// `GET /api/runs/:id` — return the persisted status snapshot, or 404.
async fn get_run(
    State(state): State<ServerState>,
    Path(run_id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    require_platform_access(&state)?;
    match state.dispatcher.run_status(&run_id) {
        Some(rec) => Ok(Json(RunView::from_record(&rec)).into_response()),
        None => Ok(status_text(
            StatusCode::NOT_FOUND,
            format!("run not found: {run_id}"),
        )),
    }
}

/// `GET /api/runs/:id/events` — SSE stream of `AgentEvent`s for one run.
///
/// Race-free terminal handling: subscribe to the bus BEFORE reading the runs
/// table. If the run already reached a terminal state before this SSE opened,
/// synthesize a terminal event from the table and close immediately.
/// Otherwise stream live events until a terminal event arrives.
async fn run_events(
    State(state): State<ServerState>,
    Path(run_id): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    let dispatcher = state.dispatcher.clone();
    let run_id_for_stream = run_id.clone();

    let stream = async_stream::stream! {
        // Subscribe first so we never miss a terminal emitted after this point.
        let mut rx = dispatcher.subscribe_events();

        // Then snapshot the persisted state. If terminal, synthesize + close.
        if let Some(rec) = dispatcher.run_status(&run_id) {
            if pointer_core::conversation_store::runs::is_terminal_status_str(&rec.status) {
                let synth = terminal_agent_event_from_record(&rec);
                if let Some(ev) = synth {
                    if let Ok(s) = serde_json::to_string(&*ev) {
                        yield Ok(Event::default().data(s));
                    }
                }
                return;
            }
        }

        // Live stream: filter by run_id, emit until terminal.
        while let Ok(ev) = rx.recv().await {
            if ev.run_id() != run_id_for_stream {
                continue;
            }
            let is_terminal = matches!(
                *ev,
                pointer_core::agent_events::AgentEvent::RunFinished { .. }
                    | pointer_core::agent_events::AgentEvent::RunFailed { .. }
                    | pointer_core::agent_events::AgentEvent::RunCancelled { .. }
            );
            if let Ok(s) = serde_json::to_string(&*ev) {
                yield Ok(Event::default().data(s));
            }
            if is_terminal {
                return;
            }
        }
    };

    Ok(sse_with_proxy_hints(
        Sse::new(stream).keep_alive(KeepAlive::default()),
    ))
}

/// Build a synthetic terminal `AgentEvent` from a persisted terminal
/// `RunRecord`, so late SSE subscribers still observe a terminal frame.
fn terminal_agent_event_from_record(
    rec: &pointer_core::conversation_store::runs::RunRecord,
) -> Option<std::sync::Arc<pointer_core::agent_events::AgentEvent>> {
    let ts = rec.finished_at_ms.unwrap_or(0) as u64;
    let conv = rec.conversation_id.clone();
    let run_id = rec.run_id.clone();
    let ev = match rec.status.as_str() {
        "finished" => pointer_core::agent_events::AgentEvent::RunFinished {
            run_id,
            conversation_id: conv,
            seq: 0,
            ts,
        },
        "failed" => pointer_core::agent_events::AgentEvent::RunFailed {
            run_id,
            conversation_id: conv,
            error: rec.error.clone().unwrap_or_default(),
            seq: 0,
            ts,
        },
        "cancelled" => pointer_core::agent_events::AgentEvent::RunCancelled {
            run_id,
            conversation_id: conv,
            seq: 0,
            ts,
        },
        _ => return None,
    };
    Some(std::sync::Arc::new(ev))
}

/// `POST /api/runs/:id/cancel` — cancel a queued or running run. No-op (204)
/// if the run is unknown or already terminal.
async fn cancel_run(
    State(state): State<ServerState>,
    Path(run_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    state.dispatcher.cancel(&run_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Blocking webhook response (OpenClaw-aligned `{ ok, runId, text? }`).
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WebhookBlockingResponse {
    ok: bool,
    run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn finish_webhook_blocking(
    state: &ServerState,
    run_id: String,
    conversation_id: String,
    timeout_seconds: Option<u64>,
) -> Result<axum::response::Response, ApiError> {
    let timeout_secs = timeout_seconds.unwrap_or(120).clamp(1, 600);
    let wait_fut = state.dispatcher.wait(&run_id);
    let outcome = match tokio::time::timeout(Duration::from_secs(timeout_secs), wait_fut).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            log::warn!("webhook blocking: wait failed run_id={run_id}: {e:#}");
            return Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(WebhookBlockingResponse {
                    ok: false,
                    run_id,
                    conversation_id: Some(conversation_id),
                    text: None,
                    error: Some(format!("wait failed: {e:#}")),
                }),
            )
                .into_response());
        }
        Err(_) => {
            log::warn!("webhook blocking: timed out run_id={run_id} after {timeout_secs}s");
            return Ok((
                StatusCode::GATEWAY_TIMEOUT,
                Json(WebhookBlockingResponse {
                    ok: false,
                    run_id,
                    conversation_id: Some(conversation_id),
                    text: None,
                    error: Some(format!("agent run timed out after {timeout_secs}s")),
                }),
            )
                .into_response());
        }
    };

    match outcome {
        RunOutcome::Finished {
            conversation_id: conv,
            ..
        } => {
            let text =
                pointer_core::webhook_result::last_assistant_text(&state.core.session_index, &conv)
                    .map_err(ApiError::from)?;
            log::info!(
                "webhook blocking: finished run_id={run_id} conv={conv} text_len={}",
                text.as_ref().map(|t| t.len()).unwrap_or(0)
            );
            Ok((
                StatusCode::OK,
                Json(WebhookBlockingResponse {
                    ok: true,
                    run_id,
                    conversation_id: Some(conv),
                    text,
                    error: None,
                }),
            )
                .into_response())
        }
        RunOutcome::Failed {
            conversation_id: conv,
            error,
            ..
        } => {
            log::warn!("webhook blocking: failed run_id={run_id}: {error}");
            Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(WebhookBlockingResponse {
                    ok: false,
                    run_id,
                    conversation_id: Some(conv),
                    text: None,
                    error: Some(error),
                }),
            )
                .into_response())
        }
        RunOutcome::Cancelled {
            conversation_id: conv,
            ..
        } => {
            log::warn!("webhook blocking: cancelled run_id={run_id}");
            Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(WebhookBlockingResponse {
                    ok: false,
                    run_id,
                    conversation_id: Some(conv),
                    text: None,
                    error: Some("run cancelled".into()),
                }),
            )
                .into_response())
        }
    }
}

/// Map webhook auth failures to HTTP status + message.
fn webhook_auth_status(
    err: pointer_core::webhook_config::WebhookIngressAuthError,
) -> (StatusCode, String) {
    use pointer_core::webhook_config::WebhookIngressAuthError;
    match err {
        WebhookIngressAuthError::InvalidSrc(msg) => (StatusCode::BAD_REQUEST, msg),
        WebhookIngressAuthError::NotConfigured => (StatusCode::UNAUTHORIZED, err.to_string()),
        WebhookIngressAuthError::Unauthorized => (StatusCode::UNAUTHORIZED, err.to_string()),
    }
}

/// `POST /api/webhooks/:src/upload` — multipart file upload for webhook attachments.
/// Auth matches [`webhook_ingress`]. Returns attachment metadata to reference from
/// a subsequent `POST /api/webhooks/:src` JSON body (`attachments[].storageRelPath`).
async fn webhook_upload(
    State(state): State<ServerState>,
    Path(src): Path<String>,
    headers: axum::http::HeaderMap,
    mut multipart: Multipart,
) -> Result<axum::response::Response, ApiError> {
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let normalized_src =
        match pointer_core::webhook_config::authorize_webhook_ingress(&store, &src, &headers) {
            Ok(s) => s,
            Err(e) => {
                let (status, msg) = webhook_auth_status(e);
                return Ok(status_text(status, msg));
            }
        };

    let mut conversation_id: Option<String> = None;
    let mut file_name = String::new();
    let mut mime_type: Option<String> = None;
    let mut file_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(anyhow::anyhow!("multipart: {e}")))?
    {
        match field.name() {
            Some("conversationId") => {
                conversation_id = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| ApiError(anyhow::anyhow!("conversationId: {e}")))?
                        .trim()
                        .to_string(),
                );
            }
            Some("fileName") => {
                file_name = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("fileName: {e}")))?
                    .trim()
                    .to_string();
            }
            Some("mimeType") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("mimeType: {e}")))?
                    .trim()
                    .to_string();
                if !v.is_empty() {
                    mime_type = Some(v);
                }
            }
            Some("file") => {
                if file_name.is_empty() {
                    if let Some(name) = field.file_name().map(str::to_string) {
                        file_name = name;
                    }
                }
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError(anyhow::anyhow!("file bytes: {e}")))?;
                file_bytes = Some(bytes.to_vec());
            }
            _ => {}
        }
    }

    let bytes =
        file_bytes.ok_or_else(|| ApiError(anyhow::anyhow!("multipart field `file` required")))?;
    if file_name.is_empty() {
        return Ok(status_text(
            StatusCode::UNPROCESSABLE_ENTITY,
            "fileName required (field or multipart filename)",
        ));
    }

    let conversation_id = match conversation_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => id,
        None => state
            .core
            .session_index
            .resolve_webhook_ingress_session(&normalized_src, None)
            .map_err(ApiError::from)?,
    };

    if let Err(e) = state
        .core
        .session_index
        .adopt_webhook_upload_session(&normalized_src, &conversation_id)
    {
        log::warn!(
            "webhook upload: adopt session failed src={normalized_src} conv={conversation_id}: {e:#}"
        );
    }

    let saved = match pointer_core::webhook_attachment::save_webhook_upload(
        &conversation_id,
        &file_name,
        mime_type.as_deref(),
        &bytes,
    ) {
        Ok(v) => v,
        Err(e) => {
            let msg = e.to_string();
            let status = if msg.contains("too large") {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            log::warn!("webhook upload rejected (src={normalized_src}): {msg}");
            return Ok(status_text(status, msg));
        }
    };

    Ok(Json(serde_json::json!({
        "conversationId": conversation_id,
        "attachmentId": saved.attachment_id,
        "storageRelPath": saved.storage_rel_path,
        "kind": saved.kind,
        "mimeType": saved.mime_type,
        "fileName": saved.file_name,
        "sizeBytes": saved.size_bytes,
    }))
    .into_response())
}

/// `POST /api/webhooks/:src` — generic authenticated webhook ingress. The
/// `:src` path segment labels the webhook source (recorded in trigger_meta).
/// Auth: `Authorization: Bearer <token>` or `X-Pointer-Token: <token>`.
/// The token must match the one configured for this `:src` (or the legacy
/// global token / env fallback when no per-source token exists).
/// Each source may optionally configure a custom auth header name instead.
pub(crate) fn sync_automation_web_session(state: &ServerState) {
    let auth = state.web_sessions.any_session_auth();
    if auth.is_some() {
        log::info!("server: automation web session available for webhook/cron");
    }
    state.core.set_automation_web_session(auth);
}

async fn webhook_ingress(
    State(state): State<ServerState>,
    Path(src): Path<String>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Result<axum::response::Response, ApiError> {
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let normalized_src =
        match pointer_core::webhook_config::authorize_webhook_ingress(&store, &src, &headers) {
            Ok(s) => s,
            Err(e) => {
                let (status, msg) = webhook_auth_status(e);
                return Ok(status_text(status, msg));
            }
        };

    let parsed = match pointer_core::webhook_ingress::parse_webhook_body(&body, &normalized_src) {
        Ok(p) => p,
        Err(pointer_core::webhook_ingress::WebhookParseError::PayloadTooLarge { .. }) => {
            return Ok(status_text(
                StatusCode::PAYLOAD_TOO_LARGE,
                "webhook payload too large",
            ));
        }
        Err(pointer_core::webhook_ingress::WebhookParseError::InvalidJson(msg)) => {
            return Ok(status_text(StatusCode::BAD_REQUEST, msg));
        }
        Err(e @ pointer_core::webhook_ingress::WebhookParseError::EmptyBody)
        | Err(e @ pointer_core::webhook_ingress::WebhookParseError::MessageBuild(_)) => {
            log::warn!("webhook ingress rejected: bad body (src={normalized_src}): {e}");
            return Ok(status_text(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()));
        }
    };
    if parsed.used_raw_body_fallback {
        log::info!(
            "webhook ingress: raw body fallback src={normalized_src} bytes={}",
            body.len()
        );
    }

    let body = parsed.body;
    let delivery_id = pointer_core::webhook_config::extract_delivery_id(
        &headers,
        body.idempotency_key.as_deref(),
    );
    let conversation_id = if let Some(ref explicit) = body.conversation_id {
        explicit.clone()
    } else {
        state
            .core
            .session_index
            .resolve_webhook_ingress_session(&normalized_src, Some(delivery_id.as_str()))
            .map_err(ApiError::from)?
    };
    let conversation_id = pointer_core::webhook_ingress::reconcile_webhook_conversation_id(
        &normalized_src,
        &conversation_id,
        parsed.inbound.attachments.as_deref(),
    );

    let messages = match pointer_core::webhook_ingress::build_webhook_dispatch_messages(
        &state.core.session_index,
        &conversation_id,
        &parsed.inbound,
    ) {
        Ok(m) if m.is_empty() => {
            return Ok(status_text(
                StatusCode::UNPROCESSABLE_ENTITY,
                "webhook body must contain `text`, `message`, `messages`, or `attachments`",
            ));
        }
        Ok(m) => m,
        Err(e) => {
            log::warn!("webhook ingress rejected: bad body (src={normalized_src}): {e:#}");
            return Ok(status_text(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()));
        }
    };

    let blocking = body.blocking;
    let timeout_seconds = body.timeout_seconds;

    // Surface the inbound user turn in open cron/webhook views (same as cron scheduler / IM).
    if let Some(user_msg) = pointer_core::webhook_ingress::last_inbound_user_message(&messages) {
        pointer_core::stream_broadcast::broadcast_stream(&StreamEvent::InjectedUserMessage {
            conversation_id: conversation_id.clone(),
            message_id: user_msg.id.clone(),
            content: user_msg.content.clone(),
            attachments: user_msg.attachments.clone(),
            ui_bindings: user_msg.ui_bindings.clone(),
        });
    }

    let mut trigger_meta = TriggerMeta {
        webhook_source: Some(normalized_src.clone()),
        ..TriggerMeta::empty()
    };
    let deliver =
        pointer_core::dispatcher::apply_deliver_string(&mut trigger_meta, body.deliver.as_deref());
    let req = TriggerRequest {
        turn_summons: None,
        run_id: None,
        idempotency_key: body.idempotency_key,
        conversation_id: Some(conversation_id.clone()),
        trigger_source: TriggerSource::Webhook,
        trigger_meta,
        lane: None,
        messages,
        // Empty → run_chat loads agentSkillOverrides from user_settings.
        agent_skill_state: HashMap::new(),
        lead_agent_id: body.lead_agent_id,
        performance_mode: None,
        tool_rounds_used_single_start: 0,
        workspace_root: body.workspace_root,
        workspace_inherit_disabled: None,
        deliver,
        web_session_auth: {
            sync_automation_web_session(&state);
            state.core.automation_execution_auth()
        },
        access_host: None,
    };

    let handle = state
        .dispatcher
        .dispatch(req)
        .await
        .map_err(ApiError::from)?;
    if blocking {
        return finish_webhook_blocking(
            &state,
            handle.run_id.clone(),
            conversation_id,
            timeout_seconds,
        )
        .await;
    }
    log::info!(
        "webhook ingress: src={} accepted run_id={} conv={}",
        normalized_src,
        handle.run_id,
        conversation_id
    );
    Ok((StatusCode::ACCEPTED, Json(handle)).into_response())
}

// ---- Phase 5: cron job CRUD ----

/// `GET /api/cron-jobs` — list cron jobs visible to the caller. Platform
/// admins see every job; other users see only the jobs they created (legacy
/// jobs without an owner stay admin-only).
async fn list_cron_jobs(
    State(state): State<ServerState>,
) -> Result<Json<Vec<pointer_core::conversation_store::cron_jobs::CronJobView>>, ApiError> {
    require_platform_access(&state)?;
    let rows = state
        .core
        .session_index
        .cron_jobs_list_all()
        .map_err(ApiError::from)?;
    let viewer = platform_session_user_id(&state);
    let is_admin = state.core.is_admin_session();
    Ok(Json(
        rows.iter()
            .filter(|r| {
                pointer_core::conversation_store::cron_jobs::is_visible_to(r, &viewer, is_admin)
            })
            .map(pointer_core::conversation_store::cron_jobs::CronJobView::from_record)
            .collect(),
    ))
}

#[derive(Deserialize)]
struct CreateCronJobBody {
    id: String,
    label: String,
    #[serde(default, rename = "cronExpr")]
    cron_expr: String,
    /// Friendly / one-shot schedule; preferred when set.
    #[serde(default)]
    schedule: Option<String>,
    /// Ignored: each cron job owns a dedicated `cron:{id}` session. Retained on
    /// the wire for backward compatibility with older frontends.
    #[serde(default, rename = "conversationId")]
    conversation_id: String,
    /// Optional user conversation to bind the job to (origin). When set, the
    /// scheduler runs each firing in this conversation, continuing its context.
    #[serde(default, rename = "originConversationId")]
    origin_conversation_id: Option<String>,
    #[serde(rename = "promptText")]
    prompt_text: String,
    #[serde(default, rename = "leadAgentId")]
    lead_agent_id: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    /// Optional Run → IM delivery spec (e.g. "feishu", "feishu:ou_xxx",
    /// comma-separated, "all"). Empty / None = no IM push after the run.
    #[serde(default)]
    deliver: Option<String>,
    /// Optional per-job model tier (`fast` / `standard` / `expert`). Empty /
    /// None = no override: every firing follows the agent default chain.
    #[serde(default, rename = "performanceMode")]
    performance_mode: Option<String>,
    /// Optional task-level expert plugin id. Blank / None = no expert for the
    /// job's runs (never falls back to the conversation's own summons).
    #[serde(default, rename = "expertId")]
    expert_id: Option<String>,
    /// Optional task-level skill ids (normalized: trimmed / non-empty / deduped).
    #[serde(default, rename = "skillIds")]
    skill_ids: Option<Vec<String>>,
    /// Optional overlap policy (`skip` / `coalesce`). Omitted = `skip`.
    #[serde(default, rename = "overlapPolicy")]
    overlap_policy: Option<String>,
    /// Optional task attachments. Each entry must carry a `storageRelPath`
    /// uploaded into the job's own `cronjob-{id}` attachment conversation.
    #[serde(default)]
    attachments: Option<Vec<pointer_core::models::MediaAttachment>>,
}

fn default_true() -> bool {
    true
}

/// Validate a cron job `performanceMode` payload.
///
/// `None` / blank means "no per-job override" (the run follows the agent
/// default chain). Anything else must be a known tier; the message carries the
/// `invalid performanceMode` marker that [`ApiError`]'s `IntoResponse` maps to
/// **400** instead of the default 500.
fn parse_cron_performance_mode(raw: Option<&str>) -> Result<Option<&'static str>, ApiError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(v) => pointer_core::mode_llm::parse_performance_mode(v)
            .map(Some)
            .ok_or_else(|| {
                ApiError(anyhow::anyhow!(
                    "invalid performanceMode '{v}': expected one of {}",
                    pointer_core::mode_llm::PERFORMANCE_MODES.join(", ")
                ))
            }),
    }
}

/// `POST /api/cron-jobs` — create a new scheduled job. Accepts friendly
/// `schedule` (including one-shot `30m` / ISO) or raw `cronExpr`.
async fn create_cron_job(
    State(state): State<ServerState>,
    Json(body): Json<CreateCronJobBody>,
) -> Result<
    (
        StatusCode,
        Json<pointer_core::conversation_store::cron_jobs::CronJobView>,
    ),
    ApiError,
> {
    require_platform_access(&state)?;
    let schedule_input = body
        .schedule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(body.cron_expr.trim());
    if schedule_input.is_empty() {
        return Err(ApiError(anyhow::anyhow!(
            "schedule or cronExpr is required"
        )));
    }
    let parsed = pointer_core::tools::cron_job::schedule::parse_schedule(schedule_input)
        .map_err(ApiError::from)?;
    let (cron_expr, schedule_kind, next_override) = match parsed {
        pointer_core::tools::cron_job::schedule::ParsedSchedule::Recurring { cron_expr } => {
            if pointer_core::conversation_store::cron_jobs::next_run_ms(
                &cron_expr,
                &chrono::Local::now(),
            )
            .is_none()
            {
                return Err(ApiError(anyhow::anyhow!(
                    "invalid cron expression: {cron_expr}"
                )));
            }
            (
                cron_expr,
                pointer_core::conversation_store::cron_jobs::SCHEDULE_KIND_CRON,
                None,
            )
        }
        pointer_core::tools::cron_job::schedule::ParsedSchedule::Once { fire_at_ms } => (
            pointer_core::tools::cron_job::schedule::ONCE_CRON_PLACEHOLDER.to_string(),
            pointer_core::conversation_store::cron_jobs::SCHEDULE_KIND_ONCE,
            Some(fire_at_ms),
        ),
    };
    let deliver = body
        .deliver
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| pointer_channels::im_delivery::normalize_deliver_spec(s));
    // Owner = the logged-in browser session user. The scheduler copies it onto
    // the job's cron session row so the run executes with the creator's
    // environment tier / settings / memory.
    let owner_user_id = platform_session_user_id(&state);
    let origin_conversation_id = match body
        .origin_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => Some(
            state
                .core
                .session_index
                .cron_jobs_validate_origin_conversation(id, Some(owner_user_id.as_str()))
                .map_err(ApiError::from)?,
        ),
        None => None,
    };
    if pointer_core::conversation_store::cron_jobs::deliver_has_origin(deliver.as_deref())
        && origin_conversation_id.is_none()
    {
        return Err(ApiError(anyhow::anyhow!(
            "deliver includes 'origin' but originConversationId is missing"
        )));
    }
    let deliver = pointer_core::conversation_store::cron_jobs::sync_origin_deliver_token(
        deliver.as_deref(),
        origin_conversation_id.as_deref(),
    );
    let owner = OwnerId::new(owner_user_id.clone());
    let cfg = state.channel_gateway.config_for(&owner);
    if let Err(e) =
        pointer_channels::im_delivery::validate_deliver_spec(deliver.as_deref(), &owner, &cfg)
    {
        return Err(ApiError(anyhow::anyhow!(e)));
    }
    let performance_mode = parse_cron_performance_mode(body.performance_mode.as_deref())?;
    let overlap_policy = pointer_core::conversation_store::cron_jobs::parse_overlap_policy(
        body.overlap_policy.as_deref(),
    )
    .map_err(ApiError::from)?;
    let expert_id = body
        .expert_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let skill_ids = pointer_core::conversation_store::cron_jobs::normalize_skill_ids(
        body.skill_ids.as_deref().unwrap_or(&[]),
    );
    let attachments = body.attachments.unwrap_or_default();
    if let Err(e) =
        pointer_core::media::manager::validate_cron_job_attachments(&body.id, &attachments)
    {
        return Err(ApiError(anyhow::anyhow!(
            "invalid cron job attachments: {e}"
        )));
    }
    let new = pointer_core::conversation_store::cron_jobs::NewCronJob {
        expert_id: expert_id.as_deref(),
        skill_ids: &skill_ids,
        attachments: &attachments,
        id: &body.id,
        label: &body.label,
        cron_expr: &cron_expr,
        schedule_kind,
        schedule_raw: Some(schedule_input),
        next_run_at_ms: next_override,
        conversation_id: &body.conversation_id,
        origin_conversation_id: origin_conversation_id.as_deref(),
        prompt_text: &body.prompt_text,
        lead_agent_id: body.lead_agent_id.as_deref(),
        enabled: body.enabled,
        deliver: deliver.as_deref(),
        owner_user_id: Some(owner_user_id.as_str()),
        performance_mode,
        overlap_policy,
    };
    let inserted = state
        .core
        .session_index
        .cron_jobs_insert(&new)
        .map_err(ApiError::from)?;
    if !inserted {
        return Err(ApiError(anyhow::anyhow!(
            "cron job already exists: {}",
            body.id
        )));
    }
    let rec = state
        .core
        .session_index
        .cron_jobs_get(&body.id)
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError(anyhow::anyhow!(
                "cron job vanished after insert: {}",
                body.id
            ))
        })?;
    log::info!(
        "cron-jobs: created id={} label={} kind={} expr={}",
        body.id,
        body.label,
        schedule_kind,
        cron_expr
    );
    Ok((
        StatusCode::CREATED,
        Json(pointer_core::conversation_store::cron_jobs::CronJobView::from_record(&rec)),
    ))
}

#[derive(Deserialize)]
struct UpdateCronJobBody {
    /// Toggles the job enabled flag.
    enabled: Option<bool>,
    /// Editable content fields. Omitted = leave unchanged.
    #[serde(default)]
    label: Option<String>,
    #[serde(default, rename = "promptText")]
    prompt_text: Option<String>,
    #[serde(default, rename = "leadAgentId")]
    lead_agent_id: Option<String>,
    /// Friendly schedule string (preferred) or 6-field cron.
    #[serde(default)]
    schedule: Option<String>,
    #[serde(default, rename = "cronExpr")]
    cron_expr: Option<String>,
    /// Optional Run → IM deliver spec. Pass empty string to clear.
    deliver: Option<String>,
    /// Optional origin conversation binding. Omit to leave unchanged; pass
    /// empty string to clear (back to isolated cron sessions).
    #[serde(default, rename = "originConversationId")]
    origin_conversation_id: Option<String>,
    /// Optional per-job model tier. Pass empty string to clear the override,
    /// a tier name to change it, or omit the field to leave it untouched.
    #[serde(default, rename = "performanceMode")]
    performance_mode: Option<String>,
    /// Optional task-level expert plugin id. Pass empty string to clear it, or
    /// omit the field to leave it unchanged.
    #[serde(default, rename = "expertId")]
    expert_id: Option<String>,
    /// Optional task-level skill ids. Pass `[]` to clear, or omit the field to
    /// leave them unchanged.
    #[serde(default, rename = "skillIds")]
    skill_ids: Option<Vec<String>>,
    /// Optional overlap policy (`skip` / `coalesce`). Omit to leave unchanged;
    /// blank resets to the default `skip`.
    #[serde(default, rename = "overlapPolicy")]
    overlap_policy: Option<String>,
    /// Optional task attachments. Pass `[]` to clear (files / `attachments`
    /// rows are never deleted), or omit the field to leave them unchanged.
    #[serde(default)]
    attachments: Option<Vec<pointer_core::models::MediaAttachment>>,
}

/// `GET /api/cron-jobs/delivery-targets` — home-channel targets for the UI dropdown.
async fn list_cron_delivery_targets(
    State(state): State<ServerState>,
) -> Result<Json<Vec<pointer_channels::im_delivery::DeliveryTargetInfo>>, ApiError> {
    require_platform_access(&state)?;
    let owner = OwnerId::new(platform_session_user_id(&state));
    let cfg = state.channel_gateway.config_for(&owner);
    Ok(Json(
        pointer_channels::im_delivery::list_home_delivery_targets(&cfg),
    ))
}

/// Management-API guard for id-addressed cron endpoints. A job the caller may
/// not see is reported as not found (never "forbidden") so its existence does
/// not leak across users.
fn visible_cron_job(
    state: &ServerState,
    job_id: &str,
) -> Result<Option<pointer_core::conversation_store::cron_jobs::CronJobRecord>, ApiError> {
    let Some(rec) = state
        .core
        .session_index
        .cron_jobs_get(job_id)
        .map_err(ApiError::from)?
    else {
        return Ok(None);
    };
    if pointer_core::conversation_store::cron_jobs::is_visible_to(
        &rec,
        &platform_session_user_id(state),
        state.core.is_admin_session(),
    ) {
        Ok(Some(rec))
    } else {
        Ok(None)
    }
}

fn cron_job_visible(state: &ServerState, job_id: &str) -> Result<bool, ApiError> {
    Ok(visible_cron_job(state, job_id)?.is_some())
}

/// `PATCH /api/cron-jobs/:id` — toggle enable/disable and/or update deliver.
async fn update_cron_job(
    State(state): State<ServerState>,
    Path(job_id): Path<String>,
    Json(body): Json<UpdateCronJobBody>,
) -> Result<axum::response::Response, ApiError> {
    require_platform_access(&state)?;
    let Some(job_rec) = visible_cron_job(&state, &job_id)? else {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            format!("cron job not found: {job_id}"),
        ));
    };
    // Task-level expert / skill summons: `Some("")` / `Some([])` clears,
    // `None` leaves the stored value untouched.
    let expert_update = body.expert_id.as_deref().map(|s| s.trim().to_string());
    let skill_update = body
        .skill_ids
        .as_deref()
        .map(pointer_core::conversation_store::cron_jobs::normalize_skill_ids);
    if let Some(attachments) = body.attachments.as_deref() {
        if let Err(e) = pointer_core::media::manager::validate_cron_job_attachments(&job_id, attachments)
        {
            return Err(ApiError(anyhow::anyhow!(
                "invalid cron job attachments: {e}"
            )));
        }
    }
    if body.label.is_some()
        || body.prompt_text.is_some()
        || body.lead_agent_id.is_some()
        || body.schedule.is_some()
        || body.cron_expr.is_some()
        || expert_update.is_some()
        || skill_update.is_some()
        || body.attachments.is_some()
    {
        let schedule = body.schedule.as_deref().or(body.cron_expr.as_deref());
        let fields = pointer_core::conversation_store::cron_jobs::UpdateCronJob {
            expert_id: expert_update.as_deref(),
            skill_ids: skill_update.as_deref(),
            attachments: body.attachments.as_deref(),
            label: body.label.as_deref(),
            prompt_text: body.prompt_text.as_deref(),
            lead_agent_id: body.lead_agent_id.as_deref(),
            schedule,
        };
        let ok = state
            .core
            .session_index
            .cron_jobs_update_job(&job_id, &fields)
            .map_err(ApiError::from)?;
        if !ok {
            return Ok(status_text(
                StatusCode::NOT_FOUND,
                format!("cron job not found: {job_id}"),
            ));
        }
    }
    if let Some(enabled) = body.enabled {
        let ok = state
            .core
            .session_index
            .cron_jobs_set_enabled(&job_id, enabled)
            .map_err(ApiError::from)?;
        if !ok {
            return Ok(status_text(
                StatusCode::NOT_FOUND,
                format!("cron job not found: {job_id}"),
            ));
        }
    }
    if body.deliver.is_some() || body.origin_conversation_id.is_some() {
        // Validate against the job's owner, not the current viewer: an admin
        // editing someone else's job must not validate against their own
        // channel bindings.
        let owner_id = job_rec
            .owner_user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| platform_session_user_id(&state));
        let target_origin = match body.origin_conversation_id.as_deref() {
            Some(raw) => {
                let id = raw.trim();
                if id.is_empty() {
                    None
                } else {
                    Some(
                        state
                            .core
                            .session_index
                            .cron_jobs_validate_origin_conversation(id, Some(owner_id.as_str()))
                            .map_err(ApiError::from)?,
                    )
                }
            }
            None => job_rec.origin_conversation_id.clone(),
        };
        let base_deliver = match body.deliver.as_deref() {
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => pointer_channels::im_delivery::normalize_deliver_spec(raw),
            None => job_rec.deliver.clone(),
        };
        if pointer_core::conversation_store::cron_jobs::deliver_has_origin(base_deliver.as_deref())
            && target_origin.is_none()
        {
            return Err(ApiError(anyhow::anyhow!(
                "deliver includes 'origin' but originConversationId is missing"
            )));
        }
        let deliver = pointer_core::conversation_store::cron_jobs::sync_origin_deliver_token(
            base_deliver.as_deref(),
            target_origin.as_deref(),
        );
        let owner = OwnerId::new(owner_id);
        let cfg = state.channel_gateway.config_for(&owner);
        if let Err(e) =
            pointer_channels::im_delivery::validate_deliver_spec(deliver.as_deref(), &owner, &cfg)
        {
            return Err(ApiError(anyhow::anyhow!(e)));
        }
        if body.origin_conversation_id.is_some() {
            let ok = state
                .core
                .session_index
                .cron_jobs_update_origin_conversation_id(&job_id, target_origin.as_deref())
                .map_err(ApiError::from)?;
            if !ok {
                return Ok(status_text(
                    StatusCode::NOT_FOUND,
                    format!("cron job not found: {job_id}"),
                ));
            }
        }
        let ok = state
            .core
            .session_index
            .cron_jobs_update_deliver(&job_id, deliver.as_deref())
            .map_err(ApiError::from)?;
        if !ok {
            return Ok(status_text(
                StatusCode::NOT_FOUND,
                format!("cron job not found: {job_id}"),
            ));
        }
    }
    if let Some(ref mode) = body.performance_mode {
        // Empty string clears the override; a tier name changes it.
        let mode = parse_cron_performance_mode(Some(mode))?;
        let ok = state
            .core
            .session_index
            .cron_jobs_update_performance_mode(&job_id, mode)
            .map_err(ApiError::from)?;
        if !ok {
            return Ok(status_text(
                StatusCode::NOT_FOUND,
                format!("cron job not found: {job_id}"),
            ));
        }
    }
    if let Some(ref policy) = body.overlap_policy {
        // Blank resets to the default `skip`; an unknown value is a 400.
        let policy = pointer_core::conversation_store::cron_jobs::parse_overlap_policy(Some(policy))
            .map_err(ApiError::from)?;
        let ok = state
            .core
            .session_index
            .cron_jobs_update_overlap_policy(&job_id, policy)
            .map_err(ApiError::from)?;
        if !ok {
            return Ok(status_text(
                StatusCode::NOT_FOUND,
                format!("cron job not found: {job_id}"),
            ));
        }
    }
    match state
        .core
        .session_index
        .cron_jobs_get(&job_id)
        .map_err(ApiError::from)?
    {
        Some(rec) => Ok(Json(
            pointer_core::conversation_store::cron_jobs::CronJobView::from_record(&rec),
        )
        .into_response()),
        None => Ok(status_text(
            StatusCode::NOT_FOUND,
            format!("cron job not found: {job_id}"),
        )),
    }
}

/// `DELETE /api/cron-jobs/:id` — remove a cron job.
async fn delete_cron_job(
    State(state): State<ServerState>,
    Path(job_id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    require_platform_access(&state)?;
    if !cron_job_visible(&state, &job_id)? {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            format!("cron job not found: {job_id}"),
        ));
    }
    let ok = state
        .core
        .session_index
        .cron_jobs_delete(&job_id)
        .map_err(ApiError::from)?;
    if ok {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Ok(status_text(
            StatusCode::NOT_FOUND,
            format!("cron job not found: {job_id}"),
        ))
    }
}

// ---- Phase 6: webhook token config (per-source, UI-settable, encrypted) ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetWebhookSourceTokenBody {
    src: String,
    token: String,
    #[serde(default)]
    auth_header_name: Option<String>,
    #[serde(default)]
    session_mode: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PatchWebhookSourceBody {
    #[serde(default)]
    session_mode: Option<String>,
}

/// `GET /api/webhooks/:src/runs/:runId` — poll async webhook run status/result.
async fn get_webhook_run(
    State(state): State<ServerState>,
    Path((src, run_id)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let normalized_src =
        match pointer_core::webhook_config::authorize_webhook_ingress(&store, &src, &headers) {
            Ok(s) => s,
            Err(e) => {
                let (status, msg) = webhook_auth_status(e);
                return Ok(status_text(status, msg));
            }
        };
    let view = pointer_core::webhook_result::webhook_run_view_for_source(
        &state.core.session_index,
        &normalized_src,
        &run_id,
    )
    .map_err(ApiError::from)?;
    match view {
        Some(v) => Ok(Json(v).into_response()),
        None => Ok(status_text(StatusCode::NOT_FOUND, "run not found")),
    }
}

fn webhook_url_template() -> String {
    "http://{host}:{port}/api/webhooks/{src}".into()
}

fn webhook_url_for_src(src: &str) -> String {
    format!("http://{{host}}:{{port}}/api/webhooks/{src}")
}

fn build_webhook_config_view(
    session_index: &pointer_core::conversation_store::ConversationStore,
) -> Result<pointer_core::webhook_config::WebhookConfigView, ApiError> {
    let store = pointer_core::webhook_config::WebhookTokenStore::new(session_index);
    let sources: Vec<pointer_core::webhook_config::WebhookSourceView> = store
        .list_sources()
        .map_err(ApiError::from)?
        .into_iter()
        .map(|(src, token)| {
            let url = webhook_url_for_src(&src);
            store.source_view(src, token, url).map_err(ApiError::from)
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let legacy_configured = store.is_legacy_configured().map_err(ApiError::from)?;
    let legacy_preview = if legacy_configured {
        store.legacy_preview().map_err(ApiError::from)?
    } else {
        None
    };
    Ok(pointer_core::webhook_config::WebhookConfigView {
        sources,
        url_template: webhook_url_template(),
        legacy_configured,
        legacy_preview,
    })
}

/// `GET /api/webhooks/config` — list configured sources + URL template.
async fn get_webhook_config(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::webhook_config::WebhookConfigPublicView>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(
        build_webhook_config_view(&state.core.session_index)?.into(),
    ))
}

/// `POST /api/webhooks/config` — set token for a source (first-write only).
async fn set_webhook_source_token(
    State(state): State<ServerState>,
    Json(body): Json<SetWebhookSourceTokenBody>,
) -> Result<axum::response::Response, ApiError> {
    require_platform_access(&state)?;
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    if store
        .is_source_configured(&body.src)
        .map_err(ApiError::from)?
    {
        return Ok(status_text(
            StatusCode::CONFLICT,
            "webhook token already configured for this source; clear it first to rotate",
        ));
    }
    match store.set_source_token(
        &body.src,
        &body.token,
        body.auth_header_name.as_deref(),
        body.session_mode
            .as_deref()
            .map(pointer_core::conversation_store::webhook_sources::WebhookSessionMode::parse)
            .transpose()
            .map_err(ApiError::from)?,
    ) {
        Ok(true) => {
            let view: pointer_core::webhook_config::WebhookConfigPublicView =
                build_webhook_config_view(&state.core.session_index)?.into();
            Ok(Json(view).into_response())
        }
        Ok(false) => Ok(status_text(
            StatusCode::CONFLICT,
            "webhook token already configured for this source",
        )),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("must not be empty") || msg.contains("webhook source") {
                Ok(status_text(StatusCode::BAD_REQUEST, msg))
            } else {
                Err(ApiError(e))
            }
        }
    }
}

/// `GET /api/webhooks/config/:src/token` — reveal bearer token for settings copy.
async fn reveal_webhook_source_token(
    State(state): State<ServerState>,
    Path(src): Path<String>,
) -> Result<Json<pointer_core::webhook_config::WebhookTokenRevealView>, ApiError> {
    require_platform_access(&state)?;
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let normalized = pointer_core::webhook_config::WebhookTokenStore::normalize_src(&src)
        .map_err(ApiError::from)?;
    let Some(token) = store
        .reveal_source_token(&normalized)
        .map_err(ApiError::from)?
    else {
        return Err(ApiError(anyhow::anyhow!(
            "webhook token not configured for this source"
        )));
    };
    log::info!("webhook_config: token revealed src={normalized}");
    Ok(Json(pointer_core::webhook_config::WebhookTokenRevealView {
        src: normalized,
        token: token.clone(),
        preview: pointer_core::webhook_config::mask_token(&token),
    }))
}

/// `PATCH /api/webhooks/config/:src` — update per-source webhook settings.
async fn patch_webhook_source(
    State(state): State<ServerState>,
    Path(src): Path<String>,
    Json(body): Json<PatchWebhookSourceBody>,
) -> Result<Json<pointer_core::webhook_config::WebhookConfigPublicView>, ApiError> {
    require_platform_access(&state)?;
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    if let Some(mode_raw) = body.session_mode {
        let mode =
            pointer_core::conversation_store::webhook_sources::WebhookSessionMode::parse(&mode_raw)
                .map_err(ApiError::from)?;
        store.set_session_mode(&src, mode).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("not configured") {
                ApiError(anyhow::anyhow!(msg))
            } else {
                ApiError(e)
            }
        })?;
    }
    Ok(Json(
        build_webhook_config_view(&state.core.session_index)?.into(),
    ))
}

/// `DELETE /api/webhooks/config/:src` — clear a source token.
async fn clear_webhook_source_token(
    State(state): State<ServerState>,
    Path(src): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let ok = store.clear_source_token(&src).map_err(ApiError::from)?;
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}

/// `DELETE /api/webhooks/config/legacy` — clear deprecated global token.
async fn clear_webhook_legacy_token(
    State(state): State<ServerState>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    let store = pointer_core::webhook_config::WebhookTokenStore::new(&state.core.session_index);
    let ok = store.clear_legacy_token().map_err(ApiError::from)?;
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}

#[derive(Deserialize, Default)]
struct CancelChatPayload {
    /// Default true (Stop). Force-send / end-wait pass false to keep background jobs.
    #[serde(default = "default_true", rename = "cancelBackgroundJobs")]
    cancel_background_jobs: bool,
}

async fn cancel_chat(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    body: Result<Json<CancelChatPayload>, axum::extract::rejection::JsonRejection>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let cancel_bg = match body {
        Ok(Json(p)) => p.cancel_background_jobs,
        Err(err) => {
            // Empty / missing body → hard stop (legacy clients).
            log::info!("cancel_chat: body parse fallback conversation_id={conversation_id}: {err}");
            true
        }
    };
    state
        .dispatcher
        .cancel_conversation_and_wait(&conversation_id, cancel_bg)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct CancelJobsPayload {
    #[serde(default, rename = "jobIds")]
    job_ids: Vec<String>,
}

async fn cancel_background_jobs(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    body: Result<Json<CancelJobsPayload>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let job_ids = match body {
        Ok(Json(p)) => p.job_ids,
        Err(err) => {
            log::warn!(
                "cancel_background_jobs: body parse failed conversation_id={conversation_id}: {err}"
            );
            Vec::new()
        }
    };
    let ids = if job_ids.is_empty() {
        None
    } else {
        Some(job_ids.as_slice())
    };
    let cancelled = state.core.cancel_background_jobs(&conversation_id, ids);
    Ok(Json(serde_json::json!({ "cancelled": cancelled })))
}

#[derive(Deserialize)]
struct ConsoleSessionCreatePayload {
    #[serde(rename = "workspaceRoot")]
    workspace_root: String,
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default)]
    cwd: Option<String>,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
struct ConsoleSessionInputPayload {
    data: String,
}

#[derive(Deserialize)]
struct ConsoleSessionResizePayload {
    cols: u16,
    rows: u16,
}

async fn create_console_session(
    State(state): State<ServerState>,
    Json(payload): Json<ConsoleSessionCreatePayload>,
) -> Result<Json<pointer_core::console_session::ConsoleSessionInfo>, ApiError> {
    require_platform_access(&state)?;
    // 档位判定要用真实身份：登录用户优先，standalone 回落到本地操作者。
    // 取不到就给空串，交给 core 拒绝（既不在宿主执行，也不建沙箱）。
    let session_user_id = state.core.runtime_settings_user_id().unwrap_or_default();
    // 归属口径与 Web 路由一致：管理员可以打开别人的会话，档位仍按请求身份解析。
    let request_is_admin = state.core.is_admin_session();
    state
        .core
        .console_sessions
        .create(
            &payload.workspace_root,
            &payload.conversation_id,
            &session_user_id,
            request_is_admin,
            payload.cwd.as_deref(),
            payload.cols,
            payload.rows,
        )
        .map(Json)
        .map_err(ApiError::from)
}

async fn write_console_session(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Json(payload): Json<ConsoleSessionInputPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    state
        .core
        .console_sessions
        .write(&session_id, &payload.data)
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn resize_console_session(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Json(payload): Json<ConsoleSessionResizePayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    state
        .core
        .console_sessions
        .resize(&session_id, payload.cols, payload.rows)
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn close_console_session(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    Ok(Json(serde_json::json!({
        "closed": state.core.console_sessions.close(&session_id)
    })))
}

async fn abort_terminal_command(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
    payload: Option<Json<AbortTerminalPayload>>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let tool_call_id = payload.and_then(|Json(p)| p.tool_call_id);
    let aborted = state
        .core
        .abort_terminal_command(&conversation_id, tool_call_id.as_deref());
    Ok(axum::Json(serde_json::json!({ "aborted": aborted })))
}

#[derive(Deserialize, Default)]
struct AbortTerminalPayload {
    #[serde(default, rename = "toolCallId")]
    tool_call_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalPayload {
    conversation_id: String,
    approved: bool,
}

async fn approve_tool_call(
    State(state): State<ServerState>,
    Path(tool_call_id): Path<String>,
    Json(payload): Json<ApprovalPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    if state.core.approve_tool_call(
        &payload.conversation_id,
        &tool_call_id,
        payload.approved,
    ) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(anyhow::anyhow!("未找到待审批的工具调用")))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskUserPayload {
    conversation_id: String,
    selected: Vec<String>,
    #[serde(default)]
    files: Vec<pointer_core::tools::ask_user::AskUserFile>,
}

async fn submit_ask_user(
    State(state): State<ServerState>,
    Path(tool_call_id): Path<String>,
    Json(payload): Json<AskUserPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    let submission = pointer_core::tools::ask_user::AskUserSubmission {
        selected: payload.selected,
        files: payload.files,
    };
    if state
        .core
        .submit_ask_user(&payload.conversation_id, &tool_call_id, submission)
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(anyhow::anyhow!("未找到待选择的 ask_user 请求")))
    }
}

#[derive(Deserialize)]
struct TerminalInputPayload {
    text: String,
}

async fn submit_terminal_input(
    State(state): State<ServerState>,
    Path(request_id): Path<String>,
    Json(payload): Json<TerminalInputPayload>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    if state.core.submit_terminal_input(&request_id, payload.text) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(anyhow::anyhow!("未找到待输入的终端请求")))
    }
}

async fn dismiss_terminal_input(
    State(state): State<ServerState>,
    Path(request_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    if state.core.dismiss_terminal_input(&request_id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(anyhow::anyhow!("未找到待输入的终端请求")))
    }
}

async fn chat_stream(
    State(state): State<ServerState>,
    Path(conversation_id): Path<String>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &conversation_id)?;
    let viewer_uid = platform_session_user_id(&state);
    // 管理员可以代看任意会话（`require_conversation_access` 已放行），SSE 也要跟着放行，
    // 否则界面收不到该会话的实时帧。普通用户仍然按 owner 过滤。
    let viewer_is_admin = state.core.is_admin_session();
    let mut rx = state.events.subscribe();
    let sse_padding_enabled = pointer_core::server_config::sse_padding_enabled();
    let sse_padding_bytes = pointer_core::server_config::sse_padding_bytes();
    let sse_padding_periodic_bytes = pointer_core::server_config::sse_padding_periodic_bytes();
    let sse_padding_interval_ms = pointer_core::server_config::sse_padding_interval_ms();
    let periodic_padding_enabled = sse_padding_enabled
        && sse_padding_bytes > 0
        && sse_padding_periodic_bytes > 0
        && sse_padding_interval_ms > 0;
    let stream = async_stream::stream! {
        // Always emit a tiny first frame so buffering proxies (Vite / nginx)
        // flush headers immediately. Without this, clients wait until the
        // first keep-alive (15s) before `fetch` resolves — workspace terminal
        // create hangs on ensureStream for that whole window.
        yield Ok(Event::default().comment("connected"));
        if sse_padding_enabled && sse_padding_bytes > 0 {
            yield Ok(Event::default().comment("x".repeat(sse_padding_bytes)));
        }
        // Periodic padding: small SSE frames sit in buffering proxy buffers
        // until enough bytes accumulate; a padding comment after real events
        // forces them out. Only fires when this connection yielded a real
        // frame since the previous padding (`dirty`), so idle streams stay quiet.
        let mut padding_tick = periodic_padding_enabled.then(|| {
            let mut tick = tokio::time::interval(Duration::from_millis(sse_padding_interval_ms));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick
        });
        if let Some(tick) = padding_tick.as_mut() {
            // First tick resolves immediately; the initial padding above
            // already covered connection setup.
            tick.tick().await;
        }
        let mut dirty = false;
        loop {
            tokio::select! {
                frame = rx.recv() => {
                    match frame {
                        Ok(frame) => {
                            let belongs = pointer_core::stream_broadcast::sse_subscription_matches(
                                &conversation_id,
                                &viewer_uid,
                                viewer_is_admin,
                                frame.conversation_id.as_deref(),
                                frame.session_user_id.as_deref(),
                                &frame.event,
                            );
                            if belongs {
                                dirty = true;
                                let data = serde_json::to_string(&frame.event).unwrap_or_else(|_| "{}".into());
                                yield Ok(Event::default().event("message").data(data));
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            // Dropped events (often Done / deltas under weak networks).
                            // Tell the browser to reload messages + reconcile run state.
                            log::warn!(
                                "chat_stream lagged conversation_id={} skipped≈{}",
                                conversation_id,
                                skipped
                            );
                            dirty = true;
                            yield Ok(
                                Event::default()
                                    .event("resync")
                                    .data(format!("{{\"skipped\":{skipped}}}")),
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = async {
                    if let Some(tick) = padding_tick.as_mut() {
                        tick.tick().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if dirty {
                        dirty = false;
                        yield Ok(Event::default().comment("x".repeat(sse_padding_periodic_bytes)));
                    }
                }
            }
        }
    };
    Ok(sse_with_proxy_hints(
        Sse::new(stream).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        ),
    ))
}

/// Attach reverse-proxy hints that nginx/OpenResty honor for long-lived SSE.
///
/// `X-Accel-Buffering: no` disables nginx response buffering for this response
/// even when the location did not set `proxy_buffering off` (see nginx
/// `X-Accel-Buffering`). Timeouts (`proxy_read_timeout`) still must be
/// configured on the proxy — the origin cannot override them.
fn sse_with_proxy_hints<S>(sse: Sse<S>) -> Response
where
    S: Stream<Item = Result<Event, Infallible>> + Send + 'static,
{
    let mut res = sse.into_response();
    res.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    res
}

/// Deb / FHS install path for the Vue SPA (see `scripts/build-server-deb.mjs`).
const DEB_SHARE_STATIC_DIR: &str = "/usr/share/pointer-server/dist";

/// Resolve Vue production bundle directory (`dist/`).
///
/// Search order: `POINTER_SERVER_STATIC_DIR` → cwd/`dist` → exe-adjacent →
/// `{exe}/../../dist` → `/usr/share/pointer-server/dist` (Linux `.deb`).
fn resolve_static_dir() -> Option<PathBuf> {
    if let Ok(raw) = env::var("POINTER_SERVER_STATIC_DIR") {
        let path = PathBuf::from(raw.trim());
        if path.is_dir() {
            return path.canonicalize().ok();
        }
        log::warn!(
            "POINTER_SERVER_STATIC_DIR={} is not a directory; static hosting disabled",
            path.display()
        );
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("dist"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("dist"));
            candidates.push(parent.join("../../dist"));
        }
    }
    candidates.push(PathBuf::from(DEB_SHARE_STATIC_DIR));

    for candidate in candidates {
        if let Ok(canonical) = candidate.canonicalize() {
            if canonical.is_dir() {
                return Some(canonical);
            }
        }
    }
    None
}

/// Browser CORS layer. Off by default (same-origin). `POINTER_SERVER_CORS_ORIGINS=* `
/// mirrors any Origin; a comma-separated list is an exact allowlist.
/// `permissive()` / `*` cannot be used with `credentials: 'include'`.
fn build_cors_layer() -> anyhow::Result<Option<CorsLayer>> {
    cors_layer_from_mode(&pointer_core::server_config::cors_mode()?)
}

fn cors_layer_from_mode(
    mode: &pointer_core::server_config::CorsMode,
) -> anyhow::Result<Option<CorsLayer>> {
    use pointer_core::server_config::CorsMode;
    match mode {
        CorsMode::Disabled => {
            log::info!("pointer-server: CORS disabled (set POINTER_SERVER_CORS_ORIGINS to enable)");
            Ok(None)
        }
        CorsMode::MirrorAny => {
            log::info!("pointer-server: CORS enabled (mirror any Origin, credentials)");
            Ok(Some(
                CorsLayer::new()
                    .allow_origin(AllowOrigin::mirror_request())
                    .allow_methods(AllowMethods::mirror_request())
                    .allow_headers(AllowHeaders::mirror_request())
                    .allow_credentials(true),
            ))
        }
        CorsMode::Allowlist(origins) => {
            let values = origins
                .iter()
                .map(|origin| {
                    HeaderValue::from_str(origin).map_err(|e| {
                        anyhow::anyhow!(
                            "POINTER_SERVER_CORS_ORIGINS: invalid origin {origin:?}: {e}"
                        )
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            log::info!("pointer-server: CORS allowlist {}", origins.join(","));
            Ok(Some(
                CorsLayer::new()
                    .allow_origin(AllowOrigin::list(values))
                    .allow_methods(AllowMethods::mirror_request())
                    .allow_headers(AllowHeaders::mirror_request())
                    .allow_credentials(true),
            ))
        }
    }
}

/// When `dist/` exists, serve the Vue SPA from the same process (API routes take precedence).
fn maybe_with_static_files(
    api: Router<ServerState>,
    static_dir: Option<PathBuf>,
) -> Router<ServerState> {
    let Some(dir) = static_dir else {
        log::info!("pointer-server: no dist/ found; API-only mode");
        return api;
    };
    let _ = WEB_DIST.set(dir);
    log::info!(
        "pointer-server: serving web UI from {}",
        WEB_DIST
            .get()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    api.fallback(get(spa_fallback))
}

static WEB_DIST: OnceLock<PathBuf> = OnceLock::new();

async fn get_platform_session(State(state): State<ServerState>) -> Json<PlatformSessionView> {
    Json(state.core.active_platform_auth().session_view())
}

/// 当前平台账户信息（余额条）。Web 请求作用域内 `active_platform_auth()`
/// 取到的是该浏览器会话的凭据；standalone 没有控制面，直接拒绝。
async fn get_platform_me(
    State(state): State<ServerState>,
) -> Result<Json<pointer_core::platform_agents::PlatformMe>, ApiError> {
    require_platform_access(&state)?;
    if pointer_core::deployment_mode::is_standalone() {
        return Err(ApiError(anyhow::anyhow!("平台余额仅在平台模式可用")));
    }
    let auth = state.core.active_platform_auth();
    let me = pointer_core::platform_agents::fetch_platform_me(auth.as_ref())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(me))
}

#[derive(Deserialize)]
struct TokenUsageListQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

/// `GET /api/token-usage?from=&to=` — local token usage list for the account UI.
async fn list_token_usage(
    State(_state): State<ServerState>,
    Query(q): Query<TokenUsageListQuery>,
) -> Result<Json<pointer_core::token_usage_store::TokenUsageListResult>, ApiError> {
    Ok(Json(pointer_core::token_usage_store::list_token_usage(
        q.from.as_deref(),
        q.to.as_deref(),
    )?))
}

/// `POST /api/auth/logout` — clear browser web session cookie and in-memory auth.
async fn platform_logout(headers: HeaderMap, State(state): State<ServerState>) -> Response {
    if let Some(session_id) = web_session::session_id_from_headers(&headers) {
        if let Some(entry) = state.web_sessions.get(&session_id) {
            entry.auth.clear_session_async().await;
        }
        state.web_sessions.remove(&session_id);
    }
    sync_automation_web_session(&state);
    let mut platform = state.core.platform_config.write();
    apply_login_media_oss(&mut platform.media_oss, None);
    log::info!("platform_auth: logout");
    let mut resp = StatusCode::NO_CONTENT.into_response();
    web_session::clear_session_cookie(resp.headers_mut(), cookie_secure());
    resp
}

/// `POST /api/auth/refresh` — refresh access token if near expiry and re-pull
/// LLM credentials. Mirrors the desktop `refresh_platform_session` command.
async fn refresh_platform_session(
    headers: HeaderMap,
    State(state): State<ServerState>,
) -> Result<Json<PlatformSessionView>, ApiError> {
    let is_local = pointer_core::deployment_mode::is_standalone()
        && pointer_core::web_request_auth::is_local_scoped_session();
    if !is_local {
        state
            .core
            .active_platform_auth()
            .refresh_if_needed()
            .await
            .map_err(ApiError::from)?;
    }
    if state.core.active_platform_auth().session_view().logged_in {
        require_allowed_platform_user(&state)?;
        if !is_local {
            if let Ok(Some(creds)) = state
                .core
                .active_platform_auth()
                .fetch_llm_credentials()
                .await
            {
                if let Some(session_id) = web_session::session_id_from_headers(&headers) {
                    state.web_sessions.update_creds(&session_id, creds);
                } else {
                    state.core.apply_login_credentials(&creds);
                }
            }
        }
    }
    Ok(Json(state.core.active_platform_auth().session_view()))
}

pub(crate) fn cookie_secure() -> bool {
    resolve_server_public_url().is_some_and(|url| url.to_ascii_lowercase().starts_with("https://"))
}

/// Resolve the externally-reachable base URL for OAuth `redirect_uri`.
/// Prefers `POINTER_SERVER_PUBLIC_URL`; falls back to the host portion of
/// `POINTER_SERVER_ADDR`. For loopback binds (127.0.0.1 / 0.0.0.0 / localhost)
/// the fallback uses `http://127.0.0.1:{port}` so local development works
/// without configuration — the browser is on the same machine and can reach
/// the callback. Production deployments behind a public domain should set
/// `POINTER_SERVER_PUBLIC_URL` explicitly to override this.
pub(crate) fn resolve_server_public_url() -> Option<String> {
    if let Ok(raw) = env::var("POINTER_SERVER_PUBLIC_URL") {
        let trimmed = raw.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let addr = env::var("POINTER_SERVER_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) => (h.trim(), p.trim()),
        None => return None,
    };
    if host.is_empty() || port.is_empty() {
        return None;
    }
    if host == "0.0.0.0" || host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") {
        // Loopback bind: the browser is local, so 127.0.0.1:{port} is reachable.
        return Some(format!("http://127.0.0.1:{port}"));
    }
    Some(format!("http://{host}:{port}"))
}

async fn spa_fallback(State(_state): State<ServerState>, uri: Uri) -> Result<Response, StatusCode> {
    let root = WEB_DIST.get().ok_or(StatusCode::NOT_FOUND)?;
    let rel = uri.path().trim_start_matches('/');
    let candidate = if rel.is_empty() {
        root.join("index.html")
    } else {
        root.join(rel)
    };
    if candidate.is_file() {
        return serve_static_file(&candidate).await;
    }
    serve_static_file(&root.join("index.html")).await
}

async fn serve_static_file(path: &std::path::Path) -> Result<Response, StatusCode> {
    let mut bytes = tokio::fs::read(path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if path.file_name().and_then(|n| n.to_str()) == Some("index.html") {
        bytes = apply_web_branding(&bytes).into_bytes();
    }
    let mut response = Response::new(bytes.into());
    if let Ok(value) = HeaderValue::from_str(static_content_type(path)) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("index.html") {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    Ok(response)
}

const DEFAULT_WEB_PAGE_TITLE: &str = "Pointer · AI 工作台";
const DEFAULT_COMPOSER_PLACEHOLDER: &str = "告诉我你想做什么";
const COMPOSER_PLACEHOLDER_META: &str = "pointer-composer-placeholder";
const COMPOSER_ADD_MENU_ENABLED_META: &str = "pointer-composer-add-menu-enabled";
const WELCOME_TIP_TITLE_META: &str = "pointer-welcome-tip-title";
const WELCOME_TIP_BODY_META: &str = "pointer-welcome-tip-body";
const TURN_ELAPSED_ACTIVE_META: &str = "pointer-turn-elapsed-active";
const TURN_ELAPSED_DONE_META: &str = "pointer-turn-elapsed-done";
const BRAND_NAME_META: &str = "pointer-brand-name";
const BRAND_ICON_META: &str = "pointer-brand-icon";
const DEFAULT_BRAND_NAME: &str = "Pointer";
const DEFAULT_BRAND_ICON: &str = "/app-icon.png";

/// Browser tab title from `POINTER_SERVER_PAGE_TITLE` / `[server].page_title`.
fn resolve_web_page_title() -> String {
    std::env::var("POINTER_SERVER_PAGE_TITLE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_WEB_PAGE_TITLE.to_string())
}

/// Composer placeholder from `POINTER_SERVER_COMPOSER_PLACEHOLDER` /
/// `[server].composer_placeholder`.
fn resolve_composer_placeholder() -> String {
    std::env::var("POINTER_SERVER_COMPOSER_PLACEHOLDER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_COMPOSER_PLACEHOLDER.to_string())
}

fn resolve_optional_branding_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn html_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn replace_html_title(html: &str, title: &str) -> String {
    let replacement = format!("<title>{title}</title>");
    if let Some(start) = html.find("<title>") {
        if let Some(end_rel) = html[start..].find("</title>") {
            let end = start + end_rel + "</title>".len();
            let mut out = String::with_capacity(html.len() + title.len());
            out.push_str(&html[..start]);
            out.push_str(&replacement);
            out.push_str(&html[end..]);
            return out;
        }
    }
    log::warn!("pointer-server: index.html missing <title>; injecting before </head>");
    if let Some(head_end) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + replacement.len() + 1);
        out.push_str(&html[..head_end]);
        out.push_str(&replacement);
        out.push('\n');
        out.push_str(&html[head_end..]);
        return out;
    }
    html.to_string()
}

fn meta_content_tag(name: &str, content: &str) -> String {
    format!(r#"<meta name="{name}" content="{content}" />"#)
}

fn replace_or_inject_meta(html: &str, name: &str, content: &str) -> String {
    let meta = meta_content_tag(name, content);
    let needle = format!(r#"name="{name}""#);
    if let Some(name_idx) = html.find(&needle) {
        let tag_start = html[..name_idx].rfind('<').unwrap_or(0);
        if let Some(tag_end_rel) = html[name_idx..].find('>') {
            let tag_end = name_idx + tag_end_rel + 1;
            let mut out = String::with_capacity(html.len() + meta.len());
            out.push_str(&html[..tag_start]);
            out.push_str(&meta);
            out.push_str(&html[tag_end..]);
            return out;
        }
    }
    if let Some(head_end) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + meta.len() + 1);
        out.push_str(&html[..head_end]);
        out.push_str(&meta);
        out.push('\n');
        out.push_str(&html[head_end..]);
        return out;
    }
    log::warn!("pointer-server: index.html missing </head>; cannot inject meta {name}");
    html.to_string()
}

/// Inject optional branding meta only when the env override is non-empty.
fn maybe_inject_optional_meta(html: &str, env_key: &str, meta_name: &str) -> String {
    match resolve_optional_branding_env(env_key) {
        Some(value) => replace_or_inject_meta(html, meta_name, &html_escape_text(&value)),
        None => html.to_string(),
    }
}

fn resolve_brand_name() -> String {
    resolve_optional_branding_env("POINTER_SERVER_BRAND_NAME")
        .unwrap_or_else(|| DEFAULT_BRAND_NAME.to_string())
}

fn resolve_brand_icon() -> String {
    resolve_optional_branding_env("POINTER_SERVER_BRAND_ICON")
        .unwrap_or_else(|| DEFAULT_BRAND_ICON.to_string())
}

/// Rewrite SPA shell branding: tab `<title>`, composer placeholder, and optional
/// welcome tip / turn-elapsed label overrides.
fn apply_web_branding(html_bytes: &[u8]) -> String {
    let html = String::from_utf8_lossy(html_bytes);
    let mut out = replace_html_title(&html, &html_escape_text(&resolve_web_page_title()));
    out = replace_or_inject_meta(
        &out,
        COMPOSER_PLACEHOLDER_META,
        &html_escape_text(&resolve_composer_placeholder()),
    );
    out = maybe_inject_optional_meta(
        &out,
        "POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED",
        COMPOSER_ADD_MENU_ENABLED_META,
    );
    out = maybe_inject_optional_meta(
        &out,
        "POINTER_SERVER_WELCOME_TIP_TITLE",
        WELCOME_TIP_TITLE_META,
    );
    out = maybe_inject_optional_meta(
        &out,
        "POINTER_SERVER_WELCOME_TIP_BODY",
        WELCOME_TIP_BODY_META,
    );
    out = maybe_inject_optional_meta(
        &out,
        "POINTER_SERVER_TURN_ELAPSED_ACTIVE",
        TURN_ELAPSED_ACTIVE_META,
    );
    out = maybe_inject_optional_meta(
        &out,
        "POINTER_SERVER_TURN_ELAPSED_DONE",
        TURN_ELAPSED_DONE_META,
    );
    out = replace_or_inject_meta(
        &out,
        BRAND_NAME_META,
        &html_escape_text(&resolve_brand_name()),
    );
    out = replace_or_inject_meta(
        &out,
        BRAND_ICON_META,
        &html_escape_text(&resolve_brand_icon()),
    );
    out
}

fn static_content_type(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub(crate) struct ApiError(anyhow::Error);

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self(err)
    }
}

/// Errors that mean "no usable session yet".
///
/// They must be **401**, not 500: the SPA stops retrying on 401 and shows the
/// login entry, while a 500 makes it re-fetch meta / reopen SSE forever.
const AUTH_REQUIRED_MESSAGES: &[&str] = &["platform_login_required", "local_login_required"];

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let msg = self.0.to_string();
        if AUTH_REQUIRED_MESSAGES
            .iter()
            .any(|needle| msg.contains(needle))
        {
            return (StatusCode::UNAUTHORIZED, msg).into_response();
        }
        if msg.contains("server_access_denied") || msg.contains("conversation_access_denied") {
            return (StatusCode::FORBIDDEN, msg).into_response();
        }
        // 客户端传的截图相对路径解析不出会话段：请求形状不对，不是权限问题。
        // `invalid performanceMode` / `invalid overlapPolicy` 是请求体里的取值非法（cron job 接口）。
        if msg.contains("invalid_capture_rel_path")
            || msg.contains("invalid user settings payload")
            || msg.contains("invalid performanceMode")
            || msg.contains("invalid overlapPolicy")
            || msg.contains("invalid cron job attachments")
        {
            return (StatusCode::BAD_REQUEST, msg).into_response();
        }
        if msg.contains("download link expired")
            || msg.contains("invalid download token")
            || msg.contains("malformed download token")
        {
            return (StatusCode::UNAUTHORIZED, msg).into_response();
        }
        if msg.contains("media file not found") || msg.contains("download path outside") {
            return (StatusCode::NOT_FOUND, msg).into_response();
        }
        if msg.contains("文件超过") || msg.contains("too large") {
            return (StatusCode::PAYLOAD_TOO_LARGE, msg).into_response();
        }
        (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response()
    }
}

/// Build a plain status+text error response (used by webhook auth failures
/// where a specific HTTP status is required without touching `ApiError`).
fn status_text(status: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (status, msg.into()).into_response()
}

#[cfg(test)]
mod page_title_tests {
    use super::{
        apply_web_branding, html_escape_text, DEFAULT_COMPOSER_PLACEHOLDER, DEFAULT_WEB_PAGE_TITLE,
    };
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn env_guard() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_branding_env() {
        std::env::remove_var("POINTER_SERVER_PAGE_TITLE");
        std::env::remove_var("POINTER_SERVER_COMPOSER_PLACEHOLDER");
        std::env::remove_var("POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED");
        std::env::remove_var("POINTER_SERVER_WELCOME_TIP_TITLE");
        std::env::remove_var("POINTER_SERVER_WELCOME_TIP_BODY");
        std::env::remove_var("POINTER_SERVER_TURN_ELAPSED_ACTIVE");
        std::env::remove_var("POINTER_SERVER_TURN_ELAPSED_DONE");
        std::env::remove_var("POINTER_SERVER_BRAND_NAME");
        std::env::remove_var("POINTER_SERVER_BRAND_ICON");
    }

    #[test]
    fn rewrites_existing_title_and_injects_placeholder_meta() {
        let _guard = env_guard();
        std::env::set_var("POINTER_SERVER_PAGE_TITLE", "Acme · AI");
        std::env::set_var("POINTER_SERVER_COMPOSER_PLACEHOLDER", "有什么可以帮你？");
        let html = "<!doctype html><html><head><title>Pointer · AI 工作台</title></head><body></body></html>";
        let out = apply_web_branding(html.as_bytes());
        assert!(out.contains("<title>Acme · AI</title>"), "{out}");
        assert!(!out.contains("Pointer · AI 工作台"), "{out}");
        assert!(
            out.contains(r#"name="pointer-composer-placeholder" content="有什么可以帮你？""#),
            "{out}"
        );
        assert!(!out.contains("pointer-welcome-tip-title"), "{out}");
        assert!(!out.contains("pointer-turn-elapsed-active"), "{out}");
        clear_branding_env();
    }

    #[test]
    fn defaults_when_env_empty() {
        let _guard = env_guard();
        clear_branding_env();
        let html = "<head><title>old</title></head>";
        let out = apply_web_branding(html.as_bytes());
        assert!(
            out.contains(&format!("<title>{DEFAULT_WEB_PAGE_TITLE}</title>")),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                r#"name="pointer-composer-placeholder" content="{DEFAULT_COMPOSER_PLACEHOLDER}""#
            )),
            "{out}"
        );
    }

    #[test]
    fn rewrites_existing_placeholder_meta() {
        let _guard = env_guard();
        clear_branding_env();
        std::env::set_var("POINTER_SERVER_COMPOSER_PLACEHOLDER", "定制提示");
        let html = r#"<head><title>t</title><meta name="pointer-composer-placeholder" content="告诉我你想做什么" /></head>"#;
        let out = apply_web_branding(html.as_bytes());
        assert!(
            out.contains(r#"name="pointer-composer-placeholder" content="定制提示""#),
            "{out}"
        );
        assert!(!out.contains("告诉我你想做什么"), "{out}");
        clear_branding_env();
    }

    #[test]
    fn injects_composer_add_menu_enabled_meta() {
        let _guard = env_guard();
        clear_branding_env();
        std::env::set_var("POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED", "false");
        let html = "<head><title>t</title></head>";
        let out = apply_web_branding(html.as_bytes());
        assert!(
            out.contains(r#"name="pointer-composer-add-menu-enabled" content="false""#),
            "{out}"
        );
        clear_branding_env();
    }

    #[test]
    fn injects_optional_welcome_and_elapsed_metas() {
        let _guard = env_guard();
        clear_branding_env();
        std::env::set_var("POINTER_SERVER_WELCOME_TIP_TITLE", "我是 Acme AI 助手");
        std::env::set_var("POINTER_SERVER_WELCOME_TIP_BODY", "预计 10–30 分钟");
        std::env::set_var("POINTER_SERVER_TURN_ELAPSED_ACTIVE", "任务处理中");
        std::env::set_var("POINTER_SERVER_TURN_ELAPSED_DONE", "任务已完成");
        let html = "<head><title>t</title></head>";
        let out = apply_web_branding(html.as_bytes());
        assert!(
            out.contains(r#"name="pointer-welcome-tip-title" content="我是 Acme AI 助手""#),
            "{out}"
        );
        assert!(
            out.contains(r#"name="pointer-welcome-tip-body" content="预计 10–30 分钟""#),
            "{out}"
        );
        assert!(
            out.contains(r#"name="pointer-turn-elapsed-active" content="任务处理中""#),
            "{out}"
        );
        assert!(
            out.contains(r#"name="pointer-turn-elapsed-done" content="任务已完成""#),
            "{out}"
        );
        clear_branding_env();
    }

    #[test]
    fn escapes_html_in_title() {
        assert_eq!(
            html_escape_text("A <B> & \"C\""),
            "A &lt;B&gt; &amp; &quot;C&quot;"
        );
    }
    #[test]
    fn injects_brand_name_and_icon_meta() {
        let _guard = env_guard();
        clear_branding_env();
        std::env::set_var("POINTER_SERVER_BRAND_NAME", "财务助手");
        std::env::set_var("POINTER_SERVER_BRAND_ICON", "/branding/logo.png");
        let html = "<head><title>old</title></head>";
        let out = apply_web_branding(html.as_bytes());
        assert!(
            out.contains(r#"name="pointer-brand-name" content="财务助手""#),
            "{out}"
        );
        assert!(
            out.contains(r#"name="pointer-brand-icon" content="/branding/logo.png""#),
            "{out}"
        );
        clear_branding_env();
    }
}

#[cfg(test)]
mod cors_layer_tests {
    use super::cors_layer_from_mode;
    use pointer_core::server_config::CorsMode;

    #[test]
    fn disabled_builds_no_layer() {
        assert!(cors_layer_from_mode(&CorsMode::Disabled).unwrap().is_none());
    }

    #[test]
    fn mirror_and_allowlist_build_layers() {
        assert!(cors_layer_from_mode(&CorsMode::MirrorAny)
            .unwrap()
            .is_some());
        assert!(
            cors_layer_from_mode(&CorsMode::Allowlist(vec!["http://localhost:1420".into()]))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn reject_origin_with_control_chars() {
        let err =
            cors_layer_from_mode(&CorsMode::Allowlist(vec!["http://localhost:1420\n".into()]))
                .unwrap_err();
        assert!(err.to_string().contains("invalid origin"), "{err}");
    }
}

#[cfg(test)]
mod runtime_isolation_tests {
    //! 线上故障的回归测试：**同步阻塞代码不能占死 async worker**。
    //!
    //! `pointer-server-01` 的现场是 `TCP connect = 45ms`、`TTFB = 38s`：
    //! 连接瞬间建立，但进程不接活——worker 全被同步 IO 占住了，连
    //! `GET /api/health`（`get(|| async { "ok" })`）都要排队 20 多秒。
    //! 这里把两条前提钉住：阻塞池满了不影响 async 路由；超时层不包流式路由。

    use std::time::{Duration, Instant};

    /// 阻塞线程池被占满时，`/api/health` 必须仍然秒回。
    #[test]
    fn health_responds_while_blocking_pool_is_saturated() {
        let rt = pointer_contract::runtime::build_multi_thread(
            pointer_contract::runtime::RuntimeTuning {
                workers: 4,
                blocking_threads: 2,
            },
            "pointer-health-test",
            None,
        )
        .expect("runtime");

        rt.block_on(async {
            // 压满阻塞池：2 个线程各跑一个 1.5s 的任务，另外 2 个在队列里排着。
            let mut hogs = Vec::new();
            for _ in 0..4 {
                hogs.push(tokio::task::spawn_blocking(|| {
                    std::thread::sleep(Duration::from_millis(1500))
                }));
            }
            // 让 spawn_blocking 真正占住线程。
            tokio::time::sleep(Duration::from_millis(100)).await;

            let app = axum::Router::new().route(
                "/api/health",
                axum::routing::get(|| async { "ok" }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("local_addr");
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, app).tcp_nodelay(true).await;
            });

            let started = Instant::now();
            let response = http_get(addr, "/api/health").await;
            let elapsed = started.elapsed();

            server.abort();
            for hog in hogs {
                let _ = hog.await;
            }

            assert!(
                response.starts_with("HTTP/1.1 200"),
                "unexpected response: {response}"
            );
            assert!(response.contains("ok"), "body: {response}");
            assert!(
                elapsed < Duration::from_secs(1),
                "health 被阻塞池拖慢了 {elapsed:?}（应为毫秒级）"
            );
        });
    }

    /// SSE / WebSocket 的豁免全靠 axum 的这条语义：`Router::layer` 只包住
    /// **已注册**的路由。生产装配里流式路由就是注册在 `TimeoutLayer` 之后的。
    #[test]
    fn routes_registered_after_timeout_layer_are_exempt() {
        let rt = pointer_contract::runtime::build_multi_thread(
            pointer_contract::runtime::RuntimeTuning::default(),
            "pointer-timeout-test",
            None,
        )
        .expect("runtime");

        rt.block_on(async {
            let app = axum::Router::new()
                .route(
                    "/api/slow",
                    axum::routing::get(|| async {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        "slow"
                    }),
                )
                .layer(tower_http::timeout::TimeoutLayer::with_status_code(
                    axum::http::StatusCode::REQUEST_TIMEOUT,
                    Duration::from_millis(10),
                ))
                // 流式端点：注册在超时层之后 → 不受超时限制。
                .route(
                    "/api/stream",
                    axum::routing::get(|| async {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        "stream"
                    }),
                );

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("local_addr");
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, app).tcp_nodelay(true).await;
            });

            let slow = http_get(addr, "/api/slow").await;
            let stream = http_get(addr, "/api/stream").await;
            server.abort();

            assert!(
                slow.starts_with("HTTP/1.1 408"),
                "普通路由应被超时层掐断: {slow}"
            );
            assert!(
                stream.starts_with("HTTP/1.1 200"),
                "流式路由必须豁免超时: {stream}"
            );
        });
    }

    /// 最小 HTTP/1.1 客户端：发一个 GET，读到 EOF 或超时为止。
    async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf)).await;
        String::from_utf8_lossy(&buf).to_string()
    }
}

#[cfg(test)]
mod api_error_status_tests {
    use super::ApiError;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    /// Regression: `local_login_required` used to fall through to 500, so the
    /// web SPA kept re-fetching meta / reopening SSE in a loop.
    #[test]
    fn login_required_errors_are_401() {
        for msg in ["local_login_required", "platform_login_required"] {
            let resp = ApiError(anyhow::anyhow!(msg)).into_response();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "`{msg}` must map to 401 so the SPA stops retrying"
            );
        }
    }

    #[test]
    fn access_denied_is_403_and_unknown_errors_stay_500() {
        let denied = ApiError(anyhow::anyhow!("server_access_denied")).into_response();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let boom = ApiError(anyhow::anyhow!("something broke")).into_response();
        assert_eq!(boom.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// Cron `performanceMode` payload validation: known tiers (and aliases)
    /// normalise, blank means "no override", unknown values are a 400 — not the
    /// default 500.
    #[test]
    fn cron_performance_mode_accepts_tiers_and_rejects_unknown() {
        use super::parse_cron_performance_mode;
        // `ApiError` has no `Debug`, so unwrap through a panic-with-message.
        let ok = |raw: Option<&str>| match parse_cron_performance_mode(raw) {
            Ok(v) => v,
            Err(e) => panic!("unexpected error: {}", e.0),
        };
        assert_eq!(ok(None), None);
        assert_eq!(ok(Some("  ")), None);
        assert_eq!(ok(Some("expert")), Some("expert"));
        assert_eq!(ok(Some(" QUICK ")), Some("fast"));
        assert_eq!(ok(Some("standard")), Some("standard"));

        let err = match parse_cron_performance_mode(Some("turbo")) {
            Ok(v) => panic!("'turbo' must be rejected, got {v:?}"),
            Err(e) => e,
        };
        let msg = err.0.to_string();
        assert!(msg.contains("invalid performanceMode"), "got {msg}");
        assert!(msg.contains("fast, standard, expert"), "got {msg}");
        assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
    }

    /// Cron `overlapPolicy` payload validation: `skip` / `coalesce` normalise,
    /// blank means "default", unknown values are a 400 — not the default 500.
    #[test]
    fn cron_overlap_policy_accepts_known_values_and_rejects_unknown() {
        let parse = |raw: Option<&str>| {
            pointer_core::conversation_store::cron_jobs::parse_overlap_policy(raw)
                .map_err(ApiError::from)
        };
        let ok = |raw: Option<&str>| match parse(raw) {
            Ok(v) => v,
            Err(e) => panic!("unexpected error: {}", e.0),
        };
        assert_eq!(ok(None), None);
        assert_eq!(ok(Some("  ")), None);
        assert_eq!(ok(Some("skip")), Some("skip"));
        assert_eq!(ok(Some(" COALESCE ")), Some("coalesce"));

        let err = match parse(Some("drop")) {
            Ok(v) => panic!("'drop' must be rejected, got {v:?}"),
            Err(e) => e,
        };
        let msg = err.0.to_string();
        assert!(msg.contains("invalid overlapPolicy"), "got {msg}");
        assert!(msg.contains("skip, coalesce"), "got {msg}");
        assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(test)]
mod web_scope_blocking_tests {
    use super::spawn_blocking_web_with;
    use pointer_core::platform_auth::{
        PlatformAuthManager, PlatformLoginCredentials, PlatformSession, PlatformUserSummary,
    };
    use pointer_core::web_request_auth::{
        run_scoped, scoped_login_creds, try_scoped_auth, WebSessionAuthKind,
    };
    use std::sync::Arc;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_blocking_web_preserves_scoped_login_creds() {
        let auth = Arc::new(PlatformAuthManager::new());
        auth.set_session(PlatformSession {
            access_token: "access-test".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "admin".into(),
                nickname: Some("admin".into()),
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        let creds = PlatformLoginCredentials {
            api_key: Some("sk-test".into()),
            ..Default::default()
        };
        let seen = run_scoped(auth.clone(), creds, WebSessionAuthKind::Platform, || async {
            spawn_blocking_web_with(&auth, || {
                (
                    scoped_login_creds().and_then(|creds| creds.api_key),
                    try_scoped_auth().and_then(|auth| auth.platform_user_id()),
                )
            })
            .await
            .unwrap()
        })
        .await;
        assert_eq!(seen.0.as_deref(), Some("sk-test"));
        assert_eq!(
            seen.1.as_deref(),
            Some("admin"),
            "管理员判定依赖 scoped auth 的 platform_user_id，不能丢"
        );
    }
}

#[cfg(test)]
mod standalone_platform_entry_tests {
    /// standalone 下平台入口必须短路返回空，且短路要排在读目录缓存 / 阻塞任务之前。
    #[test]
    fn standalone_short_circuits_available_skills_and_recommendations() {
        let source = include_str!("main.rs");
        for (handler, empty_return) in [
            ("list_available_skills", "return Ok(Json(Vec::new()));"),
            ("get_org_recommendations", "\"skills\": [],"),
        ] {
            let start = source
                .find(&format!("async fn {handler}("))
                .unwrap_or_else(|| panic!("{handler} 不在 main.rs 里了"));
            let body = &source[start..];
            let end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
            let body = &body[..end];
            let guard = body
                .find("if pointer_core::deployment_mode::is_standalone()")
                .unwrap_or_else(|| panic!("{handler} 缺少 standalone 短路"));
            let ret = body
                .find(empty_return)
                .unwrap_or_else(|| panic!("{handler} standalone 短路未返回空结果"));
            assert!(guard < ret, "{handler}: 空结果必须在 standalone 短路里返回");
            if let Some(core) = body.find("state.core") {
                assert!(
                    guard < core,
                    "{handler}: standalone 短路必须排在访问 core 之前"
                );
            }
        }
    }
}

#[cfg(test)]
mod platform_me_route_tests {
    /// Web 余额条走 `GET /api/platform/me`：必须先登录、standalone 短路，再取
    /// 请求作用域的平台凭据去请求控制面。
    #[test]
    fn platform_me_route_guards_login_and_standalone_before_fetching() {
        let source = include_str!("main.rs");
        assert!(
            source.contains(".route(\"/api/platform/me\", get(get_platform_me))"),
            "/api/platform/me 路由必须注册"
        );
        let start = source
            .find("async fn get_platform_me(")
            .expect("get_platform_me 不在 main.rs 里了");
        let body = &source[start..];
        let end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
        let body = &body[..end];
        let guard = body
            .find("require_platform_access(&state)?")
            .expect("get_platform_me 缺少 require_platform_access(&state)?");
        let standalone = body
            .find("if pointer_core::deployment_mode::is_standalone()")
            .expect("get_platform_me 缺少 standalone 短路");
        let fetch = body
            .find("fetch_platform_me")
            .expect("get_platform_me 未调用 fetch_platform_me");
        assert!(guard < standalone, "登录校验必须在 standalone 判定之前");
        assert!(standalone < fetch, "standalone 短路必须在请求控制面之前");
    }
}

#[cfg(test)]
mod computer_monitor_list_tests {
    use super::{list_host_monitors_or_empty, monitor_list_uses_host_display};
    use pointer_core::env::provider::Tier;
    use pointer_core::models::ComputerMonitor;

    #[test]
    fn only_local_tier_enumerates_host_displays() {
        assert!(monitor_list_uses_host_display(Some(Tier::Local)));
        assert!(monitor_list_uses_host_display(None));
        assert!(!monitor_list_uses_host_display(Some(Tier::Headless)));
        assert!(!monitor_list_uses_host_display(Some(Tier::Desktop)));
    }

    #[test]
    fn host_monitor_enumeration_failure_falls_back_to_empty_list() {
        let monitors = list_host_monitors_or_empty("test-user", || {
            Err(anyhow::anyhow!("list monitors: xcb connection closed"))
        });
        assert!(monitors.is_empty());
    }

    #[test]
    fn host_monitor_enumeration_success_is_preserved() {
        let expected = ComputerMonitor {
            id: "1".into(),
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            is_primary: true,
            work_area: None,
        };
        let monitors = list_host_monitors_or_empty("test-user", || Ok(vec![expected.clone()]));
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].id, expected.id);
    }
}
