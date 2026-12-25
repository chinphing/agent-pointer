//! OAuth 2.0 设备授权（RFC 8628）：给 `pointer-admin-connector` 这类没有浏览器回跳的连接器用。
//!
//! 流程：
//! 1. 连接器 `POST /oauth/device/code` 拿到 `device_code` + `user_code`；
//! 2. 用户在浏览器打开 `verification_uri_complete`（`/oauth/device?user_code=…`），
//!    登录控制面后点「允许 / 拒绝」；
//! 3. 连接器轮询 `POST /oauth/device/token`，批准后拿到 access / refresh token。
//!
//! 设备码落库（多实例共享），库里只存 `sha256(device_code)`；`user_code` 可读。
//! 一次性由原子 `UPDATE … WHERE status = 'approved'` 保证——并发轮询同一个
//! `device_code` 时只有一个请求能换到 token。

use anyhow::Result;
use axum::extract::{Form, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Any, Row};

use crate::db::{now_ts, sha256_hex, AdminStore};
use crate::http::error::{ApiError, ApiResult};
use crate::oauth::authorize::{escape_html, urlenc};
use crate::oauth::clients;
use crate::sessions;
use crate::state::Shared;
use crate::users;

/// 设备码有效期：10 分钟。
pub const DEVICE_CODE_TTL_SECS: i64 = 600;
/// 建议轮询间隔：5 秒。
pub const POLL_INTERVAL_SECS: i64 = 5;

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_APPROVED: &str = "approved";
pub const STATUS_DENIED: &str = "denied";
pub const STATUS_CONSUMED: &str = "consumed";

const DEVICE_CODE_BYTES: usize = 32;
/// 去掉易混淆的 `I / O / 0 / 1`，用户手抄设备码时不容易看错。
const USER_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

// ---------------------------------------------------------------------------
// 存储层（handler 的薄壳，便于单测）
// ---------------------------------------------------------------------------

fn random_device_code() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; DEVICE_CODE_BYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    crate::db::hex_encode(&bytes)
}

fn random_user_code() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(9);
    for i in 0..8 {
        if i == 4 {
            out.push('-');
        }
        let idx = rng.gen_range(0..USER_CODE_ALPHABET.len());
        out.push(USER_CODE_ALPHABET[idx] as char);
    }
    out
}

/// 用户输入规范化：去空白、转大写；8 位没分隔符时补成 `XXXX-XXXX`。
pub fn normalize_user_code(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_uppercase())
        .collect();
    let compact: String = cleaned.chars().filter(|c| *c != '-').collect();
    if compact.len() == 8 && !cleaned.contains('-') {
        format!("{}-{}", &compact[..4], &compact[4..])
    } else {
        cleaned
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub user_code: String,
    pub client_id: String,
    pub scope: String,
    pub user_id: Option<String>,
    pub status: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedDeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub expires_in: i64,
    pub interval: i64,
}

/// 发一个新设备码。返回明文 `device_code`，库里只有它的哈希。
pub async fn issue(store: &AdminStore, client_id: &str, scope: &str) -> Result<IssuedDeviceCode> {
    let now = now_ts();

    // 顺手清掉过期记录：没有后台清理任务，就在发码时做，成本可忽略。
    let cleanup = store.sql("DELETE FROM oauth_device_codes WHERE expires_at <= ?");
    let _ = sqlx::query::<Any>(sqlx::AssertSqlSafe(cleanup.as_str()))
        .bind(now)
        .execute(store.pool())
        .await;

    let device_code = random_device_code();
    let user_code = random_user_code();
    let sql = store.sql(
        "INSERT INTO oauth_device_codes \
         (device_code_hash, user_code, client_id, scope, user_id, status, expires_at, created_at) \
         VALUES (?, ?, ?, ?, NULL, ?, ?, ?)",
    );
    sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(sha256_hex(device_code.as_bytes()))
        .bind(&user_code)
        .bind(client_id)
        .bind(scope)
        .bind(STATUS_PENDING)
        .bind(now + DEVICE_CODE_TTL_SECS)
        .bind(now)
        .execute(store.pool())
        .await?;

    Ok(IssuedDeviceCode {
        device_code,
        user_code,
        expires_in: DEVICE_CODE_TTL_SECS,
        interval: POLL_INTERVAL_SECS,
    })
}

fn row_to_record(row: &sqlx::any::AnyRow) -> Result<DeviceRecord> {
    Ok(DeviceRecord {
        user_code: row.try_get(0)?,
        client_id: row.try_get(1)?,
        scope: row.try_get(2)?,
        user_id: row.try_get(3)?,
        status: row.try_get(4)?,
        expires_at: row.try_get(5)?,
    })
}

/// 按用户可读的 `user_code` 查记录（同一码重发时取最新一条）。
pub async fn find_by_user_code(store: &AdminStore, user_code: &str) -> Result<Option<DeviceRecord>> {
    let code = normalize_user_code(user_code);
    if code.is_empty() {
        return Ok(None);
    }
    let sql = store.sql(
        "SELECT user_code, client_id, scope, user_id, status, expires_at \
         FROM oauth_device_codes WHERE user_code = ? \
         ORDER BY created_at DESC, device_code_hash DESC LIMIT 1",
    );
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(&code)
        .fetch_optional(store.pool())
        .await?;
    row.as_ref().map(row_to_record).transpose()
}

async fn find_by_hash(store: &AdminStore, device_code_hash: &str) -> Result<Option<DeviceRecord>> {
    let sql = store.sql(
        "SELECT user_code, client_id, scope, user_id, status, expires_at \
         FROM oauth_device_codes WHERE device_code_hash = ?",
    );
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(device_code_hash)
        .fetch_optional(store.pool())
        .await?;
    row.as_ref().map(row_to_record).transpose()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionOutcome {
    Approved,
    Denied,
    NotFound,
    Expired,
    /// 已经被处理过（approved / denied / consumed），附带当前状态。
    AlreadyDecided(String),
}

/// 记录用户的「允许 / 拒绝」。原子抢占 `status = pending`，重复点击只有第一次生效。
pub async fn decide(
    store: &AdminStore,
    user_code: &str,
    allow: bool,
    user_id: &str,
) -> Result<DecisionOutcome> {
    let code = normalize_user_code(user_code);
    if code.is_empty() {
        return Ok(DecisionOutcome::NotFound);
    }
    let now = now_ts();
    let next = if allow { STATUS_APPROVED } else { STATUS_DENIED };
    let sql = store.sql(
        "UPDATE oauth_device_codes SET status = ?, user_id = ? \
         WHERE user_code = ? AND status = ? AND expires_at > ?",
    );
    let changed = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(next)
        .bind(user_id)
        .bind(&code)
        .bind(STATUS_PENDING)
        .bind(now)
        .execute(store.pool())
        .await?
        .rows_affected();
    if changed == 1 {
        return Ok(if allow {
            DecisionOutcome::Approved
        } else {
            DecisionOutcome::Denied
        });
    }

    // 没抢到：查原因，给页面一个明确提示。
    let Some(rec) = find_by_user_code(store, &code).await? else {
        return Ok(DecisionOutcome::NotFound);
    };
    if rec.expires_at <= now {
        return Ok(DecisionOutcome::Expired);
    }
    Ok(DecisionOutcome::AlreadyDecided(rec.status))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenOutcome {
    Approved {
        user_id: String,
        scope: String,
        client_id: String,
    },
    Pending,
    AccessDenied,
    Expired,
    InvalidGrant,
}

/// token 端点消费设备码。只有 `approved` 且未过期的那一条能被消费，且只成功一次。
pub async fn consume(
    store: &AdminStore,
    device_code: &str,
    client_id: &str,
) -> Result<TokenOutcome> {
    let code = device_code.trim();
    if code.is_empty() {
        return Ok(TokenOutcome::InvalidGrant);
    }
    let hash = sha256_hex(code.as_bytes());
    let now = now_ts();
    let Some(rec) = find_by_hash(store, &hash).await? else {
        return Ok(TokenOutcome::InvalidGrant);
    };
    if rec.client_id != client_id {
        return Ok(TokenOutcome::InvalidGrant);
    }
    match rec.status.as_str() {
        STATUS_CONSUMED => return Ok(TokenOutcome::InvalidGrant),
        STATUS_DENIED => return Ok(TokenOutcome::AccessDenied),
        STATUS_PENDING => {
            return Ok(if rec.expires_at <= now {
                TokenOutcome::Expired
            } else {
                TokenOutcome::Pending
            })
        }
        STATUS_APPROVED => {}
        _ => return Ok(TokenOutcome::InvalidGrant),
    }
    if rec.expires_at <= now {
        return Ok(TokenOutcome::Expired);
    }

    // 原子消费：并发轮询同一个 device_code 时只有一个请求能抢到 approved → consumed。
    let claim = store.sql(
        "UPDATE oauth_device_codes SET status = ? \
         WHERE device_code_hash = ? AND status = ? AND expires_at > ?",
    );
    let claimed = sqlx::query::<Any>(sqlx::AssertSqlSafe(claim.as_str()))
        .bind(STATUS_CONSUMED)
        .bind(&hash)
        .bind(STATUS_APPROVED)
        .bind(now)
        .execute(store.pool())
        .await?
        .rows_affected();
    if claimed != 1 {
        return Ok(TokenOutcome::InvalidGrant);
    }
    let Some(user_id) = rec.user_id.filter(|u| !u.is_empty()) else {
        return Ok(TokenOutcome::InvalidGrant);
    };
    Ok(TokenOutcome::Approved {
        user_id,
        scope: rec.scope,
        client_id: rec.client_id,
    })
}

// ---------------------------------------------------------------------------
// HTTP：发码 / 授权页 / 登录 / 允许拒绝 / 换 token
// ---------------------------------------------------------------------------

/// OAuth 设备流程错误：HTTP 400 + `{ "error": "...", "error_description": "..." }`。
fn oauth_error(code: &str, description: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": code, "error_description": description })),
    )
        .into_response()
}

fn configured(state: &Shared) -> bool {
    state.config.oauth_secret.is_some()
}

#[derive(Debug, Deserialize)]
pub struct DeviceCodeBody {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub scope: String,
}

/// `POST /oauth/device/code` —— 连接器发起设备授权。
pub async fn device_code(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<DeviceCodeBody>,
) -> Response {
    if !configured(&state) {
        return ApiError::ServiceUnavailable(
            "控制面尚未配置 OAuth 客户端（POINTER_ADMIN_OAUTH_SECRET）".to_string(),
        )
        .into_response();
    }
    let client_id = body.client_id.trim();
    let is_connector = match clients::is_connector(&state.store, client_id).await {
        Ok(v) => v,
        Err(err) => return ApiError::internal(err).into_response(),
    };
    if client_id.is_empty() || !is_connector {
        return oauth_error(
            "invalid_client",
            "未知的 client_id（设备授权仅支持 pointer-admin-connector）",
        );
    }
    let issued = match issue(&state.store, client_id, body.scope.trim()).await {
        Ok(v) => v,
        Err(err) => return ApiError::internal(err).into_response(),
    };
    let base = crate::releases::public_base(&state, &headers);
    let verification_uri = format!("{base}/oauth/device");
    let verification_uri_complete =
        format!("{verification_uri}?user_code={}", urlenc(&issued.user_code));
    Json(json!({
        "device_code": issued.device_code,
        "user_code": issued.user_code,
        "verification_uri": verification_uri,
        "verification_uri_complete": verification_uri_complete,
        "expires_in": issued.expires_in,
        "interval": issued.interval,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct DeviceQuery {
    #[serde(default)]
    pub user_code: String,
}

/// `GET /oauth/device?user_code=…` —— 内联授权页（未登录 → 登录表单；已登录 → 允许 / 拒绝）。
pub async fn page(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<DeviceQuery>,
) -> ApiResult<Response> {
    crate::oauth::token::require_configured(&state)?;
    let code = normalize_user_code(&q.user_code);
    if code.is_empty() {
        return Ok(Html(render_code_entry(None)).into_response());
    }
    let Some(rec) = find_by_user_code(&state.store, &code).await? else {
        return Ok(Html(render_code_entry(Some(
            "设备码无效，请确认连接器中显示的设备码",
        )))
        .into_response());
    };
    let now = now_ts();
    if rec.expires_at <= now && rec.status != STATUS_CONSUMED {
        return Ok(Html(render_result(
            "设备码已过期",
            "请在连接器中重新发起授权，获取新的设备码。",
        ))
        .into_response());
    }
    match rec.status.as_str() {
        STATUS_APPROVED => {
            return Ok(Html(render_result(
                "已授权",
                "连接器正在完成登录，可以关闭此页面并回到连接器。",
            ))
            .into_response())
        }
        STATUS_DENIED => {
            return Ok(Html(render_result(
                "已拒绝",
                "已拒绝 Pointer Admin 连接器的访问请求，可以关闭此页面。",
            ))
            .into_response())
        }
        STATUS_CONSUMED => {
            return Ok(Html(render_result(
                "已完成授权",
                "连接器已获取访问凭证，可以关闭此页面。",
            ))
            .into_response())
        }
        _ => {}
    }
    match crate::http::auth::current_auth(&state, &headers).await {
        Ok(auth) => Ok(Html(render_confirm(&rec, &auth.user)).into_response()),
        Err(_) => {
            let captcha = captcha_pair(&state).await?;
            Ok(Html(render_login(&code, None, captcha.as_ref())).into_response())
        }
    }
}

async fn captcha_pair(state: &Shared) -> ApiResult<Option<(String, String)>> {
    if !state.config.captcha_required {
        return Ok(None);
    }
    let pair = crate::captcha::issue(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Some(pair))
}

#[derive(Debug, Deserialize)]
pub struct DeviceLoginForm {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub user_code: String,
    #[serde(default)]
    pub captcha_id: String,
    #[serde(default)]
    pub captcha: String,
}

/// `POST /oauth/device/login` —— 授权页内联登录：成功后写 admin 会话 Cookie 并跳回授权页。
pub async fn login(
    State(state): State<Shared>,
    Form(form): Form<DeviceLoginForm>,
) -> ApiResult<Response> {
    crate::oauth::token::require_configured(&state)?;
    let code = normalize_user_code(&form.user_code);
    if code.is_empty() {
        return Ok(Html(render_code_entry(Some("缺少设备码"))).into_response());
    }

    // 验证码先于密码校验：答错就换一张，撞库脚本连密码都试不到。
    if state.config.captcha_required
        && (form.captcha_id.trim().is_empty()
            || !crate::captcha::consume(&state.store, form.captcha_id.trim(), form.captcha.trim())
                .await
                .map_err(ApiError::internal)?)
    {
        let captcha = captcha_pair(&state).await?;
        return Ok(Html(render_login(
            &code,
            Some("验证码不正确或已过期，请重试"),
            captcha.as_ref(),
        ))
        .into_response());
    }

    let user = users::authenticate(
        &state.store,
        &state.config.tenant_id,
        &form.username,
        &form.password,
    )
    .await?;
    let Some(user) = user else {
        let captcha = captcha_pair(&state).await?;
        return Ok(Html(render_login(
            &code,
            Some("账号或密码错误"),
            captcha.as_ref(),
        ))
        .into_response());
    };

    let token = sessions::create(
        &state.store,
        &user.id,
        sessions::KIND_ADMIN,
        state.config.session_ttl_secs,
    )
    .await?;
    let target = format!("/oauth/device?user_code={}", urlenc(&code));
    let mut resp = Redirect::to(&target).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&crate::http::auth::session_cookie(&state, &token))
            .map_err(ApiError::internal)?,
    );
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct DecisionForm {
    pub user_code: String,
    pub decision: String,
}

/// `POST /oauth/device/decision` —— 已登录用户点「允许 / 拒绝」，展示结果页。
pub async fn decision(
    State(state): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<DecisionForm>,
) -> ApiResult<Response> {
    crate::oauth::token::require_configured(&state)?;
    let code = normalize_user_code(&form.user_code);
    if code.is_empty() {
        return Ok(Html(render_code_entry(Some("缺少设备码"))).into_response());
    }
    // 未登录 / 会话过期：跳回授权页，页面会给出登录表单。
    let Ok(auth) = crate::http::auth::current_auth(&state, &headers).await else {
        return Ok(Redirect::to(&format!("/oauth/device?user_code={}", urlenc(&code)))
            .into_response());
    };
    let allow = match form.decision.trim().to_ascii_lowercase().as_str() {
        "allow" => true,
        "deny" => false,
        _ => return Err(ApiError::BadRequest("decision 只能是 allow 或 deny".to_string())),
    };

    let html = match decide(&state.store, &code, allow, &auth.user.id).await? {
        DecisionOutcome::Approved => render_result(
            "已允许",
            "Pointer Admin 连接器 已获得管理端访问权限，可以关闭此页面并回到连接器。",
        ),
        DecisionOutcome::Denied => render_result(
            "已拒绝",
            "已拒绝 Pointer Admin 连接器的访问请求，可以关闭此页面。",
        ),
        DecisionOutcome::Expired => render_result(
            "设备码已过期",
            "请在连接器中重新发起授权，获取新的设备码。",
        ),
        DecisionOutcome::NotFound => render_result(
            "设备码无效",
            "请确认连接器中显示的设备码，或重新发起授权。",
        ),
        DecisionOutcome::AlreadyDecided(status) => {
            let msg = match status.as_str() {
                STATUS_APPROVED => "该设备码已经被允许过，可以回到连接器。",
                STATUS_DENIED => "该设备码已经被拒绝过，可以关闭此页面。",
                _ => "该设备码已经使用过，可以关闭此页面。",
            };
            render_result("请求已处理", msg)
        }
    };
    Ok(Html(html).into_response())
}

#[derive(Debug, Deserialize)]
pub struct DeviceTokenBody {
    #[serde(default)]
    pub grant_type: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub device_code: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

/// `POST /oauth/device/token` —— 轮询设备码换 token，以及 `grant_type=refresh_token` 刷新。
pub async fn device_token(
    State(state): State<Shared>,
    Json(body): Json<DeviceTokenBody>,
) -> Response {
    match do_device_token(&state, body).await {
        Ok(value) => Json(value).into_response(),
        Err(resp) => resp,
    }
}

async fn do_device_token(state: &Shared, body: DeviceTokenBody) -> Result<Value, Response> {
    if !configured(state) {
        return Err(ApiError::ServiceUnavailable(
            "控制面尚未配置 OAuth 客户端（POINTER_ADMIN_OAUTH_SECRET）".to_string(),
        )
        .into_response());
    }

    // 刷新：语义与 `/auth/app/token` 的 refresh_token 分支一致（不轮换 refresh）。
    if body.grant_type.as_deref().map(str::trim) == Some("refresh_token") {
        let Some(refresh) = body
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(oauth_error("invalid_request", "缺少 refresh_token"));
        };
        let session = match sessions::lookup(&state.store, refresh).await {
            Ok(Some(s)) => s,
            Ok(None) => return Err(oauth_error("invalid_grant", "refresh_token 无效或已过期")),
            Err(err) => return Err(ApiError::internal(err).into_response()),
        };
        if session.kind != sessions::KIND_REFRESH {
            return Err(oauth_error("invalid_grant", "refresh_token 无效"));
        }
        let user = match users::get(&state.store, &session.user_id).await {
            Ok(Some(user)) if user.is_active() => user,
            Ok(_) => return Err(oauth_error("invalid_grant", "账号不存在或已停用")),
            Err(err) => return Err(ApiError::internal(err).into_response()),
        };
        let access = sessions::create(
            &state.store,
            &user.id,
            sessions::KIND_ACCESS,
            state.config.access_token_ttl_secs,
        )
        .await
        .map_err(|err| ApiError::internal(err).into_response())?;
        let mut payload = crate::oauth::token::build_token_payload(
            state,
            &user,
            &access,
            Some(refresh),
            true,
        )
        .await
        .map_err(|err| err.into_response())?;
        payload["token_type"] = json!("Bearer");
        return Ok(payload);
    }

    let client_id = body.client_id.as_deref().map(str::trim).unwrap_or("");
    let is_connector = match clients::is_connector(&state.store, client_id).await {
        Ok(v) => v,
        Err(err) => return Err(ApiError::internal(err).into_response()),
    };
    if client_id.is_empty() || !is_connector {
        return Err(oauth_error("invalid_client", "未知的 client_id"));
    }
    let Some(device_code) = body
        .device_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(oauth_error("invalid_request", "缺少 device_code"));
    };

    let user_id = match consume(&state.store, device_code, client_id).await {
        Ok(TokenOutcome::Approved { user_id, .. }) => user_id,
        Ok(TokenOutcome::Pending) => {
            return Err(oauth_error(
                "authorization_pending",
                "等待用户在控制面确认授权",
            ))
        }
        Ok(TokenOutcome::AccessDenied) => {
            return Err(oauth_error("access_denied", "用户拒绝了授权请求"))
        }
        Ok(TokenOutcome::Expired) => {
            return Err(oauth_error("expired_token", "设备码已过期，请重新发起授权"))
        }
        Ok(TokenOutcome::InvalidGrant) => {
            return Err(oauth_error("invalid_grant", "设备码无效或已被使用"))
        }
        Err(err) => return Err(ApiError::internal(err).into_response()),
    };

    let user = match users::get(&state.store, &user_id).await {
        Ok(Some(user)) if user.is_active() => user,
        Ok(_) => return Err(oauth_error("invalid_grant", "账号不存在或已停用")),
        Err(err) => return Err(ApiError::internal(err).into_response()),
    };
    let access = sessions::create(
        &state.store,
        &user.id,
        sessions::KIND_ACCESS,
        state.config.access_token_ttl_secs,
    )
    .await
    .map_err(|err| ApiError::internal(err).into_response())?;
    let refresh = sessions::create(
        &state.store,
        &user.id,
        sessions::KIND_REFRESH,
        state.config.refresh_token_ttl_secs,
    )
    .await
    .map_err(|err| ApiError::internal(err).into_response())?;
    let mut payload = crate::oauth::token::build_token_payload(
        state,
        &user,
        &access,
        Some(&refresh),
        true,
    )
    .await
    .map_err(|err| err.into_response())?;
    payload["token_type"] = json!("Bearer");
    Ok(payload)
}

// ---------------------------------------------------------------------------
// 内联 HTML（不依赖 admin 前端构建）
// ---------------------------------------------------------------------------

const STYLE: &str = r#":root{--bg:#FAFAFA;--fg:#18181B;--muted:#71717A;--line:#E5E5E8;--accent:#0071EB}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;
background:var(--bg);color:var(--fg);
font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif}
.card{width:400px;padding:32px;background:#fff;border:1px solid var(--line);border-radius:12px}
h1{margin:0 0 6px;font-size:18px}
p.sub{margin:0 0 22px;color:var(--muted);font-size:13px;line-height:1.6}
p.err{margin:0 0 12px;padding:8px 10px;border-radius:8px;background:#FDEAEA;color:#A12A2A;font-size:13px}
label{display:block;margin:14px 0 6px;font-size:13px;color:var(--muted)}
input{width:100%;padding:10px 12px;border:1px solid var(--line);border-radius:8px;font-size:14px}
.row{display:flex;gap:8px;align-items:center}
.row input{flex:1}
.row img{height:40px;border-radius:8px;cursor:pointer;border:1px solid var(--line)}
button{width:100%;margin-top:22px;padding:11px;border:0;border-radius:8px;
background:var(--accent);color:#fff;font-size:14px;cursor:pointer}
button.deny{background:#fff;color:#A12A2A;border:1px solid var(--line)}
.actions{display:flex;gap:10px;margin-top:22px}
.actions button{margin-top:0}
.code{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:20px;letter-spacing:2px;
padding:10px 12px;border:1px dashed var(--line);border-radius:8px;text-align:center;margin:14px 0}
.meta{margin:14px 0 0;padding:12px;border-radius:8px;background:#F6F7F9;font-size:13px;
color:var(--muted);line-height:1.9}
.meta strong{color:var(--fg);font-weight:600}
.note{margin-top:16px;color:var(--muted);font-size:12px;line-height:1.6}
"#;

fn shell(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>{style}</style></head>
<body><div class="card">{body}</div></body></html>"#,
        title = escape_html(title),
        style = STYLE,
        body = body,
    )
}

fn error_html(error: Option<&str>) -> String {
    match error {
        Some(msg) => format!(r#"<p class="err">{}</p>"#, escape_html(msg)),
        None => String::new(),
    }
}

/// 没带 / 输错 user_code：让用户手输设备码。
fn render_code_entry(error: Option<&str>) -> String {
    let body = format!(
        r#"<h1>Pointer Admin 连接器 请求访问管理端</h1>
<p class="sub">请输入连接器中显示的一次性设备码，继续完成授权。</p>
{err}
<form method="get" action="/oauth/device">
<label for="user_code">设备码</label>
<input id="user_code" name="user_code" placeholder="如：ABCD-EFGH" autocomplete="off" autofocus required>
<button type="submit">继续</button>
</form>"#,
        err = error_html(error),
    );
    shell("Pointer Admin 连接器 · 设备授权", &body)
}

/// 未登录：账号密码（+ 验证码，若开启）登录表单。
fn render_login(user_code: &str, error: Option<&str>, captcha: Option<&(String, String)>) -> String {
    let captcha_html = match captcha {
        Some((id, image)) => format!(
            r#"<label for="captcha">验证码</label>
<div class="row">
<input id="captcha" name="captcha" autocomplete="off" maxlength="4" required>
<img src="{image}" alt="验证码" title="看不清？刷新页面换一张">
</div>
<input type="hidden" name="captcha_id" value="{id}">"#,
            image = image,
            id = escape_html(id),
        ),
        None => String::new(),
    };
    let code = escape_html(user_code);
    let body = format!(
        r#"<h1>Pointer Admin 连接器 请求访问管理端</h1>
<p class="sub">请先登录 Pointer 企业账号，登录后确认本次授权请求。</p>
{err}
<form method="post" action="/oauth/device/login">
<input type="hidden" name="user_code" value="{code}">
<label for="username">账号</label>
<input id="username" name="username" autocomplete="username" autofocus required>
<label for="password">密码</label>
<input id="password" name="password" type="password" autocomplete="current-password" required>
{captcha_html}
<button type="submit">登录</button>
</form>
<p class="note">设备码：<strong>{code}</strong></p>"#,
        err = error_html(error),
    );
    shell("Pointer Admin 连接器 · 登录并授权", &body)
}

/// 已登录：展示客户端名称、当前账号与权限，提供「允许 / 拒绝」。
fn render_confirm(rec: &DeviceRecord, user: &users::User) -> String {
    let scope = if rec.scope.trim().is_empty() {
        "管理端访问（admin）".to_string()
    } else {
        escape_html(rec.scope.trim())
    };
    let code = escape_html(&rec.user_code);
    let account = if user.display_name.trim().is_empty() {
        escape_html(&user.username)
    } else {
        format!(
            "{}（{}）",
            escape_html(&user.username),
            escape_html(&user.display_name)
        )
    };
    let body = format!(
        r#"<h1>Pointer Admin 连接器 请求访问管理端</h1>
<p class="sub">请确认以下授权请求。允许后，连接器将以当前账号的身份访问管理端接口。</p>
<div class="code">{code}</div>
<div class="meta">
<div>应用：<strong>Pointer Admin 连接器</strong></div>
<div>当前账号：<strong>{account}</strong></div>
<div>请求权限：<strong>{scope}</strong></div>
</div>
<form method="post" action="/oauth/device/decision">
<input type="hidden" name="user_code" value="{code}">
<div class="actions">
<button type="submit" name="decision" value="deny" class="deny">拒绝</button>
<button type="submit" name="decision" value="allow">允许</button>
</div>
</form>
<p class="note">如非本人操作，请点击「拒绝」。</p>"#,
    );
    shell("Pointer Admin 连接器 · 授权确认", &body)
}

fn render_result(title: &str, message: &str) -> String {
    let body = format!(
        r#"<h1>{title}</h1>
<p class="sub">{message}</p>"#,
        title = escape_html(title),
        message = escape_html(message),
    );
    shell(&format!("Pointer Admin 连接器 · {title}"), &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    async fn store() -> AdminStore {
        let store = AdminStore::connect_in_memory().await.expect("store");
        schema::migrate(&store).await.expect("migrate");
        store
    }

    fn pattern_ok(user_code: &str) -> bool {
        let bytes = user_code.as_bytes();
        bytes.len() == 9
            && bytes[4] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(i, b)| i == 4 || USER_CODE_ALPHABET.contains(b))
    }

    #[test]
    fn normalize_user_code_accepts_lowercase_and_missing_dash() {
        assert_eq!(normalize_user_code("abcd-efgh"), "ABCD-EFGH");
        assert_eq!(normalize_user_code("abcdefgh"), "ABCD-EFGH");
        assert_eq!(normalize_user_code("  abcd efgh "), "ABCD-EFGH");
        assert_eq!(normalize_user_code(""), "");
        assert_eq!(normalize_user_code("ABCD-EFG"), "ABCD-EFG");
    }

    #[tokio::test]
    async fn issue_persists_only_the_hash_and_finds_by_user_code() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");

        assert_eq!(issued.device_code.len(), DEVICE_CODE_BYTES * 2);
        assert!(pattern_ok(&issued.user_code), "user_code={}", issued.user_code);
        assert_eq!(issued.expires_in, DEVICE_CODE_TTL_SECS);
        assert_eq!(issued.interval, POLL_INTERVAL_SECS);

        // 库里查不到明文 device_code，只有它的哈希。
        let raw = store.sql("SELECT COUNT(*) FROM oauth_device_codes WHERE device_code_hash = ?");
        let raw_count: i64 = sqlx::query::<Any>(sqlx::AssertSqlSafe(raw.as_str()))
            .bind(&issued.device_code)
            .fetch_one(store.pool())
            .await
            .expect("count raw")
            .try_get(0)
            .expect("count");
        assert_eq!(raw_count, 0, "明文 device_code 不能落库");

        // user_code 允许用户小写、不带分隔符输入。
        let loose = issued.user_code.replace('-', "").to_lowercase();
        let rec = find_by_user_code(&store, &loose)
            .await
            .expect("find")
            .expect("record");
        assert_eq!(rec.user_code, issued.user_code);
        assert_eq!(rec.client_id, clients::CLIENT_CONNECTOR);
        assert_eq!(rec.scope, "admin");
        assert_eq!(rec.status, STATUS_PENDING);
        assert!(rec.user_id.is_none());
        assert!(rec.expires_at > now_ts());
    }

    #[tokio::test]
    async fn pending_then_approved_yields_token_exactly_once() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");

        assert_eq!(
            consume(&store, &issued.device_code, clients::CLIENT_CONNECTOR)
                .await
                .expect("poll"),
            TokenOutcome::Pending
        );

        assert_eq!(
            decide(&store, &issued.user_code, true, "u1")
                .await
                .expect("approve"),
            DecisionOutcome::Approved
        );
        let got = consume(&store, &issued.device_code, clients::CLIENT_CONNECTOR)
            .await
            .expect("consume");
        assert_eq!(
            got,
            TokenOutcome::Approved {
                user_id: "u1".to_string(),
                scope: "admin".to_string(),
                client_id: clients::CLIENT_CONNECTOR.to_string(),
            }
        );
        assert_eq!(
            consume(&store, &issued.device_code, clients::CLIENT_CONNECTOR)
                .await
                .expect("replay"),
            TokenOutcome::InvalidGrant,
            "同一个 device_code 不能换两次"
        );
    }

    #[tokio::test]
    async fn denied_code_returns_access_denied() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");

        assert_eq!(
            decide(&store, &issued.user_code, false, "u1")
                .await
                .expect("deny"),
            DecisionOutcome::Denied
        );
        assert_eq!(
            consume(&store, &issued.device_code, clients::CLIENT_CONNECTOR)
                .await
                .expect("consume"),
            TokenOutcome::AccessDenied
        );
    }

    #[tokio::test]
    async fn expired_code_returns_expired_token_and_is_cleaned_on_issue() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");

        // 把过期时间改到过去，模拟 10 分钟已过。
        let expire = store.sql("UPDATE oauth_device_codes SET expires_at = ? WHERE device_code_hash = ?");
        sqlx::query::<Any>(sqlx::AssertSqlSafe(expire.as_str()))
            .bind(now_ts() - 1)
            .bind(sha256_hex(issued.device_code.as_bytes()))
            .execute(store.pool())
            .await
            .expect("expire");

        assert_eq!(
            consume(&store, &issued.device_code, clients::CLIENT_CONNECTOR)
                .await
                .expect("consume"),
            TokenOutcome::Expired
        );
        assert_eq!(
            decide(&store, &issued.user_code, true, "u1")
                .await
                .expect("decide expired"),
            DecisionOutcome::Expired
        );

        // 发新码时顺手清掉过期记录。
        let _ = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue again");
        assert!(
            find_by_user_code(&store, &issued.user_code)
                .await
                .expect("find")
                .is_none(),
            "过期记录应被清理"
        );
    }

    #[tokio::test]
    async fn concurrent_consume_yields_exactly_one_winner() {
        let store = std::sync::Arc::new(store().await);
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");
        assert_eq!(
            decide(&store, &issued.user_code, true, "u1")
                .await
                .expect("approve"),
            DecisionOutcome::Approved
        );

        let mut handles = Vec::new();
        for _ in 0..8 {
            let store = store.clone();
            let code = issued.device_code.clone();
            handles.push(tokio::spawn(async move {
                matches!(
                    consume(&store, &code, clients::CLIENT_CONNECTOR)
                        .await
                        .expect("consume"),
                    TokenOutcome::Approved { .. }
                )
            }));
        }
        let mut wins = 0;
        for handle in handles {
            if handle.await.expect("join") {
                wins += 1;
            }
        }
        assert_eq!(wins, 1, "并发轮询只能有一个成功");
    }

    #[tokio::test]
    async fn decide_is_atomic_and_reports_current_state() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");

        assert_eq!(
            decide(&store, &issued.user_code, true, "u1")
                .await
                .expect("first"),
            DecisionOutcome::Approved
        );
        assert_eq!(
            decide(&store, &issued.user_code, false, "u2")
                .await
                .expect("second"),
            DecisionOutcome::AlreadyDecided(STATUS_APPROVED.to_string())
        );
        let rec = find_by_user_code(&store, &issued.user_code)
            .await
            .expect("find")
            .expect("record");
        assert_eq!(rec.user_id.as_deref(), Some("u1"), "第一次决定的人不能被覆盖");
    }

    #[tokio::test]
    async fn unknown_codes_are_rejected() {
        let store = store().await;
        assert_eq!(
            decide(&store, "NOPE-NOPE", true, "u1")
                .await
                .expect("decide"),
            DecisionOutcome::NotFound
        );
        assert_eq!(
            consume(&store, "not-a-device-code", clients::CLIENT_CONNECTOR)
                .await
                .expect("consume"),
            TokenOutcome::InvalidGrant
        );
        assert_eq!(
            consume(&store, "   ", clients::CLIENT_CONNECTOR)
                .await
                .expect("blank"),
            TokenOutcome::InvalidGrant
        );
    }

    #[tokio::test]
    async fn consume_rejects_client_mismatch() {
        let store = store().await;
        let issued = issue(&store, clients::CLIENT_CONNECTOR, "admin")
            .await
            .expect("issue");
        assert_eq!(
            decide(&store, &issued.user_code, true, "u1")
                .await
                .expect("approve"),
            DecisionOutcome::Approved
        );
        assert_eq!(
            consume(&store, &issued.device_code, "some-other-client")
                .await
                .expect("consume"),
            TokenOutcome::InvalidGrant,
            "client_id 必须与发码时一致"
        );
    }
}
