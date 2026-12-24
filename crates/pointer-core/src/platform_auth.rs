//! Pointer desktop OAuth (PKCE + refresh token + encrypted local persistence).

use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use std::collections::HashMap;

use parking_lot::RwLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::platform_endpoints;
use crate::process_entry::ProcessEntry;
use crate::storage;

const DEFAULT_LOOPBACK_PORT: u16 = 19427;
/// 从首选端口起依次尝试绑定（含首选共 N 个端口）。
const LOOPBACK_PORT_SCAN_COUNT: u16 = 32;
const EXPIRY_BUFFER_SEC: i64 = 300;
/// Initial refresh try + this many retries on transient network errors.
const REFRESH_TRANSIENT_RETRY_COUNT: u32 = 3;
/// Total post_token attempts for a refresh (1 initial + [`REFRESH_TRANSIENT_RETRY_COUNT`]).
const REFRESH_TRANSIENT_MAX_ATTEMPTS: u32 = 1 + REFRESH_TRANSIENT_RETRY_COUNT;
/// After a failed *proactive* refresh, wait this long before the next one.
///
/// The request entry point and the background keeper both renew tokens ahead of
/// expiry. Without a backoff, a control plane that is down (or a refresh token
/// that is dead) would add the full transient retry ladder — 800ms + 2000ms +
/// 4000ms — to every single request. The `401` retry path ignores this: it is
/// already handling a user-visible failure.
const PROACTIVE_REFRESH_BACKOFF: Duration = Duration::from_secs(60);
/// 等待浏览器 OAuth 回调的最长时间（秒）。
pub const OAUTH_CALLBACK_TIMEOUT_SEC: u64 = 300;
/// bind 后本机回环自检超时。
const LOOPBACK_PROBE_TIMEOUT_SEC: u64 = 2;
/// 连接建立后等待首字节；超时则视为 Chrome 预连接并关掉（避免占住 keep-alive）。
const LOOPBACK_FIRST_BYTE_TIMEOUT_MS: u64 = 2_500;
/// 已有首字节后，读完 HTTP 头的最长时间。
const LOOPBACK_HEADERS_TIMEOUT_SEC: u64 = 30;
/// 上次成功绑定的 loopback 端口；下次从下一个端口起绑，避免浏览器复用旧 keep-alive。
static LAST_LOOPBACK_PORT: AtomicU16 = AtomicU16::new(0);
/// 桌面 OAuth 成功后跳转官网首页时携带的 query 名；官网据此展示一次性提示（见 `docs/zh-CN/developer/desktop-oauth-web-integration.md`）。
pub const DESKTOP_OAUTH_SUCCESS_QUERY: &str = "desktop_oauth";
/// 与 [`DESKTOP_OAUTH_SUCCESS_QUERY`] 搭配的值。
pub const DESKTOP_OAUTH_SUCCESS_VALUE: &str = "success";

pub use pointer_contract::{PlatformSession, PlatformUserSummary};

pub use pointer_contract::{PlatformProviderModel, PlatformProviderTemplate};

pub use pointer_contract::{
    credentials_have_llm_keys, PlatformLoginCredentials, PlatformMediaOssCredentials,
};

/// 「需要登录平台才能继续」：未登录，或登录态已过期。
///
/// **不是故障**：standalone 部署根本不接平台，这个状态会一直存在。调用方据此降级
/// （不按失败快重试、不打 WARN），而不是当成网络错误反复重试。
///
/// `Display` 必须保持 `platform_login_required`：`server::ApiError` 靠这个字符串把
/// 响应映射成 401（见 `AUTH_REQUIRED_MESSAGES`），改了会让 SPA 一直重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformLoginRequired;

impl std::fmt::Display for PlatformLoginRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("platform_login_required")
    }
}

impl std::error::Error for PlatformLoginRequired {}

impl PlatformLoginRequired {
    /// 这条错误（含 `context` 链）是不是「需要登录平台」。
    ///
    /// 认**类型**优先：`ensure_access_token` 抛的就是 [`PlatformLoginRequired`]，
    /// 中间加过 `.context(..)` 也能沿链找到。字符串全等只是给仍在用
    /// `anyhow!("platform_login_required")` 构造的调用方兜底（不是 `contains` 硬匹配）。
    pub fn matches(err: &anyhow::Error) -> bool {
        err.chain().any(|cause| {
            cause.downcast_ref::<Self>().is_some() || cause.to_string() == "platform_login_required"
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlatformSessionView {
    pub logged_in: bool,
    pub expires_at: Option<i64>,
    pub user_nickname: Option<String>,
    /// Stable platform / local / SSO user id (`session_user_id` source).
    /// Used by the client for per-user UI prefs (e.g. turn expand localStorage).
    #[serde(default, rename = "userId", alias = "user_id")]
    pub user_id: Option<String>,
    #[serde(default, rename = "isPlatformAdmin")]
    pub is_platform_admin: bool,
    #[serde(default, rename = "includedTokens")]
    pub included_tokens: u64,
    #[serde(default, rename = "consumedTokens")]
    pub consumed_tokens: u64,
    #[serde(default, rename = "tokenQuotaExhausted")]
    pub token_quota_exhausted: bool,
}

/// In-memory balance snapshot for the chat-start gate. Never persisted: a fresh
/// process starts with an empty cache and pays one live balance check.
#[derive(Debug, Clone)]
struct CachedBalance {
    payload: PartnerBalanceResponse,
    observed_at: Instant,
}

/// A cached balance younger than this serves the chat gate without any HTTP.
/// Missing, older, or exhausted snapshots fall back to `GET /auth/partner/balance`.
const BALANCE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

/// 本地操作者 id：standalone 部署没有控制面时，会话 / 附件 / 用户级设置
/// 都归属于这一个本地身份（桌面端单用户）。
pub const LOCAL_USER_ID: &str = "local";

/// 当前身份归属的用户 id：登录用户优先，standalone 回落到 [`LOCAL_USER_ID`]。
///
/// **只在入口层调用**：桌面端 `require_platform_user_id` / `enter_operator`、
/// Web 端 `platform_session_user_id`、CLI 启动时显式解析操作者。解析结果必须
/// 显式往下传（`SessionUserIdGuard` 或 `*_for(uid)`），库内部
/// （`storage::settings_owner_id` / `AppState::runtime_settings_user_id`）不再
/// 自己回落——拿不到身份就返回 `None` / 报错。
///
/// 这样「谁是当前用户」只有一处规则，且只在边界上回答。
pub fn owner_user_id(auth: &PlatformAuthManager) -> Option<String> {
    if let Some(uid) = auth.platform_user_id() {
        let uid = uid.trim();
        if !uid.is_empty() {
            return Some(uid.to_string());
        }
    }
    if crate::deployment_mode::is_standalone() {
        Some(LOCAL_USER_ID.to_string())
    } else {
        None
    }
}

/// 登录态变化钩子（登录 / 登出 / token 刷新后触发；内置连接器等据此重装配）。
#[derive(Clone)]
struct SessionHook(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for SessionHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionHook")
    }
}

#[derive(Debug)]
pub struct PlatformAuthManager {
    inner: RwLock<Option<PlatformSession>>,
    /// Balance snapshot fed by token-usage report responses (or by a live gate
    /// check). Read by [`Self::ensure_llm_allowed_with_balance`].
    balance_cache: RwLock<Option<CachedBalance>>,
    /// 串行化 refresh / 换票，避免并发使用同一 refresh token。
    refresh_lock: Mutex<()>,
    /// Set by `clear_session_async` so a concurrent refresh/login cannot
    /// re-create the session (via `set_session`) after logout clears it.
    /// Reset to `false` at the start of a new login (`exchange_authorization_code`).
    logging_out: AtomicBool,
    /// Control-plane base URL override. `None` (always, outside tests) uses the
    /// deployment-configured address from [`Self::api_base`].
    api_base_override: RwLock<Option<String>>,
    /// Instant until which [`Self::refresh_if_due`] stays quiet after a failure.
    proactive_backoff_until: RwLock<Option<Instant>>,
    http: reqwest::Client,
    /// 进行中的 `run_platform_login_flow`；`cancel_pending_login` 可中止等待回调。
    login_cancel: RwLock<Option<CancellationToken>>,
    /// 登录态变化钩子（见 [`Self::add_session_hook`]）。
    session_hooks: RwLock<Vec<SessionHook>>,
}

impl Default for PlatformAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformAuthManager {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(None),
            balance_cache: RwLock::new(None),
            refresh_lock: Mutex::new(()),
            logging_out: AtomicBool::new(false),
            api_base_override: RwLock::new(None),
            proactive_backoff_until: RwLock::new(None),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            login_cancel: RwLock::new(None),
            session_hooks: RwLock::new(Vec::new()),
        }
    }

    /// 注册登录态变化钩子：`set_session` / `set_partner_session` / `clear_session*` 后触发。
    ///
    /// 钩子在状态写完、内部锁释放后调用，回调里可以安全读取 `session_view()`。
    pub fn add_session_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        self.session_hooks.write().push(SessionHook(Arc::new(hook)));
    }

    fn notify_session_hooks(&self) {
        let hooks = self.session_hooks.read().clone();
        for hook in hooks {
            (hook.0)();
        }
    }

    fn replace_login_cancel_token(&self) -> CancellationToken {
        let mut guard = self.login_cancel.write();
        if let Some(old) = guard.take() {
            old.cancel();
        }
        let token = CancellationToken::new();
        *guard = Some(token.clone());
        token
    }

    fn clear_login_cancel_token(&self) {
        let _ = self.login_cancel.write().take();
    }

    /// 取消当前正在等待浏览器回调的登录（若有）。
    pub fn cancel_pending_login(&self) {
        if let Some(token) = self.login_cancel.write().take() {
            token.cancel();
            log::info!("platform_auth: login cancelled by user");
        }
    }

    pub fn session_view(&self) -> PlatformSessionView {
        let g = self.inner.read();
        match g.as_ref() {
            Some(s) => {
                let logged_in = !s.access_token.is_empty() && !Self::is_expired(s.expires_at);
                let user_id = s.user.id.trim();
                PlatformSessionView {
                    logged_in,
                    expires_at: Some(s.expires_at),
                    user_nickname: s.user.nickname.clone(),
                    user_id: if logged_in && !user_id.is_empty() {
                        Some(user_id.to_string())
                    } else {
                        None
                    },
                    is_platform_admin: s.user.is_platform_admin,
                    included_tokens: s.user.included_tokens,
                    consumed_tokens: s.user.consumed_tokens,
                    token_quota_exhausted: s.user.token_quota_exhausted,
                }
            }
            None => PlatformSessionView::default(),
        }
    }

    pub fn is_platform_admin(&self) -> bool {
        self.inner
            .read()
            .as_ref()
            .map(|s| s.user.is_platform_admin)
            .unwrap_or(false)
    }

    pub fn platform_user_id(&self) -> Option<String> {
        self.inner
            .read()
            .as_ref()
            .map(|s| s.user.id.clone())
            .filter(|id| !id.trim().is_empty())
    }

    /// 是否存在平台登录态：内存里有会话，或磁盘上还留有 refresh token（`auth.dat`）。
    ///
    /// 桌面端刚启动、内存会话尚未加载（`ensure_access_token()` 还没跑）时，
    /// `auth.dat` 里的 refresh token 仍代表已登录用户；`pointer-server` 多用户
    /// 模式关闭了 auth.dat 持久化（`platform_auth_persist_enabled() == false`），
    /// 该分支恒为 false。
    pub fn has_session(&self) -> bool {
        if self.inner.read().is_some() {
            return true;
        }
        matches!(
            storage::load_platform_refresh_token(),
            Ok(Some(token)) if !token.trim().is_empty()
        )
    }

    pub fn access_token(&self) -> Option<String> {
        let g = self.inner.read();
        g.as_ref().and_then(|s| {
            if Self::is_expired(s.expires_at) {
                None
            } else {
                Some(s.access_token.clone())
            }
        })
    }

    pub fn set_session(&self, session: PlatformSession) {
        if self.logging_out.load(Ordering::SeqCst) {
            log::info!("platform_auth: set_session skipped (logout in progress)");
            return;
        }
        if !session.refresh_token.trim().is_empty() {
            if let Err(e) = storage::save_platform_refresh_token(&session.refresh_token) {
                log::warn!("platform_auth: save refresh to auth.dat failed: {e}");
            }
        }
        // Session replaced (login / token refresh): the cached balance belongs to
        // the previous session, so drop it and let the next gate re-fetch.
        *self.balance_cache.write() = None;
        *self.inner.write() = Some(session);
        self.notify_session_hooks();
    }

    /// Partner OAuth exchange on cloud agent instances (no refresh token, not persisted).
    pub fn set_partner_session(&self, session: PlatformSession) {
        *self.balance_cache.write() = None;
        *self.inner.write() = Some(session);
        log::info!("platform_auth: partner session applied (cloud agent)");
        self.notify_session_hooks();
    }

    pub fn clear_session(&self) {
        self.logging_out.store(true, Ordering::SeqCst);
        let _guard = self.refresh_lock.blocking_lock();
        self.clear_session_inner();
    }

    /// Async variant of [`clear_session`] for use inside async runtimes.
    /// The sync version uses `tokio::Mutex::blocking_lock` which panics inside
    /// a tokio multi-threaded runtime; callers in `async fn` paths must use this.
    ///
    /// Sets `logging_out` so a concurrent refresh/login cannot re-create the
    /// session via `set_session` after we clear it. Acquires `refresh_lock`
    /// with a short timeout so logout never hangs on a stuck/slow refresh
    /// (e.g. platform API unreachable); on timeout it proceeds without the
    /// lock — the `logging_out` flag makes that race-safe.
    pub async fn clear_session_async(&self) {
        self.logging_out.store(true, Ordering::SeqCst);
        match tokio::time::timeout(Duration::from_secs(3), self.refresh_lock.lock()).await {
            Ok(_guard) => self.clear_session_inner(),
            Err(_) => {
                log::warn!(
                    "platform_auth: logout timed out waiting for refresh_lock after 3s; \
                     clearing session without lock (a concurrent refresh may have been in flight)"
                );
                self.clear_session_inner();
            }
        }
    }

    fn clear_session_inner(&self) {
        let refresh = self.inner.read().as_ref().map(|s| s.refresh_token.clone());
        *self.inner.write() = None;
        *self.balance_cache.write() = None;
        if let Err(e) = storage::clear_platform_refresh_token() {
            log::warn!("platform_auth: clear auth.dat failed: {e}");
        }
        if let Some(rt) = refresh.filter(|s| !s.trim().is_empty()) {
            // 现状：这里丢弃 future，撤销请求实际不会发出（本函数是同步上下文，没有
            // runtime 可 spawn）。收敛 clippy 时不改运行时行为，只显式标注这一点。
            #[allow(clippy::let_underscore_future)]
            let _ = tauri_fire_and_forget_revoke(rt);
        }
        self.notify_session_hooks();
    }

    fn sanitize_media_oss(
        media: Option<PlatformMediaOssCredentials>,
    ) -> Option<PlatformMediaOssCredentials> {
        media.filter(|m| {
            !m.endpoint.trim().is_empty()
                && !m.access_key_id.trim().is_empty()
                && !m.access_key_secret.trim().is_empty()
        })
    }

    fn credentials_have_payload(creds: &PlatformLoginCredentials) -> bool {
        creds.api_key.as_ref().is_some_and(|k| !k.trim().is_empty())
            || !creds.provider_api_keys.is_empty()
            || creds.media_oss.is_some()
    }

    fn merge_login_credentials(
        primary: PlatformLoginCredentials,
        overlay: Option<PlatformLoginCredentials>,
    ) -> PlatformLoginCredentials {
        let Some(overlay) = overlay else {
            return primary;
        };
        PlatformLoginCredentials {
            api_key: overlay
                .api_key
                .filter(|k| !k.trim().is_empty())
                .or(primary.api_key),
            llm_provider: overlay
                .llm_provider
                .filter(|p| !p.trim().is_empty())
                .or(primary.llm_provider),
            provider_api_keys: if overlay.provider_api_keys.is_empty() {
                primary.provider_api_keys
            } else {
                overlay.provider_api_keys
            },
            model_catalog: if overlay.model_catalog.is_empty() {
                primary.model_catalog
            } else {
                overlay.model_catalog
            },
            platform_providers: if overlay.platform_providers.is_empty() {
                primary.platform_providers
            } else {
                overlay.platform_providers
            },
            tier_defaults: if overlay.tier_defaults.is_null() {
                primary.tier_defaults
            } else {
                overlay.tier_defaults
            },
            model_catalog_hash: overlay.model_catalog_hash.or(primary.model_catalog_hash),
            media_oss: overlay.media_oss.or(primary.media_oss),
        }
    }

    fn credentials_from_partner_response(
        parsed: PartnerLlmCredentialResponse,
    ) -> Option<PlatformLoginCredentials> {
        let media_oss = Self::sanitize_media_oss(parsed.media_oss);
        if parsed.ok {
            return Some(PlatformLoginCredentials {
                api_key: parsed.api_key.filter(|k| !k.trim().is_empty()),
                llm_provider: parsed.llm_provider.filter(|p| !p.trim().is_empty()),
                provider_api_keys: parsed.provider_api_keys,
                model_catalog: parsed.model_catalog,
                platform_providers: parsed.platform_providers,
                tier_defaults: parsed.tier_defaults,
                model_catalog_hash: parsed.model_catalog_hash,
                media_oss,
            });
        }
        if media_oss.is_some() {
            return Some(PlatformLoginCredentials {
                api_key: None,
                llm_provider: None,
                provider_api_keys: HashMap::new(),
                model_catalog: HashMap::new(),
                platform_providers: Vec::new(),
                tier_defaults: serde_json::Value::Null,
                model_catalog_hash: None,
                media_oss,
            });
        }
        None
    }

    fn valid_session_if_fresh(&self) -> Option<(PlatformSession, PlatformLoginCredentials)> {
        let g = self.inner.read();
        g.as_ref().and_then(|s| {
            if Self::is_expired(s.expires_at) {
                None
            } else {
                Some((s.clone(), PlatformLoginCredentials::default()))
            }
        })
    }

    fn resolve_refresh_token(&self) -> String {
        match self.inner.read().as_ref().map(|s| s.refresh_token.clone()) {
            Some(rt) if !rt.is_empty() => rt,
            _ => match storage::load_platform_refresh_token() {
                Ok(Some(r)) => r,
                Ok(None) => String::new(),
                Err(e) => {
                    log::warn!("platform_auth: auth.dat load failed: {e}");
                    String::new()
                }
            },
        }
    }

    /// Parse `http_status=NNN` (preferred) or `token exchange failed (NNN` from error text.
    fn parse_http_status_from_error(err: &anyhow::Error) -> Option<u16> {
        let msg = err.to_string();
        if let Some(rest) = msg.split("http_status=").nth(1) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(code) = digits.parse::<u16>() {
                return Some(code);
            }
        }
        if let Some(rest) = msg.split("token exchange failed (").nth(1) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(code) = digits.parse::<u16>() {
                return Some(code);
            }
        }
        if let Some(rest) = msg.split("HTTP ").nth(1) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(code) = digits.parse::<u16>() {
                return Some(code);
            }
        }
        None
    }

    /// True when refresh/balance failed because the session/token itself was rejected.
    fn is_refresh_auth_failure(err: &anyhow::Error) -> bool {
        let msg = err.to_string();
        if msg.contains("invalid_refresh_token") || msg.contains("platform_token_expired") {
            return true;
        }
        matches!(Self::parse_http_status_from_error(err), Some(401 | 403))
    }

    /// Transient transport / upstream failures — keep `auth.dat`, do not force re-login.
    /// Prefer HTTP status: 408/429/5xx (and no status = transport) retry; 401/403 do not.
    pub fn is_refresh_transient_failure(&self, err: &anyhow::Error) -> bool {
        let _ = self;
        if Self::is_refresh_auth_failure(err) {
            return false;
        }
        match Self::parse_http_status_from_error(err) {
            Some(408 | 429) => true,
            Some(code) if (500..=599).contains(&code) => true,
            Some(_) => false,
            None => true,
        }
    }

    /// Backoff after transient platform HTTP failure `attempt` (1-based failed try).
    fn refresh_transient_retry_delay(attempt: u32) -> Duration {
        match attempt {
            1 => Duration::from_millis(800),
            2 => Duration::from_millis(2_000),
            _ => Duration::from_millis(4_000),
        }
    }

    async fn sleep_transient_retry(&self, attempt: u32, op: &str) {
        let delay = Self::refresh_transient_retry_delay(attempt);
        log::info!(
            "platform_auth: retrying {op} in {}ms (retry {}/{})",
            delay.as_millis(),
            attempt,
            REFRESH_TRANSIENT_RETRY_COUNT
        );
        tokio::time::sleep(delay).await;
    }

    fn is_expired(expires_at: i64) -> bool {
        let now = Utc::now().timestamp();
        expires_at <= now + EXPIRY_BUFFER_SEC
    }

    fn api_base() -> String {
        platform_endpoints::api_base()
    }

    /// Control-plane base for this manager: the override when set (tests /
    /// embedded mocks), otherwise the deployment-configured address.
    ///
    /// Sibling clients that build their own URLs (`skills::org_sync`,
    /// `platform_agents`) resolve the base through this so they hit the same
    /// control plane — and the same test seam — as the manager itself.
    pub(crate) fn request_base(&self) -> String {
        match self.api_base_override.read().as_deref() {
            Some(base) if !base.trim().is_empty() => base.trim().to_string(),
            _ => Self::api_base(),
        }
    }

    /// Test seam: point this manager (and the sibling clients that resolve their
    /// base through [`request_base`]) at a mock control plane.
    #[cfg(test)]
    pub(crate) fn set_request_base_for_test(&self, base: impl Into<String>) {
        *self.api_base_override.write() = Some(base.into());
    }

    /// Whether this manager has a control plane to talk to at all.
    fn control_plane_bound(&self) -> bool {
        !self.request_base().trim().is_empty()
    }

    fn client_id() -> String {
        platform_endpoints::oauth_client_id()
    }

    /// 环境变量指定的首选 loopback 端口（默认 19427）。
    fn preferred_loopback_port() -> u16 {
        std::env::var("POINTER_OAUTH_LOOPBACK_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_LOOPBACK_PORT)
    }

    pub fn redirect_uri_for_port(port: u16) -> String {
        format!("http://127.0.0.1:{port}/callback")
    }

    pub fn build_authorize_url_for_redirect(
        redirect_uri: &str,
        code_challenge: &str,
        state: &str,
    ) -> String {
        Self::build_authorize_url_for_redirect_as(
            &Self::client_id(),
            redirect_uri,
            code_challenge,
            state,
        )
    }

    /// 同 [`Self::build_authorize_url_for_redirect`]，但 client_id 由调用方指定。
    ///
    /// 服务端（pointer-server）用自己的客户端 id（默认 `pointer-server`），
    /// 与桌面端的 `pointer-desktop` 区分开——两者的 redirect_uri 规则不同。
    pub fn build_authorize_url_for_redirect_as(
        client_id: &str,
        redirect_uri: &str,
        code_challenge: &str,
        state: &str,
    ) -> String {
        let web = Self::api_base();
        format!(
            "{web}/oauth/authorize?client_id={client_id}&redirect_uri={}&code_challenge={code_challenge}&code_challenge_method=S256&state={state}",
            urlencoding_encode(redirect_uri),
        )
    }

    pub fn build_authorize_url_for_port(port: u16, code_challenge: &str, state: &str) -> String {
        Self::build_authorize_url_for_redirect(
            &Self::redirect_uri_for_port(port),
            code_challenge,
            state,
        )
    }

    pub fn generate_pkce() -> (String, String) {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        (verifier, challenge)
    }

    /// `client_id` 必须与发起授权时用的一致——控制面把授权码绑定到客户端，
    /// 换码时换了 id 会被判「授权码与客户端不匹配」。
    pub async fn exchange_authorization_code(
        &self,
        client_id: &str,
        code: &str,
        code_verifier: &str,
        state: &str,
        redirect_uri: &str,
    ) -> Result<(PlatformSession, PlatformLoginCredentials)> {
        let client_env = crate::client_env::collect_login_client_env();
        let body = serde_json::json!({
            "grant_type": "authorization_code",
            "client_id": client_id,
            "code": code,
            "code_verifier": code_verifier,
            "redirect_uri": redirect_uri,
            "client_env": client_env,
        });
        let _guard = self.refresh_lock.lock().await;
        // A previous logout may have set this flag; clear it so the new login
        // session can be stored by `set_session` below.
        self.logging_out.store(false, Ordering::SeqCst);
        let (session, creds) = self.post_token(body).await?;
        if state != "pointer-app" {
            log::debug!("platform_auth: oauth state={state}");
        }
        self.set_session(session.clone());
        Ok((session, creds))
    }

    pub async fn refresh_if_needed(
        &self,
    ) -> Result<Option<(PlatformSession, PlatformLoginCredentials)>> {
        self.refresh_inner(false, true).await
    }

    /// True when the stored access token is inside [`EXPIRY_BUFFER_SEC`] of
    /// expiry — the window the proactive paths (request entry point, background
    /// keeper) renew in.
    pub fn access_token_due(&self) -> bool {
        let g = self.inner.read();
        match g.as_ref() {
            Some(s) => !s.access_token.is_empty() && Self::is_expired(s.expires_at),
            None => false,
        }
    }

    /// Renew the access token ahead of expiry, like the desktop client's
    /// `require_logged_in` gate does before every call.
    ///
    /// Steady state is a local check and returns without any HTTP; the platform
    /// is only contacted inside the [`EXPIRY_BUFFER_SEC`] window. A failure is
    /// reported but **never destructive**: the session stays, so a network blip
    /// cannot log the user out (the request path's `401` retry owns cleanup), and
    /// further proactive attempts back off for [`PROACTIVE_REFRESH_BACKOFF`].
    pub async fn refresh_if_due(&self) -> Result<Option<PlatformLoginCredentials>> {
        if !self.access_token_due() || !self.control_plane_bound() {
            return Ok(None);
        }
        if !self.proactive_refresh_allowed() {
            return Ok(None);
        }
        match self.refresh_inner(false, false).await {
            Ok(Some((_session, creds))) => {
                *self.proactive_backoff_until.write() = None;
                Ok(Some(creds))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                *self.proactive_backoff_until.write() =
                    Some(Instant::now() + PROACTIVE_REFRESH_BACKOFF);
                Err(e)
            }
        }
    }

    fn proactive_refresh_allowed(&self) -> bool {
        match *self.proactive_backoff_until.read() {
            Some(until) => Instant::now() >= until,
            None => true,
        }
    }

    /// Refresh without the local freshness check.
    ///
    /// Used after a `401`: the platform rejected a token this process still
    /// believed valid (revoked session, clock skew), so `refresh_if_needed`'s
    /// early return would send the same dead token again.
    async fn refresh_forced(
        &self,
    ) -> Result<Option<(PlatformSession, PlatformLoginCredentials)>> {
        self.refresh_inner(true, true).await
    }

    /// Shared refresh body.
    ///
    /// `force` skips the freshness short-circuit; `clear_on_auth_failure` decides
    /// whether a rejected refresh token drops the local session (interactive
    /// callers) or is left for the `401` retry path (proactive renewals).
    async fn refresh_inner(
        &self,
        force: bool,
        clear_on_auth_failure: bool,
    ) -> Result<Option<(PlatformSession, PlatformLoginCredentials)>> {
        if !force {
            if let Some(fresh) = self.valid_session_if_fresh() {
                return Ok(Some(fresh));
            }
        }

        let _guard = self.refresh_lock.lock().await;

        if !force {
            if let Some(fresh) = self.valid_session_if_fresh() {
                return Ok(Some(fresh));
            }
        }

        // Without a control plane there is nothing to refresh against. A stale session
        // left over from a previous binding would otherwise build a request against a
        // relative URL and spin the transient retry loop (plus the log spam) on every
        // caller: startup, the background flush, the Tauri command and the chat gate.
        if !self.control_plane_bound() {
            return Ok(None);
        }

        let refresh = self.resolve_refresh_token();
        if refresh.is_empty() {
            return Ok(None);
        }
        let body = serde_json::json!({
            "grant_type": "refresh_token",
            "client_id": Self::client_id(),
            "refresh_token": refresh,
        });

        // Transient network blips: retry with backoff before failing the chat turn.
        let mut last_err: Option<anyhow::Error> = None;
        for attempt in 1..=REFRESH_TRANSIENT_MAX_ATTEMPTS {
            match self.post_token(body.clone()).await {
                Ok((session, creds)) => {
                    self.set_session(session.clone());
                    if attempt > 1 {
                        log::info!(
                            "platform_auth: refresh succeeded after transient retry attempt={attempt}/{}",
                            REFRESH_TRANSIENT_MAX_ATTEMPTS
                        );
                    }
                    return Ok(Some((session, creds)));
                }
                Err(e) if Self::is_refresh_auth_failure(&e) => {
                    log::warn!("platform_auth: refresh auth failure: {e}");
                    if clear_on_auth_failure && self.valid_session_if_fresh().is_none() {
                        self.clear_session_inner();
                    }
                    return Err(e);
                }
                Err(e) => {
                    log::warn!(
                        "platform_auth: refresh transient failure attempt={attempt}/{}: {e:#}",
                        REFRESH_TRANSIENT_MAX_ATTEMPTS
                    );
                    last_err = Some(e);
                    if attempt < REFRESH_TRANSIENT_MAX_ATTEMPTS {
                        self.sleep_transient_retry(attempt, "refresh").await;
                    }
                }
            }
        }

        let err = last_err.unwrap_or_else(|| anyhow!("platform refresh failed"));
        log::warn!(
            "platform_auth: refresh gave up after {} transient attempts: {err:#}",
            REFRESH_TRANSIENT_MAX_ATTEMPTS
        );
        Err(err)
    }

    pub async fn ensure_access_token(&self) -> Result<String> {
        if let Some(tok) = self.access_token() {
            return Ok(tok);
        }
        match self.refresh_if_needed().await {
            Ok(Some((s, _))) => Ok(s.access_token),
            Ok(None) => Err(PlatformLoginRequired.into()),
            Err(e) if self.is_refresh_transient_failure(&e) => {
                log::warn!("platform_auth: ensure_access_token transient refresh failure: {e:#}");
                Err(anyhow!("网络异常，暂时无法刷新登录态，请稍后重试"))
            }
            Err(e) => Err(e),
        }
    }

    /// Send one authenticated platform request, renewing the token once on `401`.
    ///
    /// `send` receives the bearer token and issues the request. A `401` means the
    /// platform rejected a token this process still believed valid, so the session
    /// is refreshed (bypassing the local freshness check) and `send` runs exactly
    /// once more with the new token.
    ///
    /// Only when the renewal itself fails — dead refresh token, or the retry is
    /// rejected too — is the session cleared and `platform_token_expired`
    /// returned, which keeps the error contract every caller already handles. A
    /// transient refresh failure keeps the session (a network blip must not log
    /// the user out) and surfaces the network error instead.
    ///
    /// Shared with the sibling clients that issue their own authenticated
    /// requests (`skills::org_sync`, `platform_agents`): a `401` there must
    /// renew and retry, never surface as "session expired" on the first miss.
    pub(crate) async fn with_token_retry<F, Fut>(&self, send: F) -> Result<reqwest::Response>
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = Result<reqwest::Response>>,
    {
        let token = self.ensure_access_token().await?;
        let resp = send(token).await?;
        if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(resp);
        }
        log::info!("platform_auth: platform rejected the access token (401); refreshing once");
        match self.refresh_forced().await {
            Ok(Some((session, _creds))) => {
                let resp = send(session.access_token).await?;
                if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
                    return Ok(resp);
                }
                log::warn!("platform_auth: retry with the refreshed token is still 401; clearing");
                self.clear_session_async().await;
                Err(anyhow!("platform_token_expired"))
            }
            Ok(None) => {
                // Nothing to renew with (no refresh token / no control plane).
                self.clear_session_async().await;
                Err(anyhow!("platform_token_expired"))
            }
            Err(e) => {
                log::warn!("platform_auth: refresh after 401 failed: {e:#}");
                if Self::is_refresh_auth_failure(&e) {
                    self.clear_session_async().await;
                    Err(anyhow!("platform_token_expired"))
                } else {
                    Err(anyhow!("网络异常，暂时无法刷新登录态，请稍后重试"))
                }
            }
        }
    }

    pub async fn load_persisted_session(&self) -> Result<Option<PlatformLoginCredentials>> {
        match self.refresh_if_needed().await {
            Ok(Some((_session, token_creds))) => {
                let fetched = match self.fetch_llm_credentials().await {
                    Ok(creds) => creds,
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("token_quota_exhausted") {
                            log::warn!(
                                "platform_auth: startup llm-credentials blocked (quota exhausted)"
                            );
                        } else {
                            log::warn!(
                                "platform_auth: startup llm-credentials fetch failed: {e:#}"
                            );
                        }
                        None
                    }
                };
                let merged = Self::merge_login_credentials(token_creds, fetched);
                if Self::credentials_have_payload(&merged) {
                    Ok(Some(merged))
                } else {
                    Ok(None)
                }
            }
            Ok(None) => Ok(None),
            Err(e) => {
                log::warn!("platform_auth: startup refresh failed: {e}");
                Ok(None)
            }
        }
    }

    /// Back-compat alias; prefer [`load_persisted_session`].
    pub async fn load_from_keyring(&self) -> Result<bool> {
        Ok(self.load_persisted_session().await?.is_some())
    }

    async fn post_token(
        &self,
        body: serde_json::Value,
    ) -> Result<(PlatformSession, PlatformLoginCredentials)> {
        let url = format!(
            "{}/auth/app/token",
            self.request_base().trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("token request failed")?;
        let status = resp.status();
        let text = resp.text().await.context("read token response")?;
        if !status.is_success() {
            // Stable `http_status=` tag so clients classify auth vs transient without brittle substrings.
            return Err(anyhow!(
                "token exchange failed http_status={} ({status}): {text}",
                status.as_u16()
            ));
        }
        let parsed: AppTokenResponse =
            serde_json::from_str(&text).context("parse token response")?;
        let expires_at = Utc::now().timestamp() + parsed.expires_in as i64;
        let session = PlatformSession {
            access_token: parsed.access_token,
            refresh_token: parsed.refresh_token,
            expires_at,
            agent_id: parsed.agent_id,
            user: PlatformUserSummary {
                id: parsed.user.id,
                nickname: parsed.user.nickname,
                is_platform_admin: parsed.user.is_platform_admin,
                included_tokens: parsed.user.included_tokens,
                consumed_tokens: parsed.user.consumed_tokens,
                token_quota_exhausted: parsed.user.token_quota_exhausted,
            },
        };
        let creds = PlatformLoginCredentials {
            api_key: parsed.api_key.filter(|k| !k.trim().is_empty()),
            llm_provider: parsed.llm_provider.filter(|p| !p.trim().is_empty()),
            provider_api_keys: parsed.provider_api_keys,
            model_catalog: parsed.model_catalog,
            platform_providers: parsed.platform_providers,
            tier_defaults: parsed.tier_defaults,
            model_catalog_hash: parsed.model_catalog_hash,
            media_oss: Self::sanitize_media_oss(parsed.media_oss),
        };
        Ok((session, creds))
    }

    pub fn platform_agent_id(&self) -> Option<String> {
        self.inner
            .read()
            .as_ref()
            .map(|s| s.agent_id.clone())
            .filter(|id| !id.is_empty())
    }

    pub fn token_quota_exhausted(&self) -> bool {
        self.inner
            .read()
            .as_ref()
            .map(|s| s.user.token_quota_exhausted)
            .unwrap_or(false)
    }

    fn set_token_quota_exhausted(&self, exhausted: bool) {
        let mut guard = self.inner.write();
        if let Some(session) = guard.as_mut() {
            if session.user.token_quota_exhausted != exhausted {
                session.user.token_quota_exhausted = exhausted;
                log::info!(
                    "platform_auth: token_quota_exhausted set to {exhausted} user_id={}",
                    session.user.id
                );
            }
        }
    }

    /// Record a balance payload observed from a token-usage report response.
    ///
    /// Report ingest charges the account before answering, so the piggybacked
    /// snapshot is post-charge and can serve the next chat-start gate without an
    /// extra `GET /auth/partner/balance`.
    pub fn apply_balance_snapshot(&self, payload: PartnerBalanceResponse) {
        log::info!(
            "platform_auth: balance snapshot from token-usage report balance_yuan={} exhausted={}",
            payload.balance_yuan,
            payload.token_quota_exhausted
        );
        self.set_token_quota_exhausted(payload.token_quota_exhausted);
        self.store_balance_cache(&payload);
    }

    fn store_balance_cache(&self, payload: &PartnerBalanceResponse) {
        *self.balance_cache.write() = Some(CachedBalance {
            payload: payload.clone(),
            observed_at: Instant::now(),
        });
    }

    /// Gate cache lookup: `None` when the snapshot is missing, older than
    /// [`BALANCE_CACHE_TTL`], or reports an exhausted quota.
    ///
    /// An exhausted snapshot is deliberately not trusted — the composer blocks
    /// sends while the session is flagged exhausted, so serving it from cache
    /// would keep a user who just topped up locked out for the whole TTL.
    fn cached_balance_if_usable(&self) -> Option<(PartnerBalanceResponse, Duration)> {
        let guard = self.balance_cache.read();
        let entry = guard.as_ref()?;
        let age = entry.observed_at.elapsed();
        if age > BALANCE_CACHE_TTL || entry.payload.token_quota_exhausted {
            return None;
        }
        Some((entry.payload.clone(), age))
    }

    pub async fn report_token_usage_multipart(
        &self,
        metadata: &serde_json::Value,
        zip_path: Option<&std::path::Path>,
    ) -> Result<Option<PartnerBalanceResponse>> {
        let url = format!(
            "{}/auth/partner/token-usage",
            self.request_base().trim_end_matches('/')
        );
        let meta_str = serde_json::to_string(metadata).context("serialize token usage metadata")?;
        // Read the archive once: the retry after a 401 rebuilds the multipart body
        // from memory instead of touching the filesystem again.
        let zip_bytes = match zip_path {
            Some(path) => Some(
                tokio::fs::read(path)
                    .await
                    .with_context(|| format!("read history archive {}", path.display()))?,
            ),
            None => None,
        };
        let http = self.http.clone();
        let resp = self
            .with_token_retry(|token| {
                let http = http.clone();
                let url = url.clone();
                let meta_str = meta_str.clone();
                let zip_bytes = zip_bytes.clone();
                async move {
                    let mut form = reqwest::multipart::Form::new().text("metadata", meta_str);
                    if let Some(bytes) = zip_bytes {
                        let part = reqwest::multipart::Part::bytes(bytes)
                            .file_name("history.zip")
                            .mime_str("application/zip")
                            .context("zip mime")?;
                        form = form.part("history_archive", part);
                    }
                    http.post(&url)
                        .header("Authorization", format!("Bearer {token}"))
                        .multipart(form)
                        .send()
                        .await
                        .context("token usage multipart report failed")
                }
            })
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "token usage multipart report failed: HTTP {status}: {text}"
            ));
        }
        Ok(Self::balance_from_report_response(resp).await)
    }

    pub async fn report_token_usage(
        &self,
        body: serde_json::Value,
    ) -> Result<Option<PartnerBalanceResponse>> {
        let url = format!(
            "{}/auth/partner/token-usage",
            self.request_base().trim_end_matches('/')
        );
        let http = self.http.clone();
        let resp = self
            .with_token_retry(|token| {
                let http = http.clone();
                let url = url.clone();
                let body = body.clone();
                async move {
                    http.post(&url)
                        .header("Authorization", format!("Bearer {token}"))
                        .json(&body)
                        .send()
                        .await
                        .context("token usage report failed")
                }
            })
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("token usage report failed: HTTP {status}: {text}"));
        }
        Ok(Self::balance_from_report_response(resp).await)
    }

    /// Balance piggybacked on a `POST /auth/partner/token-usage` response.
    ///
    /// Older servers answer `{id, received}` only; a response without
    /// `balance_yuan` yields `None` so the cache keeps its previous value and
    /// timestamp instead of being overwritten with a default.
    async fn balance_from_report_response(
        resp: reqwest::Response,
    ) -> Option<PartnerBalanceResponse> {
        let body: PartnerTokenUsageReportResponse = resp.json().await.ok()?;
        Self::balance_snapshot_from_report_body(body)
    }

    /// Pure mapping from a report body to a cacheable snapshot. A body without
    /// `balance_yuan` yields `None` so the caller keeps the previous cache entry
    /// and its timestamp instead of storing a default.
    fn balance_snapshot_from_report_body(
        body: PartnerTokenUsageReportResponse,
    ) -> Option<PartnerBalanceResponse> {
        let balance_yuan = body.balance_yuan?;
        Some(PartnerBalanceResponse {
            balance_yuan,
            token_quota_exhausted: body.token_quota_exhausted.unwrap_or(false),
            message: body.message,
            model_catalog_hash: body.model_catalog_hash,
        })
    }

    pub async fn fetch_llm_credentials(&self) -> Result<Option<PlatformLoginCredentials>> {
        let url = format!(
            "{}/auth/partner/llm-credentials",
            self.request_base().trim_end_matches('/')
        );
        let http = self.http.clone();
        let resp = self
            .with_token_retry(|token| {
                let http = http.clone();
                let url = url.clone();
                async move {
                    http.get(&url)
                        .header("Authorization", format!("Bearer {token}"))
                        .send()
                        .await
                        .context("llm-credentials request failed")
                }
            })
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            log::warn!("platform_auth: llm-credentials HTTP {status}: {text}");
            // Fail closed for callers that treat Ok(None) as "no keys"; gate uses Err path via ensure_llm_allowed.
            return Ok(None);
        }
        let parsed: PartnerLlmCredentialResponse = resp.json().await?;
        if parsed.error_code.as_deref() == Some("token_quota_exhausted") {
            self.set_token_quota_exhausted(true);
            return Err(anyhow!("token_quota_exhausted"));
        }
        if !parsed.ok {
            let code = parsed.error_code.as_deref().unwrap_or("llm_unavailable");
            log::warn!("platform_auth: llm-credentials unavailable error_code={code}");
            return Err(anyhow!("{code}"));
        }
        if parsed.included_tokens.is_some() || parsed.consumed_tokens.is_some() {
            let mut guard = self.inner.write();
            if let Some(session) = guard.as_mut() {
                if let Some(v) = parsed.included_tokens {
                    session.user.included_tokens = v;
                }
                if let Some(v) = parsed.consumed_tokens {
                    session.user.consumed_tokens = v;
                }
            }
            log::info!(
                "platform_auth: llm-credentials token quota included={:?} consumed={:?}",
                parsed.included_tokens,
                parsed.consumed_tokens
            );
        }
        self.set_token_quota_exhausted(false);
        Ok(Self::credentials_from_partner_response(parsed))
    }

    /// Live balance check for chat-start gate. **No-op in standalone mode.**
    ///
    /// Uses `GET /auth/partner/balance` (not llm-credentials). Login / key refresh unchanged.
    /// Transient network/5xx errors retry with the same backoff as token refresh; still fail-closed
    /// after retries. Soft overdraft on charge remains server-side.
    pub async fn ensure_llm_allowed(&self) -> Result<()> {
        self.ensure_llm_allowed_with_balance().await.map(|_| ())
    }

    /// Same gate as [`Self::ensure_llm_allowed`], returning the successful lightweight
    /// balance payload so the chat owner may refresh the read-only model catalog.
    pub async fn ensure_llm_allowed_with_balance(&self) -> Result<Option<PartnerBalanceResponse>> {
        if crate::deployment_mode::is_standalone() || !self.session_view().logged_in {
            return Ok(None);
        }
        if let Some((cached, age)) = self.cached_balance_if_usable() {
            // 缓存里的快照带着最近一次响应（含 token-usage 回传）里的目录哈希；
            // 保留它，聊天侧每轮都能比对哈希并在平台目录变化时重拉凭证。
            // 本地缓存文件存的就是服务端哈希（apply_login_credentials 写入），
            // 所以哈希没变时不会重复触发重拉。
            log::info!(
                "platform_auth: balance gate served from memory cache age_ms={}",
                age.as_millis()
            );
            return Ok(Some(cached));
        }
        match self.fetch_partner_balance().await {
            Ok(bal) => {
                self.set_token_quota_exhausted(bal.token_quota_exhausted);
                self.store_balance_cache(&bal);
                if bal.token_quota_exhausted {
                    return Err(anyhow!("token_quota_exhausted"));
                }
                Ok(Some(bal))
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("token_quota_exhausted") {
                    self.set_token_quota_exhausted(true);
                    return Err(e);
                }
                log::warn!("platform_auth: partner balance check failed: {e:#}");
                if Self::is_refresh_auth_failure(&e) {
                    return Err(e);
                }
                if self.is_refresh_transient_failure(&e) {
                    return Err(anyhow!("网络异常，请检查网络链接是否正常，然后重试。"));
                }
                Err(e)
            }
        }
    }

    /// Fetch the full catalog only when the balance response advertises a new version.
    /// A refresh failure is intentionally returned to the caller as a soft error; it must
    /// not change the outcome of the already-successful balance gate.
    pub async fn refresh_llm_credentials_if_model_catalog_changed(
        &self,
        server_hash: Option<&str>,
    ) -> Result<Option<PlatformLoginCredentials>> {
        let Some(server_hash) = server_hash.filter(|hash| !hash.trim().is_empty()) else {
            return Ok(None);
        };
        if storage::platform_model_catalog_cache_hash()?.as_deref() == Some(server_hash) {
            return Ok(None);
        }
        let Some(mut creds) = self.fetch_llm_credentials().await? else {
            return Ok(None);
        };
        if creds.platform_providers.is_empty() {
            return Ok(None);
        }
        // 优先用凭证响应自带的哈希（比余额快照更新）；旧服务端不带时回退到余额里的。
        if creds.model_catalog_hash.is_none() {
            creds.model_catalog_hash = Some(server_hash.to_owned());
        }
        Ok(Some(creds))
    }

    /// Query official account balance for run_chat gate (with transient retries).
    pub async fn fetch_partner_balance(&self) -> Result<PartnerBalanceResponse> {
        let url = format!(
            "{}/auth/partner/balance",
            self.request_base().trim_end_matches('/')
        );
        let mut last_err: Option<anyhow::Error> = None;
        for attempt in 1..=REFRESH_TRANSIENT_MAX_ATTEMPTS {
            // Each attempt re-resolves the access token and renews it once on a 401.
            match self.fetch_partner_balance_once(&url).await {
                Ok(parsed) => {
                    if attempt > 1 {
                        log::info!(
                            "platform_auth: partner balance succeeded after transient retry attempt={attempt}/{}",
                            REFRESH_TRANSIENT_MAX_ATTEMPTS
                        );
                    }
                    log::info!(
                        "platform_auth: partner balance_yuan={} exhausted={}",
                        parsed.balance_yuan,
                        parsed.token_quota_exhausted
                    );
                    return Ok(parsed);
                }
                Err(e) if Self::is_refresh_auth_failure(&e) => {
                    log::warn!("platform_auth: partner balance auth failure: {e:#}");
                    return Err(e);
                }
                Err(e) if self.is_refresh_transient_failure(&e) => {
                    log::warn!(
                        "platform_auth: partner balance transient failure attempt={attempt}/{}: {e:#}",
                        REFRESH_TRANSIENT_MAX_ATTEMPTS
                    );
                    last_err = Some(e);
                    if attempt < REFRESH_TRANSIENT_MAX_ATTEMPTS {
                        self.sleep_transient_retry(attempt, "partner balance").await;
                    }
                }
                Err(e) => {
                    log::warn!("platform_auth: partner balance non-retryable failure: {e:#}");
                    return Err(e);
                }
            }
        }
        let err = last_err.unwrap_or_else(|| anyhow!("partner balance request failed"));
        log::warn!(
            "platform_auth: partner balance gave up after {} transient attempts: {err:#}",
            REFRESH_TRANSIENT_MAX_ATTEMPTS
        );
        Err(err)
    }

    async fn fetch_partner_balance_once(
        &self,
        url: &str,
    ) -> Result<PartnerBalanceResponse> {
        let http = self.http.clone();
        let resp = self
            .with_token_retry(|token| {
                let http = http.clone();
                let url = url.to_string();
                async move {
                    http.get(&url)
                        .header("Authorization", format!("Bearer {token}"))
                        .send()
                        .await
                        .context("partner balance request failed")
                }
            })
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "partner balance request failed http_status={} (HTTP {status}): {text}",
                status.as_u16()
            ));
        }
        resp.json().await.context("parse partner balance")
    }

    pub async fn fetch_llm_api_key(&self) -> Result<Option<String>> {
        Ok(self.fetch_llm_credentials().await?.and_then(|c| c.api_key))
    }
}

/// One browser session a proactive keeper may renew.
///
/// Carries the session id so the caller can store the refreshed credentials next
/// to the session it belongs to (pointer-server keeps a credential copy per
/// browser session).
#[derive(Clone)]
pub struct SessionRefreshTarget {
    pub session_id: String,
    pub auth: Arc<PlatformAuthManager>,
    /// Local (standalone password) sessions never talk to a control plane.
    pub local_session: bool,
}

/// Renew every target whose access token is inside the expiry window.
///
/// Returns `(session_id, fresh credentials)` for the sessions that actually
/// refreshed, so the caller can update its own credential store. Failures are
/// logged and skipped: the session is left for the request-path `401` retry,
/// which is the only place allowed to clear it.
pub async fn refresh_due_sessions(
    targets: Vec<SessionRefreshTarget>,
) -> Vec<(String, PlatformLoginCredentials)> {
    let mut refreshed = Vec::new();
    for target in targets {
        if target.local_session {
            continue;
        }
        match target.auth.refresh_if_due().await {
            Ok(Some(creds)) => refreshed.push((target.session_id, creds)),
            Ok(None) => {}
            Err(e) => log::warn!(
                "platform_auth: proactive refresh failed session={}: {e:#}",
                target.session_id
            ),
        }
    }
    refreshed
}

fn urlencoding_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct AppTokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    agent_id: String,
    user: AppTokenUser,
    api_key: Option<String>,
    llm_provider: Option<String>,
    #[serde(default)]
    provider_api_keys: HashMap<String, String>,
    #[serde(
        default,
        rename = "modelCatalog",
        alias = "model_catalog",
        alias = "providerModels"
    )]
    model_catalog: HashMap<String, Vec<String>>,
    #[serde(default, rename = "platformProviders", alias = "platform_providers")]
    platform_providers: Vec<PlatformProviderTemplate>,
    #[serde(default, rename = "tierDefaults", alias = "tier_defaults")]
    tier_defaults: serde_json::Value,
    #[serde(default, rename = "modelCatalogHash", alias = "model_catalog_hash")]
    model_catalog_hash: Option<String>,
    #[serde(default, rename = "mediaOss", alias = "media_oss")]
    media_oss: Option<PlatformMediaOssCredentials>,
}

#[derive(Debug, Deserialize)]
struct AppTokenUser {
    id: String,
    nickname: Option<String>,
    #[serde(default, rename = "is_platform_admin")]
    is_platform_admin: bool,
    #[serde(default, rename = "included_tokens")]
    included_tokens: u64,
    #[serde(default, rename = "consumed_tokens")]
    consumed_tokens: u64,
    #[serde(default, rename = "token_quota_exhausted")]
    token_quota_exhausted: bool,
}

async fn tauri_fire_and_forget_revoke(refresh_token: String) -> Result<()> {
    let url = format!(
        "{}/auth/app/logout",
        PlatformAuthManager::api_base().trim_end_matches('/')
    );
    let _ = reqwest::Client::new()
        .post(url)
        .json(&serde_json::json!({ "refresh_token": refresh_token }))
        .send()
        .await;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct PartnerLlmCredentialResponse {
    ok: bool,
    api_key: Option<String>,
    llm_provider: Option<String>,
    #[serde(default)]
    provider_api_keys: HashMap<String, String>,
    #[serde(
        default,
        rename = "modelCatalog",
        alias = "model_catalog",
        alias = "providerModels"
    )]
    model_catalog: HashMap<String, Vec<String>>,
    #[serde(default, rename = "platformProviders", alias = "platform_providers")]
    platform_providers: Vec<PlatformProviderTemplate>,
    #[serde(default, rename = "tierDefaults", alias = "tier_defaults")]
    tier_defaults: serde_json::Value,
    #[serde(default, rename = "modelCatalogHash", alias = "model_catalog_hash")]
    model_catalog_hash: Option<String>,
    #[serde(default)]
    error_code: Option<String>,
    #[serde(default, rename = "included_tokens")]
    included_tokens: Option<u64>,
    #[serde(default, rename = "consumed_tokens")]
    consumed_tokens: Option<u64>,
    #[serde(default, rename = "mediaOss", alias = "media_oss")]
    media_oss: Option<PlatformMediaOssCredentials>,
}

/// `POST /auth/partner/token-usage` response. Every balance field is optional so
/// an older server (or a build without billing) stays compatible.
#[derive(Debug, Clone, Deserialize)]
struct PartnerTokenUsageReportResponse {
    #[serde(default)]
    balance_yuan: Option<String>,
    #[serde(
        default,
        rename = "token_quota_exhausted",
        alias = "tokenQuotaExhausted"
    )]
    token_quota_exhausted: Option<bool>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default, rename = "modelCatalogHash", alias = "model_catalog_hash")]
    model_catalog_hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PartnerBalanceResponse {
    pub balance_yuan: String,
    #[serde(default, rename = "token_quota_exhausted")]
    pub token_quota_exhausted: bool,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, rename = "modelCatalogHash", alias = "model_catalog_hash")]
    pub model_catalog_hash: Option<String>,
}

/// 从首选端口起扫描，绑定第一个可用的 127.0.0.1 端口。
///
/// 每次登录尽量换端口：浏览器会对 `127.0.0.1:port` 做 TCP/HTTP keep-alive，
/// 第二次仍绑同一端口时，回调 GET 可能打到已失效的旧连接上，表现为
/// 「第一次登录成功、退出后再登卡住」（仅空 TCP、无 HTTP）。
pub async fn bind_loopback_listener() -> Result<(tokio::net::TcpListener, u16)> {
    let preferred = PlatformAuthManager::preferred_loopback_port();
    let last = LAST_LOOPBACK_PORT.load(Ordering::SeqCst);
    let start_offset =
        if last >= preferred && last < preferred.saturating_add(LOOPBACK_PORT_SCAN_COUNT) {
            // Prefer the port after the last successful bind.
            ((last - preferred) as u32 + 1) % (LOOPBACK_PORT_SCAN_COUNT as u32)
        } else {
            0
        };

    let mut last_err: Option<std::io::Error> = None;
    for i in 0..LOOPBACK_PORT_SCAN_COUNT {
        let offset = ((start_offset + i as u32) % (LOOPBACK_PORT_SCAN_COUNT as u32)) as u16;
        let port = preferred.saturating_add(offset);
        match tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await {
            Ok(listener) => {
                LAST_LOOPBACK_PORT.store(port, Ordering::SeqCst);
                log::info!("platform_auth: bound port={port}");
                return Ok((listener, port));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e).context("bind loopback oauth listener"),
        }
    }
    let end = preferred.saturating_add(LOOPBACK_PORT_SCAN_COUNT.saturating_sub(1));
    if let Some(e) = last_err {
        Err(anyhow!(
            "no free loopback port in range {preferred}..{end} (last error: {e})"
        ))
    } else {
        Err(anyhow!("no free loopback port in range {preferred}..{end}"))
    }
}

/// After bind: connect to self to verify localhost is not blocked.
pub async fn probe_loopback(listener: &tokio::net::TcpListener, port: u16) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    log::info!("platform_auth: loopback probe start port={port}");
    let addr = format!("127.0.0.1:{port}");
    let probe = async {
        let accept_fut = listener.accept();
        let connect_fut = tokio::net::TcpStream::connect(&addr);
        let ((mut inbound, _), mut outbound) =
            tokio::try_join!(accept_fut, connect_fut).context("loopback probe connect/accept")?;
        outbound
            .write_all(b"GET /probe HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .context("loopback probe write request")?;
        let mut buf = [0u8; 512];
        let n = inbound
            .read(&mut buf)
            .await
            .context("loopback probe read request")?;
        if n == 0 {
            anyhow::bail!("loopback probe empty read");
        }
        inbound
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .context("loopback probe write response")?;
        let _ = outbound.read(&mut buf).await;
        let _ = inbound.shutdown().await;
        let _ = outbound.shutdown().await;
        Ok::<(), anyhow::Error>(())
    };

    match tokio::time::timeout(Duration::from_secs(LOOPBACK_PROBE_TIMEOUT_SEC), probe).await {
        Ok(Ok(())) => {
            log::info!("platform_auth: loopback probe ok port={port}");
            Ok(())
        }
        Ok(Err(e)) => Err(e).context(format!(
            "本机回环不可用（127.0.0.1:{port}）：请检查防火墙、安全软件、VPN 或系统代理是否拦截 localhost"
        )),
        Err(_) => Err(anyhow!(
            "本机回环自检超时（127.0.0.1:{port}）：请检查防火墙、安全软件、VPN 或系统代理是否拦截 localhost"
        )),
    }
}

fn http_response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn write_http(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) {
    use tokio::io::AsyncWriteExt;
    let response = http_response(status, content_type, body);
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Read until `\r\n\r\n` (HTTP headers complete) or timeout / EOF.
/// Short first-byte wait drops Chrome idle preconnects; longer window finishes a real request.
async fn read_http_headers(
    stream: &mut tokio::net::TcpStream,
    first_byte_timeout: Duration,
    headers_timeout: Duration,
) -> Result<String> {
    use tokio::io::AsyncReadExt;

    let mut tmp = [0u8; 1024];
    let mut buf: Vec<u8> = Vec::with_capacity(2048);

    match tokio::time::timeout(first_byte_timeout, stream.read(&mut tmp)).await {
        Ok(Ok(0)) => anyhow::bail!("empty connection"),
        Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
        Ok(Err(e)) => return Err(e).context("read first byte"),
        Err(_) => anyhow::bail!("idle preconnect"),
    }

    let deadline = tokio::time::Instant::now() + headers_timeout;
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        if buf.len() > 64 * 1024 {
            anyhow::bail!("http request too large");
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("headers timeout");
        }
        match tokio::time::timeout(deadline - now, stream.read(&mut tmp)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
            Ok(Err(e)) => return Err(e).context("read http headers"),
            Err(_) => anyhow::bail!("headers timeout"),
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn oauth_redirect_response(location: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\n\
         Location: {location}\r\n\
         Cache-Control: no-store, no-cache, must-revalidate\r\n\
         Connection: close\r\n\
         Content-Length: 0\r\n\
         \r\n"
    )
}

/// Handle one accepted connection. Returns `Some(code)` on valid OAuth callback.
async fn handle_loopback_connection(
    mut stream: tokio::net::TcpStream,
    peer: std::net::SocketAddr,
    expected_state: &str,
    first_byte_timeout: Duration,
    headers_timeout: Duration,
) -> Option<String> {
    use tokio::io::AsyncWriteExt;

    let req = match read_http_headers(&mut stream, first_byte_timeout, headers_timeout).await {
        Ok(r) => r,
        Err(e) => {
            log::debug!("platform_auth: drop peer={peer}: {e:#}");
            let _ = stream.shutdown().await;
            return None;
        }
    };
    let first_line = req.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/callback");

    match parse_callback_query(path, expected_state) {
        Ok((code, _state)) => {
            log::info!("platform_auth: accepted oauth callback peer={peer}");
            let location = desktop_oauth_success_redirect_url();
            let response = oauth_redirect_response(&location);
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
            Some(code)
        }
        Err(e) => {
            log::warn!("platform_auth: ignored callback peer={peer}: {e:#}");
            write_http(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                "invalid oauth callback",
            )
            .await;
            None
        }
    }
}

/// Accept until a valid `code`, timeout, or cancel. Connections are handled
/// concurrently so idle browser preconnects cannot block the real callback.
/// Returns `(code, listener)` so the caller can keep serving during token exchange.
pub async fn wait_loopback_on_listener(
    listener: tokio::net::TcpListener,
    expected_state: &str,
    timeout_sec: u64,
    cancel: CancellationToken,
) -> Result<(String, tokio::net::TcpListener)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_sec);
    let expected = expected_state.to_string();
    let (code_tx, mut code_rx) = tokio::sync::mpsc::channel::<String>(1);
    let handlers_cancel = CancellationToken::new();

    let result = loop {
        if cancel.is_cancelled() {
            log::info!("platform_auth: listener closed (cancelled)");
            break Err(anyhow!("platform_login_cancelled"));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            log::info!("platform_auth: listener closed (oauth callback timeout)");
            break Err(anyhow!("oauth callback timeout"));
        }
        let left = deadline - now;
        tokio::select! {
            _ = cancel.cancelled() => {
                log::info!("platform_auth: listener closed (cancelled)");
                break Err(anyhow!("platform_login_cancelled"));
            }
            maybe_code = code_rx.recv() => {
                match maybe_code {
                    Some(code) => break Ok(code),
                    None => break Err(anyhow!("oauth callback channel closed")),
                }
            }
            accept = tokio::time::timeout(left, listener.accept()) => {
                match accept {
                    Err(_) => {
                        log::info!("platform_auth: listener closed (oauth callback timeout)");
                        break Err(anyhow!("oauth callback timeout"));
                    }
                    Ok(Err(e)) => break Err(anyhow!("accept failed: {e}")),
                    Ok(Ok((stream, peer))) => {
                        let tx = code_tx.clone();
                        let expected = expected.clone();
                        let handler_cancel = handlers_cancel.clone();
                        let first_byte_timeout = std::cmp::min(
                            left,
                            Duration::from_millis(LOOPBACK_FIRST_BYTE_TIMEOUT_MS),
                        );
                        let headers_timeout = std::cmp::min(
                            left,
                            Duration::from_secs(LOOPBACK_HEADERS_TIMEOUT_SEC),
                        );
                        tokio::spawn(async move {
                            let outcome = tokio::select! {
                                _ = handler_cancel.cancelled() => None,
                                code = handle_loopback_connection(
                                    stream,
                                    peer,
                                    &expected,
                                    first_byte_timeout,
                                    headers_timeout,
                                ) => code,
                            };
                            if let Some(code) = outcome {
                                let _ = tx.try_send(code);
                            }
                        });
                    }
                }
            }
        }
    };

    handlers_cancel.cancel();
    drop(code_tx);
    while code_rx.try_recv().is_ok() {}

    Ok((result?, listener))
}

/// After code is captured: 302 further hits to the success page until exchange finishes.
async fn serve_oauth_keepalive(listener: tokio::net::TcpListener, cancel: CancellationToken) {
    let response = oauth_redirect_response(&desktop_oauth_success_redirect_url());
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                log::info!("platform_auth: listener closed");
                break;
            }
            accept = listener.accept() => {
                match accept {
                    Ok((mut stream, _peer)) => {
                        use tokio::io::AsyncWriteExt;
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    }
                    Err(e) => {
                        log::warn!("platform_auth: keepalive accept error: {e}");
                        log::info!("platform_auth: listener closed");
                        break;
                    }
                }
            }
        }
    }
}

/// 桌面 OAuth 回调成功后跳控制面的「登录成功」页（带一次性提示用的 query）。
///
/// 控制面根路径看到 `desktop_oauth=success` 会直接渲染一个「可以关闭此页」的
/// 静态页，不再把用户丢到官网首页。
pub fn desktop_oauth_success_redirect_url() -> String {
    let home = format!("{}/", platform_endpoints::api_base().trim_end_matches('/'));
    format!("{home}?{DESKTOP_OAUTH_SUCCESS_QUERY}={DESKTOP_OAUTH_SUCCESS_VALUE}")
}

fn parse_callback_query(path: &str, expected_state: &str) -> Result<(String, String)> {
    let query = path.split('?').nth(1).unwrap_or("");
    let mut code = None;
    let mut state = None;
    for part in query.split('&') {
        let mut kv = part.splitn(2, '=');
        let k = kv.next().unwrap_or("");
        let v = kv.next().unwrap_or("");
        let v = percent_decode(v);
        match k {
            "code" => code = Some(v),
            "state" => state = Some(v),
            _ => {}
        }
    }
    let code = code.ok_or_else(|| anyhow!("missing code in callback"))?;
    let state = state.unwrap_or_default();
    if state != expected_state {
        return Err(anyhow!("oauth state mismatch"));
    }
    Ok((code, state))
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00"),
                16,
            ) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn open_url_in_browser(url: &str) -> Result<()> {
    /// Reap the launcher instead of dropping it: a dropped `Child` is never `wait`ed on, so
    /// every browser open would leave a zombie for the lifetime of the app.
    ///
    /// `spawn` + detached `wait` thread rather than `.status()`: `xdg-open` (and some desktop
    /// `open` shims) may stay alive for the whole browser session, and this is called from the
    /// async OAuth flow — blocking there would stall the login. The thread only sleeps in
    /// `waitpid`; if this process exits first, the child is reparented to init and reaped there.
    fn reap(mut child: std::process::Child) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        // OAuth authorize URLs contain `&` between query params. Passing the URL as an
        // unquoted argument to `cmd /C start` makes cmd treat each `&segment` as a new
        // command (e.g. `redirect_uri=...` fails as "not recognized"). Use rundll32 so
        // the URL is a single CreateProcess argument with no cmd parsing.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = std::process::Command::new("rundll32")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("open browser")?;
        reap(child);
    }
    #[cfg(target_os = "macos")]
    {
        let child = std::process::Command::new("open")
            .arg(url)
            .spawn()
            .context("open browser")?;
        reap(child);
    }
    #[cfg(target_os = "linux")]
    {
        let child = std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .context("open browser")?;
        reap(child);
    }
    Ok(())
}

/// 打开授权页的方式（由桌面壳注入）。
///
/// `pointer-core` 不依赖 tauri，所以「怎么打开授权页」只能注入：
/// - `None`（默认）：[`open_url_in_browser`]，行为与改动前完全一致。
/// - `Some(f)`：桌面端自己建窗口（Windows 7 上用内嵌 WebView2 窗口——系统
///   浏览器只有 IE11，授权页打不开、回调也等不到）。
///
/// 返回 `Err` 表示这次没能把授权页打开，登录流程按失败处理；是否回退到系统
/// 浏览器由注入方决定。
pub type LoginUrlOpener = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

pub async fn run_platform_login_flow(
    auth: Arc<PlatformAuthManager>,
) -> Result<(PlatformSession, PlatformLoginCredentials)> {
    run_platform_login_flow_with_opener(auth, None).await
}

/// 同 [`run_platform_login_flow`]，但授权页的打开方式由调用方注入。
pub async fn run_platform_login_flow_with_opener(
    auth: Arc<PlatformAuthManager>,
    opener: Option<LoginUrlOpener>,
) -> Result<(PlatformSession, PlatformLoginCredentials)> {
    let cancel = auth.replace_login_cancel_token();
    let result = run_platform_login_flow_inner(auth.clone(), cancel, opener).await;
    auth.clear_login_cancel_token();
    result
}

async fn run_platform_login_flow_inner(
    auth: Arc<PlatformAuthManager>,
    cancel: CancellationToken,
    opener: Option<LoginUrlOpener>,
) -> Result<(PlatformSession, PlatformLoginCredentials)> {
    let (verifier, challenge) = PlatformAuthManager::generate_pkce();
    let state = "pointer-app";

    let (listener, port) = bind_loopback_listener().await?;
    probe_loopback(&listener, port).await?;
    let redirect_uri = PlatformAuthManager::redirect_uri_for_port(port);

    let wait_cancel = cancel.clone();
    let callback_task = tokio::spawn(async move {
        wait_loopback_on_listener(listener, state, OAUTH_CALLBACK_TIMEOUT_SEC, wait_cancel).await
    });

    let url = PlatformAuthManager::build_authorize_url_for_port(port, &challenge, state);
    let opened = match &opener {
        Some(open) => open(&url),
        None => open_url_in_browser(&url),
    };
    if let Err(e) = opened {
        cancel.cancel();
        let _ = callback_task.await;
        return Err(e);
    }

    let (code, listener) = callback_task.await.context("oauth callback task join")??;

    let keepalive_cancel = CancellationToken::new();
    let kc = keepalive_cancel.clone();
    let keepalive_task = tokio::spawn(async move {
        serve_oauth_keepalive(listener, kc).await;
    });

    log::info!("platform_auth: exchange start");
    let result = auth
        .exchange_authorization_code(
            &crate::platform_endpoints::oauth_client_id(),
            &code,
            &verifier,
            state,
            &redirect_uri,
        )
        .await;
    match &result {
        Ok(_) => log::info!("platform_auth: exchange done ok"),
        Err(e) => log::warn!("platform_auth: exchange done err={e:#}"),
    }

    keepalive_cancel.cancel();
    if let Err(e) = keepalive_task.await {
        log::warn!("platform_auth: keepalive task join: {e}");
    }

    result
}

/// 管理员判定：**唯一入口**。会话列表可见范围、设置入口可见性、平台设置写入
/// 全部走这里，不要再各自拼规则（那样会出现「能进设置页但看不到别人的会话」）。
///
/// 两个身份各自独立判定，这里是两者之或：
/// - 平台管理员——只认控制面签发的会话票，见 [`is_platform_admin_session`]。
/// - 本地管理员——这台机器上的管理员（桌面壳 / 名单 / 本地运维会话），
///   见 [`is_local_admin_session`]。
///
/// **不包含执行环境档位**：`env::provider::ProviderConfig::is_admin` 只看
/// `[auth] admins` 名单，不要改成调用本函数。平台模式是多租户，管理员身份由
/// 控制面签发，不等于可以在这台机器上绕过沙箱；把票管理员降级成「宿主直跑」
/// 是安全回退。这条边界是刻意的，不是遗漏。
pub fn is_admin_session(
    ticket_is_admin: bool,
    standalone: bool,
    session_user_id: Option<&str>,
) -> bool {
    is_admin_session_with(
        &crate::server_config::admin_accounts(),
        ticket_is_admin,
        standalone,
        session_user_id,
        crate::process_entry::current(),
    )
}

/// [`is_admin_session`] 的纯函数形态：管理员名单与入口形态由调用方给出，
/// 便于矩阵单测。
pub(crate) fn is_admin_session_with(
    admin_accounts: &[String],
    ticket_is_admin: bool,
    standalone: bool,
    session_user_id: Option<&str>,
    entry: ProcessEntry,
) -> bool {
    is_platform_admin_session(ticket_is_admin)
        || is_local_admin_session(admin_accounts, standalone, session_user_id, entry)
}

/// 平台管理员：只认控制面签发的会话票。
///
/// 权限面是平台连接、分享这类**平台级**能力。票里的身份由控制面维护，本机不做
/// 二次推断——名单与桌面壳都不是平台管理员。
pub fn is_platform_admin_session(ticket_is_admin: bool) -> bool {
    ticket_is_admin
}

/// 本地管理员：这台机器上的管理员。
///
/// 三条规则取并集：
/// 1. 桌面壳恒真（[`ProcessEntry::Desktop`]）——装在自己电脑上的客户端，
///    机主就是管理员，不需要额外声明名单。
/// 2. `[auth] admins` 名单命中（[`crate::server_config::is_admin_account`]）——
///    部署方声明的「这台机器的管理员」，两种部署模式都认。平台模式下控制面把
///    `is_platform_admin` 固定为 false（admin 侧 `user_json` 还没接角色表），
///    名单是部署方唯一的声明途径。
/// 3. `standalone` + 本地运维会话（桌面端无 Web 会话 / 本地密码登录）——
///    见 [`is_local_operator_session`]。放行的只是机主，不是所有连上来的人：
///    SSO 会话的 user id 是 `provider:subject`（`server/src/auth_routes.rs` 的
///    `federated_user_id`，且会话票里写死非管理员），他们只是这台机器接入的普通
///    成员，改不了平台级设置与调试开关。standalone 只是没有控制面，不是没有身份。
///
/// 不含会话票：平台管理员身份不等于能改这台机器的特权设置。
pub fn is_local_admin_session(
    admin_accounts: &[String],
    standalone: bool,
    session_user_id: Option<&str>,
    entry: ProcessEntry,
) -> bool {
    entry == ProcessEntry::Desktop
        || session_user_id
            .map(|uid| crate::server_config::admin_account_matches(admin_accounts, uid))
            .unwrap_or(false)
        || (standalone && is_local_operator_session(session_user_id))
}

/// 本地运维会话：没有 Web 会话（桌面客户端），或本地密码登录会话。
///
/// 桌面客户端不经过 `web_request_auth` 的请求作用域，`platform_user_id()` 为空，
/// 机主就是运维者；本地密码登录由 `local_auth` 建会话，user id 固定是
/// [`crate::local_auth::local_user_id`]。其他任何 id（含 SSO 的 `provider:subject`）
/// 都不算。
pub fn is_local_operator_session(session_user_id: Option<&str>) -> bool {
    match session_user_id.map(str::trim) {
        None | Some("") => true,
        Some(id) => id == crate::local_auth::local_user_id(),
    }
}

pub type SharedPlatformAuth = Arc<PlatformAuthManager>;

#[cfg(test)]
mod tests {
    // 这些 `#[tokio::test]` 持有 `test_app_data_dir_lock()`（进程级 std Mutex）跨 await：
    // 锁的作用就是串行化 app-data 目录隔离，缩窄作用域会破坏隔离本身；current_thread
    // runtime 下也没有第二个任务会争用，故显式放行。
    #![allow(clippy::await_holding_lock)]

    use super::*;

    const LISTED_ADMIN: &str = "ops-listed-1";

    /// 未登录是**预期状态**：错误类型可判别、`Display` 保持 401 契约。
    ///
    /// `server::ApiError` 靠 `platform_login_required` 这个字符串把响应映射成 401；
    /// 换成类型化错误后必须继续一致，否则 SPA 会当 500 无限重试。
    #[test]
    fn login_required_is_a_typed_error_with_the_same_message() {
        let err: anyhow::Error = PlatformLoginRequired.into();
        assert_eq!(err.to_string(), "platform_login_required");
        assert!(PlatformLoginRequired::matches(&err));

        // 中间加过 context 也认得出（org 同步链路会 `?` 冒泡好几层）。
        let wrapped = err.context("拉取下发目录失败");
        assert!(PlatformLoginRequired::matches(&wrapped));

        // 真失败不能被当成「未登录」，否则会退化成 10 分钟才重试。
        assert!(!PlatformLoginRequired::matches(&anyhow!("network down")));
        assert!(!PlatformLoginRequired::matches(&anyhow!(
            "拉取下发目录失败：HTTP 500"
        )));
    }

    fn admin_list() -> Vec<String> {
        vec![LISTED_ADMIN.to_string()]
    }

    /// 管理员判定的完整矩阵：`(会话形态) × (票) × (部署模式) × (入口)`。
    ///
    /// 会话形态覆盖：桌面端无 Web 会话、空白 id、本地密码登录、SSO、名单命中、
    /// 普通平台账号。6 × 票 2 × 部署模式 2 × 入口 2 = 48 组，每组同时校验两个
    /// 布尔：平台管理员只跟票走，本地管理员看入口 / 名单 / standalone 运维会话。
    #[test]
    fn admin_session_matrix_covers_every_viewer_shape() {
        let list = admin_list();
        let cases: Vec<(&str, Option<&str>, bool, bool)> = vec![
            // (形态, 会话 id, standalone 下是本地管理员?, platform 下是本地管理员?)
            ("桌面端无 Web 会话", None, true, false),
            ("空白会话 id", Some("   "), true, false),
            ("本地密码登录", Some(crate::local_auth::local_user_id()), true, false),
            ("SSO 会话", Some("dingtalk:union-1"), false, false),
            ("名单命中", Some(LISTED_ADMIN), true, true),
            ("普通平台账号", Some("u-1001"), false, false),
        ];
        let mut checked = 0;
        for entry in [ProcessEntry::Desktop, ProcessEntry::Server] {
            for standalone in [true, false] {
                for ticket in [true, false] {
                    for (shape, uid, local_standalone, local_platform) in &cases {
                        // 桌面壳恒为本地管理员；服务端壳按部署模式给出答案。
                        let expected_local = entry == ProcessEntry::Desktop
                            || if standalone {
                                *local_standalone
                            } else {
                                *local_platform
                            };
                        let expected_platform = ticket;
                        let ctx = format!(
                            "shape={shape} ticket={ticket} standalone={standalone} entry={entry:?} uid={uid:?}"
                        );
                        assert_eq!(
                            is_platform_admin_session(ticket),
                            expected_platform,
                            "平台管理员: {ctx}"
                        );
                        assert_eq!(
                            is_local_admin_session(&list, standalone, *uid, entry),
                            expected_local,
                            "本地管理员: {ctx}"
                        );
                        assert_eq!(
                            is_admin_session_with(&list, ticket, standalone, *uid, entry),
                            expected_local || expected_platform,
                            "管理员（两者之或）: {ctx}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 48, "矩阵必须覆盖 6 形态 × 票 2 × 部署模式 2 × 入口 2");
    }

    /// 桌面壳恒为本地管理员：票 false、名单空、SSO 会话也一样。
    ///
    /// 同一会话在服务端壳上仍不是管理员——服务端 / Web 的判定不变。
    #[test]
    fn desktop_shell_is_local_admin_even_for_sso_users() {
        let empty: Vec<String> = Vec::new();
        let sso = Some("dingtalk:union-1");
        assert!(is_local_admin_session(
            &empty,
            false,
            sso,
            ProcessEntry::Desktop
        ));
        assert!(!is_local_admin_session(
            &empty,
            false,
            sso,
            ProcessEntry::Server
        ));
        assert!(!is_platform_admin_session(false));
    }

    /// 名单命中在两种部署模式都算本地管理员——平台模式没有别的声明途径。
    #[test]
    fn listed_admin_is_local_admin_in_both_deployment_modes() {
        let list = admin_list();
        assert!(is_local_admin_session(
            &list,
            false,
            Some(LISTED_ADMIN),
            ProcessEntry::Server
        ));
        assert!(is_local_admin_session(
            &list,
            true,
            Some(LISTED_ADMIN),
            ProcessEntry::Server
        ));
        // 名单是精确匹配：前缀 / 大小写都不算。
        assert!(!is_local_admin_session(
            &list,
            false,
            Some("ops-listed"),
            ProcessEntry::Server
        ));
        assert!(!is_local_admin_session(
            &list,
            false,
            Some("OPS-LISTED-1"),
            ProcessEntry::Server
        ));
        assert!(!is_local_admin_session(
            &list,
            false,
            None,
            ProcessEntry::Server
        ));
    }

    /// 回归：standalone + SSO 用户 → 不是管理员（上一轮刚修的结论不能回退）。
    #[test]
    fn platform_admin_session_keeps_sso_users_out_of_standalone_admin() {
        let list = admin_list();
        assert!(!is_local_admin_session(
            &list,
            true,
            Some("dingtalk:union-1"),
            ProcessEntry::Server
        ));
        assert!(!is_local_admin_session(
            &list,
            true,
            Some("u-1001"),
            ProcessEntry::Server
        ));
        assert!(is_local_admin_session(
            &list,
            true,
            Some(crate::local_auth::local_user_id()),
            ProcessEntry::Server
        ));
        // 桌面客户端没有 Web 会话，机主就是本地运维者。
        assert!(is_local_admin_session(
            &list,
            true,
            None,
            ProcessEntry::Server
        ));
        assert!(is_local_admin_session(
            &list,
            true,
            Some("   "),
            ProcessEntry::Server
        ));
    }

    /// 服务端壳的本地管理员：只看名单与 standalone 运维会话，不看票。
    #[test]
    fn server_shell_local_admin_reads_list_and_operator_only() {
        let list = admin_list();
        assert!(!is_local_admin_session(
            &list,
            false,
            Some(crate::local_auth::local_user_id()),
            ProcessEntry::Server
        ));
        assert!(!is_local_admin_session(
            &list,
            false,
            None,
            ProcessEntry::Server
        ));
        assert!(is_local_admin_session(
            &list,
            true,
            Some(crate::local_auth::local_user_id()),
            ProcessEntry::Server
        ));
        assert!(is_local_admin_session(
            &list,
            false,
            Some(LISTED_ADMIN),
            ProcessEntry::Server
        ));
    }

    /// 票管理员只买到平台面：服务端壳上他不是本地管理员。
    #[test]
    fn ticket_admin_is_platform_surface_only() {
        let list = admin_list();
        assert!(is_platform_admin_session(true));
        assert!(!is_platform_admin_session(false));
        assert!(!is_local_admin_session(
            &list,
            false,
            Some("u-1001"),
            ProcessEntry::Server
        ));
        assert!(!is_local_admin_session(
            &list,
            true,
            Some("u-1001"),
            ProcessEntry::Server
        ));
        // 两个布尔可以同时为真：桌面壳上的票管理员。
        assert!(is_local_admin_session(
            &list,
            true,
            Some("u-1001"),
            ProcessEntry::Desktop
        ));
    }

    #[test]
    fn local_operator_session_matches_only_the_local_user_id() {
        assert!(is_local_operator_session(None));
        assert!(is_local_operator_session(Some("")));
        assert!(is_local_operator_session(Some(
            crate::local_auth::local_user_id()
        )));
        assert!(!is_local_operator_session(Some("oidc:alice@example.com")));
    }

    #[test]
    fn refresh_auth_failure_uses_http_status_not_proxy_noise() {
        let auth = PlatformAuthManager::new();
        let auth_fail = anyhow!(
            "token exchange failed http_status=401 (401 Unauthorized): invalid_refresh_token"
        );
        let legacy_auth = anyhow!("token exchange failed (403 Forbidden): denied");
        let proxy_noise = anyhow!("upstream gateway 401 while connecting to CDN");
        let network = anyhow!("token request failed: error sending request for url");
        let gateway = anyhow!("token exchange failed http_status=502 (502 Bad Gateway): oops");
        let bad_request = anyhow!("token exchange failed http_status=400 (400 Bad Request): bad");
        assert!(!auth.is_refresh_transient_failure(&auth_fail));
        assert!(!auth.is_refresh_transient_failure(&legacy_auth));
        assert!(auth.is_refresh_transient_failure(&proxy_noise));
        assert!(auth.is_refresh_transient_failure(&network));
        assert!(auth.is_refresh_transient_failure(&gateway));
        assert!(!auth.is_refresh_transient_failure(&bad_request));
        assert_eq!(
            PlatformAuthManager::parse_http_status_from_error(&auth_fail),
            Some(401)
        );
        assert_eq!(
            PlatformAuthManager::parse_http_status_from_error(&gateway),
            Some(502)
        );
    }

    #[test]
    fn refresh_transient_retry_uses_backoff_schedule() {
        assert_eq!(REFRESH_TRANSIENT_MAX_ATTEMPTS, 4);
        assert_eq!(REFRESH_TRANSIENT_RETRY_COUNT, 3);
        assert_eq!(
            PlatformAuthManager::refresh_transient_retry_delay(1).as_millis(),
            800
        );
        assert_eq!(
            PlatformAuthManager::refresh_transient_retry_delay(2).as_millis(),
            2000
        );
        assert_eq!(
            PlatformAuthManager::refresh_transient_retry_delay(3).as_millis(),
            4000
        );
    }

    /// Regression: with a stale session from a previous binding and no control plane,
    /// the refresh used to build a request against a relative URL and burn all four
    /// transient retries (800ms + 2000ms + 4000ms of backoff, plus the warn log) on
    /// every caller — startup, the background flush, the Tauri command and the chat gate.
    #[tokio::test]
    async fn refresh_if_needed_is_a_noop_without_a_control_plane() {
        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = std::env::temp_dir().join("pointer-refresh-gate-test");
        let _ = std::fs::create_dir_all(&tmp);
        crate::storage::set_test_app_data_dir(tmp);

        let auth = PlatformAuthManager::new();
        let stale: PlatformSession = serde_json::from_value(serde_json::json!({
            "access_token": "expired",
            "refresh_token": "stale",
            "expires_at": 0,
            "agent_id": "",
            "user": { "id": "u" }
        }))
        .expect("stale session fixture");
        auth.set_session(stale);

        // This test asserts the unbound path; skip when the build is bound —
        // domains injected at build time, or POINTER_* set in the environment.
        if crate::platform_endpoints::control_plane_bound() {
            return;
        }
        let out = auth.refresh_if_needed().await;
        assert!(
            matches!(out, Ok(None)),
            "unbound refresh must be a silent no-op, got {out:?}"
        );
    }

    fn balance_fixture(balance_yuan: &str, exhausted: bool) -> PartnerBalanceResponse {
        PartnerBalanceResponse {
            balance_yuan: balance_yuan.to_string(),
            token_quota_exhausted: exhausted,
            message: None,
            model_catalog_hash: Some("catalog-hash-1".to_string()),
        }
    }

    fn session_fixture() -> PlatformSession {
        PlatformSession {
            access_token: "test-access-token".to_string(),
            refresh_token: String::new(),
            expires_at: Utc::now().timestamp() + 3600,
            agent_id: String::new(),
            user: PlatformUserSummary {
                id: "test-user".to_string(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        }
    }

    #[test]
    fn balance_gate_cache_misses_until_a_report_or_live_check_fills_it() {
        let auth = PlatformAuthManager::new();
        assert!(auth.cached_balance_if_usable().is_none());
    }

    #[test]
    fn balance_gate_cache_serves_fresh_snapshot() {
        let auth = PlatformAuthManager::new();
        auth.apply_balance_snapshot(balance_fixture("12.000", false));
        let (payload, age) = auth
            .cached_balance_if_usable()
            .expect("fresh snapshot is served from memory");
        assert_eq!(payload.balance_yuan, "12.000");
        assert!(age < BALANCE_CACHE_TTL);
    }

    /// Exhausted snapshots must never satisfy the gate: the composer blocks sends
    /// while the session is flagged exhausted, so a cached "0" would keep a user
    /// who just topped up locked out for the whole TTL.
    #[test]
    fn balance_gate_cache_never_serves_exhausted_snapshot() {
        let auth = PlatformAuthManager::new();
        auth.set_partner_session(session_fixture());
        auth.apply_balance_snapshot(balance_fixture("0.000", true));
        assert!(auth.cached_balance_if_usable().is_none());
        assert!(
            auth.token_quota_exhausted(),
            "session flag still mirrors the server"
        );
    }

    #[test]
    fn balance_gate_cache_expires_after_ttl() {
        let auth = PlatformAuthManager::new();
        auth.apply_balance_snapshot(balance_fixture("12.000", false));
        {
            let mut guard = auth.balance_cache.write();
            let entry = guard.as_mut().expect("snapshot stored");
            entry.observed_at = Instant::now() - (BALANCE_CACHE_TTL + Duration::from_secs(1));
        }
        assert!(auth.cached_balance_if_usable().is_none());
    }

    #[test]
    fn balance_gate_cache_is_dropped_when_the_session_is_replaced() {
        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = std::env::temp_dir().join("pointer-balance-cache-test");
        let _ = std::fs::create_dir_all(&tmp);
        crate::storage::set_test_app_data_dir(tmp);

        let auth = PlatformAuthManager::new();
        auth.apply_balance_snapshot(balance_fixture("12.000", false));
        assert!(auth.cached_balance_if_usable().is_some());

        auth.clear_session_inner();
        assert!(
            auth.cached_balance_if_usable().is_none(),
            "a replaced session must not inherit the previous account's balance"
        );
    }

    /// Gate level: a fresh cache returns before `fetch_partner_balance`, which is
    /// the only place the live `GET /auth/partner/balance` happens.
    #[tokio::test]
    async fn balance_gate_serves_fresh_cache_without_a_live_request() {
        if crate::deployment_mode::is_standalone() {
            return; // standalone builds skip the gate by design
        }
        let auth = PlatformAuthManager::new();
        auth.set_partner_session(session_fixture());
        auth.apply_balance_snapshot(balance_fixture("9.000", false));

        let out = auth
            .ensure_llm_allowed_with_balance()
            .await
            .expect("cached gate allows the turn");
        let payload = out.expect("cached payload");
        assert_eq!(payload.balance_yuan, "9.000");
        assert_eq!(
            payload.model_catalog_hash.as_deref(),
            Some("catalog-hash-1"),
            "缓存命中也保留快照里的目录哈希，聊天侧才能发现平台目录变化"
        );
    }

    #[test]
    fn report_body_without_balance_keeps_the_cached_snapshot() {
        let legacy: PartnerTokenUsageReportResponse = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000001","received":true}"#,
        )
        .expect("legacy body parses");
        assert!(
            PlatformAuthManager::balance_snapshot_from_report_body(legacy).is_none(),
            "a body without balance_yuan must not overwrite the cache"
        );

        let current: PartnerTokenUsageReportResponse = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000002","received":true,"balance_yuan":"3.500","token_quota_exhausted":false}"#,
        )
        .expect("piggybacked body parses");
        let snapshot = PlatformAuthManager::balance_snapshot_from_report_body(current)
            .expect("balance snapshot");
        assert_eq!(snapshot.balance_yuan, "3.500");
        assert!(!snapshot.token_quota_exhausted);

        let with_hash: PartnerTokenUsageReportResponse = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000003","received":true,"balance_yuan":"3.500","model_catalog_hash":"hash-9"}"#,
        )
        .expect("report body with hash parses");
        let snapshot = PlatformAuthManager::balance_snapshot_from_report_body(with_hash)
            .expect("balance snapshot");
        assert_eq!(snapshot.model_catalog_hash.as_deref(), Some("hash-9"));
    }

    /// 凭证响应必须保留服务端下发的 `modelCatalogHash`：以前这里硬编码 `None`，
    /// 缓存文件就退回本地 64 位哈希，服务端 16 位哈希永远比不上 → 哈希刷新永远失效。
    #[test]
    fn llm_credentials_response_keeps_model_catalog_hash() {
        let parsed: PartnerLlmCredentialResponse = serde_json::from_str(
            r#"{"ok":true,"modelCatalog":{"qwen":["m1"]},"modelCatalogHash":"creds-hash"}"#,
        )
        .expect("parse");
        let creds = PlatformAuthManager::credentials_from_partner_response(parsed)
            .expect("credentials");
        assert_eq!(creds.model_catalog_hash.as_deref(), Some("creds-hash"));

        // 旧服务端不带 hash：保持 None（兼容旧响应）
        let legacy: PartnerLlmCredentialResponse =
            serde_json::from_str(r#"{"ok":true,"modelCatalog":{"qwen":["m1"]}}"#).expect("parse");
        let creds = PlatformAuthManager::credentials_from_partner_response(legacy)
            .expect("credentials");
        assert_eq!(creds.model_catalog_hash, None);
    }

    /// 哈希一路不丢：token 响应 → 凭证响应 → 刷新时以凭证响应自带的哈希为准 →
    /// 落盘后同一哈希不再重复拉凭证。
    #[tokio::test]
    async fn model_catalog_hash_survives_token_credentials_and_refresh() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                crate::storage::clear_test_app_data_dir();
            }
        }
        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().expect("tempdir");
        crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
        let _cleanup = Cleanup;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "a",
                "refresh_token": "r",
                "expires_in": 3600,
                "agent_id": "",
                "user": { "id": "u" },
                "modelCatalogHash": "tok-hash"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/llm-credentials"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "platformProviders": [{
                    "id": "qwen",
                    "name": "qwen",
                    "baseUrl": "https://example.invalid/v1",
                    "models": [{ "name": "m1" }]
                }],
                "modelCatalog": { "qwen": ["m1"] },
                "modelCatalogHash": "creds-hash"
            })))
            .mount(&server)
            .await;

        let auth = PlatformAuthManager::new();
        auth.set_request_base_for_test(server.uri());
        auth.set_partner_session(session_fixture());

        let (_session, creds) = auth
            .post_token(serde_json::json!({ "grant_type": "refresh_token" }))
            .await
            .expect("token exchange");
        assert_eq!(
            creds.model_catalog_hash.as_deref(),
            Some("tok-hash"),
            "token 响应里的哈希不能丢"
        );

        let creds = auth
            .fetch_llm_credentials()
            .await
            .expect("fetch")
            .expect("credentials");
        assert_eq!(
            creds.model_catalog_hash.as_deref(),
            Some("creds-hash"),
            "llm-credentials 响应里的哈希不能丢"
        );

        let refreshed = auth
            .refresh_llm_credentials_if_model_catalog_changed(Some("balance-hash"))
            .await
            .expect("refresh")
            .expect("credentials");
        assert_eq!(
            refreshed.model_catalog_hash.as_deref(),
            Some("creds-hash"),
            "凭证响应自带的哈希比余额快照的新，不能被余额哈希覆盖"
        );

        crate::storage::save_platform_model_catalog_cache_full(
            &refreshed.model_catalog,
            &refreshed.platform_providers,
            &refreshed.tier_defaults,
            refreshed.model_catalog_hash.as_deref(),
        )
        .expect("save cache");
        assert_eq!(
            crate::storage::platform_model_catalog_cache_hash()
                .expect("hash")
                .as_deref(),
            Some("creds-hash")
        );
        assert!(
            auth.refresh_llm_credentials_if_model_catalog_changed(Some("creds-hash"))
                .await
                .expect("check")
                .is_none(),
            "哈希一致时不应重复拉凭证"
        );
    }

    #[test]
    fn partner_balance_accepts_missing_or_present_model_catalog_hash() {
        let old: PartnerBalanceResponse = serde_json::from_str(
            r#"{"balance_yuan":"1.000","token_quota_exhausted":false,"message":null}"#,
        )
        .expect("old response remains compatible");
        assert_eq!(old.model_catalog_hash, None);

        let current: PartnerBalanceResponse = serde_json::from_str(
            r#"{"balance_yuan":"1.000","token_quota_exhausted":false,"modelCatalogHash":"abc"}"#,
        )
        .expect("new response parses");
        assert_eq!(current.model_catalog_hash.as_deref(), Some("abc"));
    }

    #[test]
    fn build_authorize_url_for_redirect_includes_pkce_and_encoded_redirect() {
        let url = PlatformAuthManager::build_authorize_url_for_redirect(
            "https://pointer.example.com/api/auth/callback/platform",
            "challenge_abc",
            "pointer-app",
        );
        assert!(url.starts_with(&format!(
            "{}/oauth/authorize?",
            PlatformAuthManager::api_base()
        )));
        assert!(url.contains("client_id=pointer-desktop"));
        // 服务端走自己的 client_id，桌面端默认值不受影响
        let server_url = PlatformAuthManager::build_authorize_url_for_redirect_as(
            "pointer-server",
            "https://pointer-server-01.example.com/api/auth/oauth/callback",
            "challenge",
            "state",
        );
        assert!(server_url.contains("client_id=pointer-server"));
        assert!(url.contains("code_challenge=challenge_abc"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=pointer-app"));
        assert!(url.contains(
            "redirect_uri=https%3A%2F%2Fpointer.example.com%2Fapi%2Fauth%2Fcallback%2Fplatform"
        ));
        assert!(
            url.contains('&'),
            "authorize URL must keep query separators"
        );
    }

    #[test]
    fn build_authorize_url_includes_pkce_and_encoded_redirect() {
        let url = PlatformAuthManager::build_authorize_url_for_port(
            19427,
            "challenge_abc",
            "pointer-app",
        );
        assert!(url.starts_with(&format!(
            "{}/oauth/authorize?",
            PlatformAuthManager::api_base()
        )));
        assert!(url.contains("client_id=pointer-desktop"));
        assert!(url.contains("code_challenge=challenge_abc"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=pointer-app"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A19427%2Fcallback"));
        assert!(
            url.contains('&'),
            "authorize URL must keep query separators"
        );
    }

    #[test]
    fn redirect_uri_for_port_matches_loopback_callback() {
        assert_eq!(
            PlatformAuthManager::redirect_uri_for_port(19428),
            "http://127.0.0.1:19428/callback"
        );
    }

    #[test]
    fn desktop_oauth_success_redirect_includes_query_flag() {
        let url = super::desktop_oauth_success_redirect_url();
        // The host comes from the bound control plane; an unbound build gets a
        // relative URL, which is why login is only offered when bound.
        let web_base = crate::platform_endpoints::api_base();
        assert!(url.starts_with(&format!("{web_base}/")));
        assert!(url.contains("desktop_oauth=success"));
    }

    #[test]
    fn parse_callback_query_accepts_valid_code() {
        let (code, state) =
            parse_callback_query("/callback?code=abc%201&state=pointer-app", "pointer-app")
                .expect("valid callback");
        assert_eq!(code, "abc 1");
        assert_eq!(state, "pointer-app");
    }

    #[test]
    fn parse_callback_query_rejects_missing_code_or_bad_state() {
        assert!(parse_callback_query("/callback?state=pointer-app", "pointer-app").is_err());
        assert!(parse_callback_query("/callback?code=x&state=other", "pointer-app").is_err());
    }

    #[tokio::test]
    async fn probe_loopback_succeeds_after_bind() {
        let (listener, port) = bind_loopback_listener().await.expect("bind");
        probe_loopback(&listener, port).await.expect("probe");
    }

    #[tokio::test]
    async fn wait_loopback_ignores_invalid_then_accepts_code() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral");
        let port = listener.local_addr().expect("addr").port();
        let cancel = CancellationToken::new();
        let wait = tokio::spawn({
            let cancel = cancel.clone();
            async move { wait_loopback_on_listener(listener, "pointer-app", 15, cancel).await }
        });

        // Invalid first hit must not steal the accept slot permanently.
        {
            let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
                .await
                .expect("connect invalid");
            stream
                .write_all(b"GET /callback?foo=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .expect("write invalid");
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf).await;
        }

        let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("connect valid");
        stream
            .write_all(
                b"GET /callback?code=test-code&state=pointer-app HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .expect("write valid");
        let mut buf = vec![0u8; 1024];
        let n = stream.read(&mut buf).await.expect("read 302");
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.contains("302"), "expected 302, got {resp}");
        assert!(resp.contains("desktop_oauth=success"));

        let (code, listener) = wait.await.expect("join").expect("wait ok");
        assert_eq!(code, "test-code");

        let keepalive_cancel = CancellationToken::new();
        let kc = keepalive_cancel.clone();
        let keepalive = tokio::spawn(async move {
            serve_oauth_keepalive(listener, kc).await;
        });

        let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("keepalive connect");
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .expect("keepalive write");
        let n = stream.read(&mut buf).await.expect("keepalive read");
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.contains("302"), "expected keepalive 302, got {resp}");
        assert!(resp.contains("desktop_oauth=success"));

        keepalive_cancel.cancel();
        keepalive.await.expect("keepalive join");
    }

    #[tokio::test]
    async fn wait_loopback_cancelled_before_code() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral");
        let cancel = CancellationToken::new();
        let wait = tokio::spawn({
            let cancel = cancel.clone();
            async move { wait_loopback_on_listener(listener, "pointer-app", 30, cancel).await }
        });
        cancel.cancel();
        let err = wait.await.expect("join").expect_err("should cancel");
        assert!(
            err.to_string().contains("platform_login_cancelled"),
            "got {err:#}"
        );
    }

    /// Browser often TCP-preconnects before sending GET. Closing that socket early
    /// drops the later callback; we must keep reading and still accept other conns.
    #[tokio::test]
    async fn wait_loopback_preconnect_then_get_on_same_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral");
        let port = listener.local_addr().expect("addr").port();
        let cancel = CancellationToken::new();
        let wait = tokio::spawn({
            let cancel = cancel.clone();
            async move { wait_loopback_on_listener(listener, "pointer-app", 15, cancel).await }
        });

        let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("preconnect");
        // Hold the connection idle briefly (simulates browser preconnect).
        tokio::time::sleep(Duration::from_millis(200)).await;
        stream
            .write_all(
                b"GET /callback?code=late-code&state=pointer-app HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .expect("delayed GET");
        let mut buf = vec![0u8; 1024];
        let n = stream.read(&mut buf).await.expect("read 302");
        assert!(
            String::from_utf8_lossy(&buf[..n]).contains("302"),
            "expected 302"
        );

        let (code, _listener) = wait.await.expect("join").expect("wait ok");
        assert_eq!(code, "late-code");
    }

    #[tokio::test]
    async fn wait_loopback_preconnect_does_not_block_other_callback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral");
        let port = listener.local_addr().expect("addr").port();
        let cancel = CancellationToken::new();
        let wait = tokio::spawn({
            let cancel = cancel.clone();
            async move { wait_loopback_on_listener(listener, "pointer-app", 15, cancel).await }
        });

        let _preconnect = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("preconnect idle");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("real callback");
        stream
            .write_all(
                b"GET /callback?code=other-conn&state=pointer-app HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .expect("write");
        let mut buf = vec![0u8; 1024];
        let n = stream.read(&mut buf).await.expect("read");
        assert!(String::from_utf8_lossy(&buf[..n]).contains("302"));

        let (code, _) = wait.await.expect("join").expect("wait ok");
        assert_eq!(code, "other-conn");
    }

    #[tokio::test]
    async fn bind_loopback_rotates_port_across_calls() {
        // Reset so this test is deterministic regardless of prior tests.
        LAST_LOOPBACK_PORT.store(0, Ordering::SeqCst);
        let (l1, p1) = bind_loopback_listener().await.expect("bind1");
        let (l2, p2) = bind_loopback_listener().await.expect("bind2");
        assert_ne!(
            p1, p2,
            "second bind should rotate away from first port to avoid browser keep-alive reuse"
        );
        drop(l1);
        drop(l2);
        LAST_LOOPBACK_PORT.store(0, Ordering::SeqCst);
    }

    // ---- 401 → refresh → retry / proactive renewal ------------------------
    //
    // Platform access tokens live ~1h. The platform answers 401 once they lapse,
    // and the old code cleared the local session right there — a user who merely
    // kept a browser tab open got logged out. These tests pin the desktop-client
    // contract instead: refresh first, retry once, and only clear when the
    // refresh token is dead too.

    /// Manager wired to a fake platform instead of the deployment's API base.
    fn manager_against(server: &wiremock::MockServer) -> PlatformAuthManager {
        let auth = PlatformAuthManager::new();
        *auth.api_base_override.write() = Some(server.uri());
        auth
    }

    fn session_fixture_with(
        access_token: &str,
        refresh_token: &str,
        expires_in_secs: i64,
    ) -> PlatformSession {
        PlatformSession {
            access_token: access_token.to_string(),
            refresh_token: refresh_token.to_string(),
            expires_at: Utc::now().timestamp() + expires_in_secs,
            agent_id: "agent-1".to_string(),
            user: PlatformUserSummary {
                id: "test-user".to_string(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        }
    }

    fn token_response(access_token: &str) -> serde_json::Value {
        serde_json::json!({
            "access_token": access_token,
            "refresh_token": "refresh-token-2",
            "expires_in": 3600,
            "agent_id": "agent-1",
            "user": { "id": "test-user" }
        })
    }

    /// A `401` must renew the token and retry the same request once, not log out.
    #[tokio::test]
    async fn unauthorized_request_refreshes_once_and_retries_with_the_new_token() {
        use std::sync::atomic::AtomicUsize;
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = std::env::temp_dir().join("pointer-401-retry-test");
        let _ = std::fs::create_dir_all(&tmp);
        crate::storage::set_test_app_data_dir(tmp);

        let server = MockServer::start().await;
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        // The stale token is rejected; the refreshed one is accepted.
        Mock::given(method("GET"))
            .and(path("/auth/partner/llm-credentials"))
            .and(header("authorization", "Bearer stale-token"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/llm-credentials"))
            .and(header("authorization", "Bearer fresh-token"))
            .respond_with(move |_: &wiremock::Request| {
                counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "ok": true,
                    "api_key": "sk-after-refresh"
                }))
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_response("fresh-token")))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_session(session_fixture_with("stale-token", "refresh-token-1", 3600));

        let creds = auth
            .fetch_llm_credentials()
            .await
            .expect("a 401 must be recovered, not surfaced to the caller")
            .expect("credentials fetched with the refreshed token");

        assert_eq!(creds.api_key.as_deref(), Some("sk-after-refresh"));
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "retried exactly once");
        assert!(auth.session_view().logged_in, "the session must survive a 401");
        assert_eq!(auth.access_token().as_deref(), Some("fresh-token"));

        let requests = server.received_requests().await.unwrap_or_default();
        let token_calls = requests
            .iter()
            .filter(|r| r.url.path() == "/auth/app/token")
            .count();
        let credential_calls = requests
            .iter()
            .filter(|r| r.url.path() == "/auth/partner/llm-credentials")
            .count();
        assert_eq!(token_calls, 1, "one refresh per rejected request");
        assert_eq!(credential_calls, 2, "original attempt + one retry");
    }

    /// Only a dead refresh token clears the session — the old behaviour fired on
    /// every 401, including ones a refresh could have recovered.
    #[tokio::test]
    async fn unauthorized_request_with_a_dead_refresh_token_clears_the_session() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = std::env::temp_dir().join("pointer-401-dead-refresh-test");
        let _ = std::fs::create_dir_all(&tmp);
        crate::storage::set_test_app_data_dir(tmp);

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/llm-credentials"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": "invalid_grant",
                "error_description": "invalid_refresh_token"
            })))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_session(session_fixture_with("stale-token", "dead-refresh", 3600));

        let err = auth
            .fetch_llm_credentials()
            .await
            .expect_err("an unrecoverable 401 must fail");
        assert!(
            err.to_string().contains("platform_token_expired"),
            "error contract callers match on: {err:#}"
        );
        assert!(!auth.session_view().logged_in);
        assert!(auth.access_token().is_none());
    }

    /// Steady state costs nothing: while the token has headroom neither the
    /// entry-point renewal nor `refresh_if_needed` may call the platform.
    #[tokio::test]
    async fn renewal_does_not_touch_the_network_while_the_token_has_headroom() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_response("unused")))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_partner_session(session_fixture_with("fresh-token", "refresh-token-1", 3600));

        assert!(auth.refresh_if_needed().await.expect("fresh session").is_some());
        assert!(auth.refresh_if_due().await.expect("not due").is_none());
        assert!(
            server.received_requests().await.unwrap_or_default().is_empty(),
            "a token with headroom must not trigger any platform call"
        );
    }

    /// Background keeper: renew only sessions inside the 5-minute window, skip
    /// local sessions, and never invent a session for a logged-out browser.
    #[tokio::test]
    async fn keeper_refreshes_only_sessions_inside_the_expiry_window() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _dir = crate::storage::test_app_data_dir_lock();
        let tmp = std::env::temp_dir().join("pointer-session-keeper-test");
        let _ = std::fs::create_dir_all(&tmp);
        crate::storage::set_test_app_data_dir(tmp);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_response("fresh-token")))
            .mount(&server)
            .await;

        let due = Arc::new(manager_against(&server));
        due.set_session(session_fixture_with("stale-token", "refresh-token-1", 120));
        let headroom = Arc::new(manager_against(&server));
        headroom.set_session(session_fixture_with("headroom-token", "refresh-token-2", 3600));
        let logged_out = Arc::new(manager_against(&server));
        let local_due = Arc::new(manager_against(&server));
        let mut local_session = session_fixture_with("local-token", "local-refresh", 120);
        local_session.user.id = "local-user".to_string();
        local_due.set_partner_session(local_session);

        let refreshed = refresh_due_sessions(vec![
            SessionRefreshTarget {
                session_id: "due".to_string(),
                auth: due.clone(),
                local_session: false,
            },
            SessionRefreshTarget {
                session_id: "headroom".to_string(),
                auth: headroom.clone(),
                local_session: false,
            },
            SessionRefreshTarget {
                session_id: "logged-out".to_string(),
                auth: logged_out.clone(),
                local_session: false,
            },
            SessionRefreshTarget {
                session_id: "local".to_string(),
                auth: local_due.clone(),
                local_session: true,
            },
        ])
        .await;

        assert_eq!(refreshed.len(), 1, "only the due platform session refreshes");
        assert_eq!(refreshed[0].0, "due");
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            1
        );
        assert_eq!(due.access_token().as_deref(), Some("fresh-token"));
        assert_eq!(
            headroom.access_token().as_deref(),
            Some("headroom-token"),
            "a token with headroom is left alone"
        );
        assert_eq!(
            local_due.platform_user_id().as_deref(),
            Some("local-user"),
            "local sessions never talk to the control plane"
        );
        assert!(logged_out.access_token().is_none());
    }

    /// A failed proactive renewal keeps the session — a network blip or a control
    /// plane outage must not log anyone out — and backs off for a minute.
    #[tokio::test]
    async fn a_failed_proactive_refresh_keeps_the_session_and_backs_off() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": "invalid_grant"
            })))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_partner_session(session_fixture_with("stale-token", "dead-refresh", 120));

        assert!(auth.refresh_if_due().await.is_err());
        assert!(
            auth.platform_user_id().is_some(),
            "proactive failure must leave cleanup to the 401 retry path"
        );
        assert!(auth.proactive_backoff_until.read().is_some());

        // Inside the backoff window the entry point stays silent.
        assert!(auth.refresh_if_due().await.expect("backoff").is_none());
        assert_eq!(
            server.received_requests().await.unwrap_or_default().len(),
            1,
            "backoff must not retry on every request"
        );
    }

    /// 桌面端刚启动、内存会话尚未加载时，`auth.dat` 里的 refresh token 也算有会话。
    #[test]
    fn has_session_reads_auth_dat_when_memory_is_empty() {
        let _guard = crate::test_support::isolate_app_data_dir();
        let auth = PlatformAuthManager::new();
        assert!(!auth.has_session(), "全新目录：既无内存会话也无 auth.dat");
        assert!(auth.platform_user_id().is_none());

        crate::storage::save_platform_refresh_token("rt-from-disk").unwrap();
        assert!(
            auth.platform_user_id().is_none(),
            "前提：auth.dat 不会自动加载进内存"
        );
        assert!(auth.has_session(), "auth.dat 有 refresh token 即算有会话");

        auth.clear_session();
        assert!(!auth.has_session(), "登出清掉 auth.dat 后应无会话");

        crate::storage::save_platform_refresh_token("   ").unwrap();
        assert!(!auth.has_session(), "空白 refresh token 不算会话");
        let _ = crate::storage::clear_platform_refresh_token();
    }

    /// 内存会话存在即有会话；清会话后无会话（与 auth.dat 无关）。
    #[test]
    fn has_session_tracks_memory_session_lifecycle() {
        let _guard = crate::test_support::isolate_app_data_dir();
        let auth = PlatformAuthManager::new();
        auth.set_partner_session(session_fixture());
        assert!(auth.has_session(), "内存会话存在即有会话");
        auth.clear_session();
        assert!(!auth.has_session(), "清会话后无会话");
    }
}
