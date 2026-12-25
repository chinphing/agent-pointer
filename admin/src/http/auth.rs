//! 管理端网页会话：Cookie + RBAC 校验。

use std::collections::HashSet;
use std::time::Instant;

use axum::Extension;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audit::{self, AuditInput};
use crate::db::AdminStore;
use crate::http::error::{ApiError, ApiResult};
use crate::rbac;
use crate::sessions;
use crate::state::Shared;
use crate::tokens;
use crate::trace::{self, AuthCacheOutcome};
use crate::users::{self, User};

#[derive(Debug, Clone)]
pub struct AdminAuth {
    pub user: User,
    pub permissions: HashSet<String>,
    pub roles: Vec<String>,
    /// 非 Cookie 会话鉴权时的凭据标识：`ptr_admin_…` 令牌为令牌 id，
    /// 平台 OAuth access token 为 `"platform-access"`；Cookie 会话为 `None`。
    ///
    /// 令牌不能用来管理令牌（创建 / 列表 / 吊销），handler 见到 `Some` 直接 403。
    pub via_token: Option<String>,
}

impl AdminAuth {
    pub fn has(&self, permission: &str) -> bool {
        self.permissions.contains(permission)
    }

    pub fn require(&self, permission: &str) -> ApiResult<()> {
        if self.has(permission) {
            Ok(())
        } else {
            Err(ApiError::Forbidden(format!("缺少权限：{permission}")))
        }
    }

    pub fn is_super_admin(&self) -> bool {
        self.roles.iter().any(|r| r == rbac::SUPER_ADMIN)
    }
}

/// 从 `Cookie` 头里取指定名字的值（不引 cookie crate，格式足够简单）。
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// 解析当前请求的身份。
///
/// 每个 `/api/admin/*` 请求都要过这里，所以做了两件事：
///
/// 1. **进程内缓存**（TTL 30s）：命中即 0 次查询。改密 / 改角色 / 停用 / 登出
///    会主动失效（见 `AppState::auth_cache` 的调用点）。
/// 2. **一条连接查完**：session / user / roles / perms 走同一个 `with_conn`，
///    不再每个查询 acquire 一次。
///
/// 各段耗时都记进请求 trace，日志里能看出是哪一步慢。
pub async fn current_auth(state: &Shared, headers: &HeaderMap) -> ApiResult<AdminAuth> {
    // `Authorization: Bearer …` 走 API 令牌鉴权；没有 Bearer 头才看 Cookie。
    if let Some(token) = bearer_token(headers) {
        return resolve_token_auth(state, &token).await;
    }
    let started = Instant::now();
    let token = cookie_value(headers, &state.config.cookie_name).ok_or(ApiError::Unauthorized)?;
    let tenant_id = state.config.tenant_id.as_str();
    // 只有这个窗口里的查询才算 `auth=[…]` 分段（登录也会查 roles/perms，
    // 但那是 handler 的事，不该混进来）。
    trace::begin_auth();

    if let Some(auth) = state.auth_cache.get(tenant_id, &token) {
        trace::record_auth_cache(AuthCacheOutcome::Hit);
        trace::record_auth_total(started.elapsed());
        return Ok(auth);
    }
    trace::record_auth_cache(AuthCacheOutcome::Miss);

    let out = match resolve_auth(&state.store, &token).await {
        Ok(Some(auth)) => {
            state.auth_cache.put(tenant_id, &token, &auth);
            Ok(auth)
        }
        // 会话不存在 / 已过期 / 不是管理端会话 / 账号已停用：一律 401。
        Ok(None) => Err(ApiError::Unauthorized),
        Err(err) => Err(ApiError::from(err)),
    };
    trace::record_auth_total(started.elapsed());
    out
}

/// 从 `Authorization` 头里取 Bearer 令牌。
///
/// 返回 `Some(…)` 表示这个请求**走令牌鉴权**（令牌为空串也会按 401 处理，不回退
/// Cookie）；`None` 表示没有 Bearer 头，继续走原来的 Cookie 会话流程。
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let Some((scheme, rest)) = raw.split_once(|c: char| c.is_whitespace()) else {
        if raw.eq_ignore_ascii_case("bearer") {
            return Some(String::new());
        }
        return None;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    Some(rest.trim().to_string())
}

/// 解析 API 令牌（Bearer）：先查进程内缓存，未命中再回库。
async fn resolve_token_auth(state: &Shared, plaintext: &str) -> ApiResult<AdminAuth> {
    let started = Instant::now();
    let tenant_id = state.config.tenant_id.as_str();
    trace::begin_auth();

    if let Some(auth) = state.auth_cache.get(tenant_id, plaintext) {
        trace::record_auth_cache(AuthCacheOutcome::Hit);
        trace::record_auth_total(started.elapsed());
        return Ok(auth);
    }
    trace::record_auth_cache(AuthCacheOutcome::Miss);

    let out = match resolve_token_auth_db(state, plaintext).await {
        Ok(Some(auth)) => {
            state.auth_cache.put(tenant_id, plaintext, &auth);
            Ok(auth)
        }
        // 令牌不存在 / 已过期 / 已吊销 / 账号已停用：一律 401。
        Ok(None) => Err(ApiError::Unauthorized),
        Err(err) => Err(ApiError::from(err)),
    };
    trace::record_auth_total(started.elapsed());
    out
}

async fn resolve_token_auth_db(
    state: &Shared,
    plaintext: &str,
) -> anyhow::Result<Option<AdminAuth>> {
    let tenant_id = state.config.tenant_id.as_str();
    let Some(token) = tokens::lookup(&state.store, tenant_id, plaintext).await? else {
        // 不是手动 API 令牌：再按平台 OAuth access token（`kind = access`）查一次。
        // 复用同一套平台登录态，不要求用户再创建 `ptr_admin_…` 令牌。
        return resolve_platform_access_token_db(state, plaintext).await;
    };
    let Some(user) = users::get(&state.store, &token.user_id).await? else {
        return Ok(None);
    };
    if !user.is_active() {
        return Ok(None);
    }
    let authz = rbac::authz_for_user(&state.store, &user.id).await?;
    // 令牌权限 = 用户自身权限 ∩ 令牌 scope：令牌只能收窄，不能提权。
    let scopes: HashSet<&str> = token.scopes.iter().map(String::as_str).collect();
    let permissions: HashSet<String> = authz
        .permissions
        .into_iter()
        .filter(|p| scopes.contains(p.as_str()))
        .collect();
    if let Err(e) = tokens::touch_last_used(&state.store, &token.id).await {
        log::warn!("更新令牌最近使用时间失败：{e}");
    }
    Ok(Some(AdminAuth {
        user,
        permissions,
        roles: authz.roles,
        via_token: Some(token.id),
    }))
}

/// 按平台 OAuth access token 解析管理端身份（Bearer 头兜底）。
///
/// 只接受 `sessions.kind = access`：网页会话（`admin` / `member`）与刷新令牌
/// （`refresh`）一律 401。用户必须处于 active；权限来自其 admin RBAC 角色，
/// 没有管理端角色时权限集合为空，后续 `require(…)` 自然 403。
async fn resolve_platform_access_token_db(
    state: &Shared,
    plaintext: &str,
) -> anyhow::Result<Option<AdminAuth>> {
    let Some(session) = sessions::lookup(&state.store, plaintext).await? else {
        return Ok(None);
    };
    if session.kind != sessions::KIND_ACCESS {
        return Ok(None);
    }
    let Some(user) = users::get(&state.store, &session.user_id).await? else {
        return Ok(None);
    };
    if !user.is_active() {
        return Ok(None);
    }
    let authz = rbac::authz_for_user(&state.store, &user.id).await?;
    Ok(Some(AdminAuth {
        user,
        permissions: authz.permissions,
        roles: authz.roles,
        // 平台 access token 是 Bearer 凭据：不能管理 `ptr_admin_…` 令牌，
        // 与手动 API 令牌同样由 `tokens::reject_token_auth` 403 拒绝。
        via_token: Some(PLATFORM_ACCESS_VIA_TOKEN.to_string()),
    }))
}

/// `AdminAuth::via_token` 中代表「平台 OAuth access token」的哨兵值。
pub const PLATFORM_ACCESS_VIA_TOKEN: &str = "platform-access";

/// 回库解析身份。`None` 表示「这个 token 不该放行」。
///
/// 注意这里**故意**把四种情况收敛成 `None`：对调用方来说都是 401，
/// 但对攻击者也不该透露「账号存在但被停用了」。
async fn resolve_auth(store: &AdminStore, token: &str) -> anyhow::Result<Option<AdminAuth>> {
    let backend = store.backend();
    let token = token.to_string();
    store
        .with_conn(move |conn| {
            Box::pin(async move {
                let Some(session) = trace::timed(
                    "session",
                    sessions::lookup_conn(backend, &mut *conn, &token),
                )
                .await?
                else {
                    return Ok(None);
                };
                if session.kind != sessions::KIND_ADMIN {
                    return Ok(None);
                }
                let Some(user) =
                    trace::timed("user", users::get_conn(backend, &mut *conn, &session.user_id))
                        .await?
                else {
                    return Ok(None);
                };
                if !user.is_active() {
                    return Ok(None);
                }
                // roles + perms 一次取：以前 roles 被查了两遍。
                let authz = rbac::authz_for_user_conn(backend, &mut *conn, &user.id).await?;
                Ok(Some(AdminAuth {
                    user,
                    permissions: authz.permissions,
                    roles: authz.roles,
                    via_token: None,
                }))
            })
        })
        .await
}

pub(crate) fn session_cookie(state: &Shared, token: &str) -> String {
    let mut cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        state.config.cookie_name, token, state.config.session_ttl_secs
    );
    if state.config.cookie_secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn cleared_cookie(state: &Shared) -> String {
    format!(
        "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
        state.config.cookie_name
    )
}


#[derive(Debug, Deserialize)]
pub struct ChangePasswordBody {
    pub old_password: String,
    pub new_password: String,
}

/// 自助改密码。路由上只要求登录（`.login_only`），不需要任何权限。
///
/// 成功后**换一个会话**：旧 token 全部作废（改密码最常见的动机就是怀疑泄露），
/// 当前这个会话立刻拿到新 token 写回 Cookie，用户不用重新登录。
pub async fn change_my_password(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Json(body): Json<ChangePasswordBody>,
) -> ApiResult<Response> {
    let new_password = body.new_password.trim();
    if new_password.chars().count() < 8 {
        return Err(ApiError::BadRequest("新密码至少 8 位".to_string()));
    }
    if new_password == body.old_password.trim() {
        return Err(ApiError::BadRequest("新密码不能与旧密码相同".to_string()));
    }

    let matched = users::verify_password_for(&state.store, &auth.user.id, &body.old_password)
        .await
        .map_err(ApiError::internal)?;
    if !matched {
        // 与登录失败同一个语义：是「密码不对」，不是「会话过期」。
        return Err(ApiError::InvalidCredentials);
    }

    users::reset_password(&state.store, &auth.user.id, new_password)
        .await
        .map_err(ApiError::internal)?;
    sessions::revoke_all_for_user(&state.store, &auth.user.id)
        .await
        .map_err(ApiError::internal)?;
    // 旧 token 全废了，缓存里的身份也得跟着清。
    state.auth_cache.invalidate_user(&auth.user.id);
    let token = sessions::create(
        &state.store,
        &auth.user.id,
        sessions::KIND_ADMIN,
        state.config.session_ttl_secs,
    )
    .await
    .map_err(ApiError::internal)?;

    // 审计失败不该让已经改成功的密码「看起来失败」，记日志即可。
    if let Err(e) = audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "user.change_password",
            target_type: "user",
            target_id: &auth.user.id,
            before_json: None,
            after_json: None,
        },
    )
    .await
    {
        log::warn!("记录改密码审计失败：{e}");
    }

    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&session_cookie(&state, &token)).map_err(ApiError::internal)?,
    );
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct LoginBody {
    pub username: String,
    pub password: String,
    #[serde(default, rename = "captchaId", alias = "captcha_id")]
    pub captcha_id: String,
    #[serde(default)]
    pub captcha: String,
}

/// 发一张登录验证码。公开接口——登录前就要能拿到。
///
/// 同时告诉前端「这次登录要不要验证码」：关掉验证码时前端不该显示这个框，
/// 否则必填项会把登录卡住。
pub async fn issue_captcha(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    if !state.config.captcha_required {
        return Ok(Json(json!({ "required": false })));
    }
    let (id, image) = crate::captcha::issue(&state.store)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(json!({ "required": true, "id": id, "image": image })))
}

pub async fn login(
    State(state): State<Shared>,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    // 先验验证码再验密码：撞库脚本连密码都试不到。
    if state.config.captcha_required {
        let captcha_id = body.captcha_id.trim();
        let captcha_answer = body.captcha.trim();
        if captcha_id.is_empty() || captcha_answer.is_empty() {
            return Err(ApiError::BadRequest("请填写验证码".into()));
        }
        if !crate::captcha::consume(&state.store, captcha_id, captcha_answer)
            .await
            .map_err(ApiError::internal)?
        {
            return Err(ApiError::BadRequest("验证码不正确或已过期，请刷新重试".into()));
        }
    }

    let user = users::authenticate(
        &state.store,
        &state.config.tenant_id,
        &body.username,
        &body.password,
    )
    .await?;

    let Some(user) = user else {
        crate::audit::record(
            &state.store,
            &state.config.tenant_id,
            crate::audit::AuditInput {
                actor_user_id: None,
                actor_name: body.username.trim(),
                action: "login_failed",
                target_type: "user",
                target_id: "",
                before_json: None,
                after_json: None,
            },
        )
        .await?;
        return Err(ApiError::InvalidCredentials);
    };

    let token = sessions::create(
        &state.store,
        &user.id,
        sessions::KIND_ADMIN,
        state.config.session_ttl_secs,
    )
    .await?;
    let authz = rbac::authz_for_user(&state.store, &user.id).await?;
    // 顺手写进缓存：登录后前端会立刻连打 /me + 几个列表接口，
    // 这样那一串请求都不用再回库验一遍身份。
    state.auth_cache.put(
        &state.config.tenant_id,
        &token,
        &AdminAuth {
            user: user.clone(),
            permissions: authz.permissions.clone(),
            roles: authz.roles.clone(),
            via_token: None,
        },
    );

    crate::audit::record(
        &state.store,
        &state.config.tenant_id,
        crate::audit::AuditInput {
            actor_user_id: Some(&user.id),
            actor_name: &user.display_name,
            action: "login",
            target_type: "user",
            target_id: &user.id,
            before_json: None,
            after_json: None,
        },
    )
    .await?;

    let body = json!({
        "user": {
            "id": user.id,
            "username": user.username,
            "displayName": user.display_name,
        },
        "roles": authz.roles,
        "permissions": authz.permissions.into_iter().collect::<Vec<_>>(),
    });

    Ok((
        [(header::SET_COOKIE, session_cookie(&state, &token))],
        Json(body),
    )
        .into_response())
}

pub async fn logout(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = cookie_value(&headers, &state.config.cookie_name) {
        sessions::revoke(&state.store, &token).await?;
        // 会话已删，缓存里那份身份也必须立刻作废——否则登出后 30 秒内
        // 这个 token 还能从缓存里换出有效身份。
        state
            .auth_cache
            .invalidate_token(&state.config.tenant_id, &token);
    }
    Ok((
        [(header::SET_COOKIE, cleared_cookie(&state))],
        Json(json!({ "ok": true })),
    )
        .into_response())
}

pub async fn me(Extension(auth): Extension<AdminAuth>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({
        "user": {
            "id": auth.user.id,
            "username": auth.user.username,
            "displayName": auth.user.display_name,
            "status": auth.user.status,
            "phone": auth.user.phone,
            "lastLoginAt": auth.user.last_login_at,
        },
        "roles": auth.roles,
        "permissions": auth.permissions.into_iter().collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdminConfig;
    use crate::db::AdminStore;
    use crate::schema::DEFAULT_TENANT;
    use axum::extract::Path;
    use axum::http::HeaderValue;
    use crate::users::STATUS_ACTIVE;

    async fn state() -> Shared {
        let store = AdminStore::connect_in_memory().await.expect("store");
        crate::state::AppState::new(store, AdminConfig::default())
    }

    /// 建号 + 给角色 + 建会话，返回 (user_id, 带 cookie 的头)。
    async fn login(state: &Shared, name: &str, role: &str) -> (String, HeaderMap) {
        let user = users::create(&state.store, DEFAULT_TENANT, name, name, "pw-123456")
            .await
            .expect("user");
        rbac::replace_roles(&state.store, DEFAULT_TENANT, &user.id, &[role])
            .await
            .expect("roles");
        let token = sessions::create(&state.store, &user.id, sessions::KIND_ADMIN, 3600)
            .await
            .expect("session");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("pointer_admin_session={token}")).expect("cookie"),
        );
        (user.id, headers)
    }

    /// 造一个「操作者」身份，给需要 `Extension<AdminAuth>` 的 handler 用。
    fn actor(id: &str) -> AdminAuth {
        AdminAuth {
            user: User {
                id: id.to_string(),
                tenant_id: DEFAULT_TENANT.to_string(),
                username: id.to_string(),
                display_name: id.to_string(),
                status: STATUS_ACTIVE.to_string(),
                created_at: 0,
                last_login_at: None,
                phone: None,
            },
            permissions: HashSet::new(),
            roles: vec![rbac::SUPER_ADMIN.to_string()],
            via_token: None,
        }
    }

    #[test]
    fn cookie_parsing_picks_named_value() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; pointer_admin_session=abc; b=2"),
        );
        assert_eq!(
            cookie_value(&headers, "pointer_admin_session").as_deref(),
            Some("abc")
        );
        assert!(cookie_value(&headers, "missing").is_none());
    }

    #[tokio::test]
    async fn no_cookie_means_unauthorized() {
        let state = state().await;
        assert!(matches!(
            current_auth(&state, &HeaderMap::new()).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn admin_session_resolves_permissions() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "root", "管理员", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let token = sessions::create(&state.store, &user.id, sessions::KIND_ADMIN, 3600)
            .await
            .expect("session");

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("pointer_admin_session={token}")).expect("cookie"),
        );
        let auth = current_auth(&state, &headers).await.expect("auth");
        assert!(auth.is_super_admin());
        assert!(auth.has("user:write"));
    }

    #[tokio::test]
    async fn access_token_is_not_a_web_session() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "u", "U", "pw-123456")
            .await
            .expect("user");
        let token = sessions::create(&state.store, &user.id, sessions::KIND_ACCESS, 3600)
            .await
            .expect("session");

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("pointer_admin_session={token}")).expect("cookie"),
        );
        assert!(matches!(
            current_auth(&state, &headers).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    /// 缓存未命中时：一次请求只取一条连接，且不再重复查角色表。
    ///
    /// 旧实现是 session / user / roles(permissions_for_user 内部) / perms /
    /// roles(再来一遍) = 5 条 + 6 次 acquire；现在 4 条 + 1 次。
    #[tokio::test]
    async fn miss_path_uses_one_connection_and_no_duplicate_role_query() {
        let state = state().await;
        let (_uid, headers) = login(&state, "ops", "admin").await;

        let trace = crate::trace::RequestTrace::new("GET", "/api/admin/me", None);
        let auth = crate::trace::scoped(trace.clone(), current_auth(&state, &headers))
            .await
            .expect("auth");
        assert!(auth.has("skill:write"));

        assert_eq!(
            trace.query_count(),
            4,
            "session + user + roles + perms，roles 不该被查两遍"
        );
        assert_eq!(trace.acquire_count(), 1, "一个请求共用一个连接");
    }

    /// super_admin 连 perms 那条都省了：3 条查询。
    #[tokio::test]
    async fn super_admin_skips_permission_query() {
        let state = state().await;
        let (_uid, headers) = login(&state, "root", rbac::SUPER_ADMIN).await;

        let trace = crate::trace::RequestTrace::new("GET", "/api/admin/me", None);
        let auth = crate::trace::scoped(trace.clone(), current_auth(&state, &headers))
            .await
            .expect("auth");
        assert!(auth.has("role:write"));
        assert_eq!(trace.query_count(), 3, "session + user + roles");
    }

    /// 命中缓存后：0 次查询、0 次取连接。
    #[tokio::test]
    async fn cache_hit_skips_all_db_work() {
        let state = state().await;
        let (_uid, headers) = login(&state, "ops2", "admin").await;

        let first = crate::trace::RequestTrace::new("GET", "/api/admin/me", None);
        let auth = crate::trace::scoped(first.clone(), current_auth(&state, &headers))
            .await
            .expect("auth");
        assert!(first.query_count() > 0, "第一次必须回库");

        let second = crate::trace::RequestTrace::new("GET", "/api/admin/me", None);
        let again = crate::trace::scoped(second.clone(), current_auth(&state, &headers))
            .await
            .expect("auth");
        assert_eq!(second.query_count(), 0, "命中缓存不该再查库");
        assert_eq!(second.acquire_count(), 0, "命中缓存连连接都不用取");
        assert_eq!(again.user.id, auth.user.id);
        assert_eq!(again.permissions, auth.permissions);
    }

    /// 登出必须立刻作废缓存：否则登出后 30 秒内这个 token 还能换出身份。
    #[tokio::test]
    async fn logout_drops_cached_identity_immediately() {
        let state = state().await;
        let (_uid, headers) = login(&state, "bye", "viewer").await;
        current_auth(&state, &headers).await.expect("first auth");
        let token = cookie_value(&headers, "pointer_admin_session").expect("token");
        assert!(state.auth_cache.get(DEFAULT_TENANT, &token).is_some());

        logout(State(state.clone()), headers.clone())
            .await
            .expect("logout");

        assert!(
            state.auth_cache.get(DEFAULT_TENANT, &token).is_none(),
            "登出后缓存条目必须消失"
        );
        assert!(matches!(
            current_auth(&state, &headers).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    /// 改角色必须立刻生效，不能等 30 秒 TTL。
    #[tokio::test]
    async fn role_change_invalidates_cached_permissions() {
        let state = state().await;
        let (uid, headers) = login(&state, "promoted", "viewer").await;
        let before = current_auth(&state, &headers).await.expect("auth");
        assert!(!before.has("skill:write"), "viewer 不该有写权限");

        let _saved = crate::http::users::set_user_roles(
            State(state.clone()),
            Extension(actor("operator")),
            Path(uid),
            Json(crate::http::users::RolesBody {
                roles: vec!["admin".to_string()],
            }),
        )
        .await
        .expect("set roles");

        let after = current_auth(&state, &headers).await.expect("auth");
        assert!(after.has("skill:write"), "换角色后权限必须立刻更新");
    }

    /// 停用必须立刻生效：不能靠 TTL 兜。
    #[tokio::test]
    async fn disabling_user_invalidates_cached_identity() {
        let state = state().await;
        let (uid, headers) = login(&state, "gone", "viewer").await;
        current_auth(&state, &headers).await.expect("auth");

        let _saved = crate::http::users::set_user_status(
            State(state.clone()),
            Extension(actor("operator")),
            Path(uid),
            Json(crate::http::users::StatusBody {
                status: crate::users::STATUS_DISABLED.to_string(),
            }),
        )
        .await
        .expect("disable");

        assert!(matches!(
            current_auth(&state, &headers).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).expect("authorization"),
        );
        headers
    }

    #[test]
    fn bearer_header_parsing_is_case_insensitive() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer abc123"));
        assert_eq!(bearer_token(&headers).as_deref(), Some("abc123"));

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("  bearer   xyz  "));
        assert_eq!(bearer_token(&headers).as_deref(), Some("xyz"));

        // 只有 scheme 没有令牌：仍然走令牌鉴权（随后 401），不回退 Cookie。
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer"));
        assert_eq!(bearer_token(&headers).as_deref(), Some(""));

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert!(bearer_token(&headers).is_none());

        assert!(bearer_token(&HeaderMap::new()).is_none());
    }

    #[tokio::test]
    async fn token_auth_intersects_user_permissions_with_scopes() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "ci", "CI", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let scopes = vec!["skill:read".to_string(), "skill:write".to_string()];
        let (token, plaintext) = crate::tokens::create(
            &state.store,
            DEFAULT_TENANT,
            &user.id,
            "CI 令牌",
            &scopes,
            None,
        )
        .await
        .expect("token");

        let auth = current_auth(&state, &bearer_headers(&plaintext))
            .await
            .expect("auth");
        assert_eq!(auth.via_token.as_deref(), Some(token.id.as_str()));
        assert!(auth.has("skill:read"));
        assert!(auth.has("skill:write"));
        assert!(!auth.has("user:read"), "scope 之外的权限不能带出去");
        assert!(!auth.has("skill:publish"), "scope 之外的权限不能带出去");
        assert!(auth.is_super_admin(), "角色沿用用户角色");
    }

    #[tokio::test]
    async fn invalid_token_is_unauthorized() {
        let state = state().await;
        let headers = bearer_headers("ptr_admin_not-a-real-token");
        assert!(matches!(
            current_auth(&state, &headers).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn revoked_token_is_unauthorized_after_cache_invalidation() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "ci2", "CI", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let (token, plaintext) = crate::tokens::create(
            &state.store,
            DEFAULT_TENANT,
            &user.id,
            "t",
            &["skill:read".to_string()],
            None,
        )
        .await
        .expect("token");

        // 先走一遍缓存。
        current_auth(&state, &bearer_headers(&plaintext))
            .await
            .expect("auth");
        crate::tokens::revoke(&state.store, DEFAULT_TENANT, &user.id, &token.id)
            .await
            .expect("revoke");
        state.auth_cache.invalidate_user(&user.id);

        assert!(matches!(
            current_auth(&state, &bearer_headers(&plaintext))
                .await
                .unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn expired_token_is_unauthorized() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "ci3", "CI", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let (_token, plaintext) = crate::tokens::create(
            &state.store,
            DEFAULT_TENANT,
            &user.id,
            "expired",
            &["skill:read".to_string()],
            Some(crate::db::now_ts() - 1),
        )
        .await
        .expect("token");

        assert!(matches!(
            current_auth(&state, &bearer_headers(&plaintext))
                .await
                .unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn disabled_user_token_is_unauthorized() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "ci4", "CI", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let (_token, plaintext) = crate::tokens::create(
            &state.store,
            DEFAULT_TENANT,
            &user.id,
            "t",
            &["skill:read".to_string()],
            None,
        )
        .await
        .expect("token");
        users::set_status(&state.store, &user.id, users::STATUS_DISABLED)
            .await
            .expect("disable");

        assert!(matches!(
            current_auth(&state, &bearer_headers(&plaintext))
                .await
                .unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    /// 平台 OAuth access token（`kind = access`）可以直接作为 Bearer 调管理端：
    /// 复用同一套平台登录态，不再要求用户创建 `ptr_admin_…` 令牌。
    #[tokio::test]
    async fn platform_access_token_resolves_admin_permissions() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "pt", "平台管理员", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let access = sessions::create(&state.store, &user.id, sessions::KIND_ACCESS, 3600)
            .await
            .expect("session");

        let auth = current_auth(&state, &bearer_headers(&access))
            .await
            .expect("platform access token should authenticate");
        assert_eq!(auth.user.id, user.id);
        assert!(auth.is_super_admin());
        assert!(auth.has("user:write"));
        assert_eq!(
            auth.via_token.as_deref(),
            Some(PLATFORM_ACCESS_VIA_TOKEN),
            "平台 access token 是 Bearer 凭据，不能绕过令牌管理限制"
        );
    }

    /// 没有管理端角色的平台用户：身份成立但权限为空，后续 `require(…)` 403。
    #[tokio::test]
    async fn platform_access_token_without_admin_role_has_no_permissions() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "plain", "普通用户", "pw-123456")
            .await
            .expect("user");
        let access = sessions::create(&state.store, &user.id, sessions::KIND_ACCESS, 3600)
            .await
            .expect("session");

        let auth = current_auth(&state, &bearer_headers(&access))
            .await
            .expect("active user with platform access token");
        assert_eq!(auth.user.id, user.id);
        assert!(auth.permissions.is_empty(), "无管理端角色时权限集合为空");
        assert!(matches!(
            auth.require("user:read").unwrap_err(),
            ApiError::Forbidden(_)
        ));
    }

    /// 刷新令牌 / 网页会话不能当 Bearer 调管理端（只认 `kind = access`）。
    #[tokio::test]
    async fn non_access_session_as_bearer_is_unauthorized() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "pt2", "U", "pw-123456")
            .await
            .expect("user");
        for kind in [sessions::KIND_REFRESH, sessions::KIND_ADMIN, sessions::KIND_MEMBER] {
            let token = sessions::create(&state.store, &user.id, kind, 3600)
                .await
                .expect("session");
            assert!(
                matches!(
                    current_auth(&state, &bearer_headers(&token))
                        .await
                        .unwrap_err(),
                    ApiError::Unauthorized
                ),
                "kind={kind} 不能作为 Bearer 通过"
            );
        }
    }

    /// 平台 access token 对应的账号被停用后必须 401。
    #[tokio::test]
    async fn disabled_user_platform_access_token_is_unauthorized() {
        let state = state().await;
        let user = users::create(&state.store, DEFAULT_TENANT, "pt3", "U", "pw-123456")
            .await
            .expect("user");
        rbac::assign_role(&state.store, DEFAULT_TENANT, &user.id, rbac::SUPER_ADMIN)
            .await
            .expect("role");
        let access = sessions::create(&state.store, &user.id, sessions::KIND_ACCESS, 3600)
            .await
            .expect("session");
        users::set_status(&state.store, &user.id, users::STATUS_DISABLED)
            .await
            .expect("disable");

        assert!(matches!(
            current_auth(&state, &bearer_headers(&access))
                .await
                .unwrap_err(),
            ApiError::Unauthorized
        ));
    }
}

