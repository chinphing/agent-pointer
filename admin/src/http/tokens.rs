//! API 令牌管理：创建 / 列表 / 吊销。
//!
//! 令牌只能通过 Cookie 会话管理：Bearer 凭据（`ptr_admin_…` 令牌或平台 OAuth
//! access token）调这三个接口一律 403（`via_token` 为 `Some`），避免泄露的凭据
//! 给自己续命或再签新令牌。

use axum::extract::{Path, State};
use axum::Extension;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audit::{self, AuditInput};
use crate::db::now_ts;
use crate::http::auth::AdminAuth;
use crate::http::error::{ApiError, ApiResult};
use crate::state::Shared;
use crate::tokens::{self, Token};

fn view(token: &Token) -> Value {
    json!({
        "id": token.id,
        "name": token.name,
        "prefix": token.token_prefix,
        "scopes": token.scopes,
        "createdAt": token.created_at,
        "expiresAt": token.expires_at,
        "lastUsedAt": token.last_used_at,
    })
}

fn reject_token_auth(auth: &AdminAuth) -> ApiResult<()> {
    if auth.via_token.is_some() {
        return Err(ApiError::Forbidden(
            "当前 Bearer 凭据不能管理 API 令牌，请使用网页登录会话".to_string(),
        ));
    }
    Ok(())
}

/// `GET /api/admin/tokens` —— 只列当前用户自己的令牌。
pub async fn list_tokens(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
) -> ApiResult<Json<Value>> {
    reject_token_auth(&auth)?;
    let items: Vec<Value> =
        tokens::list_for_user(&state.store, &state.config.tenant_id, &auth.user.id)
            .await?
            .iter()
            .map(view)
            .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Debug, Deserialize)]
pub struct CreateTokenBody {
    pub name: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// 缺省或 0 = 永不过期；否则 1..=3650 天。
    #[serde(default, rename = "expiresInDays", alias = "expires_in_days")]
    pub expires_in_days: Option<i64>,
}

/// `POST /api/admin/tokens` —— 创建令牌，明文只在这次响应里返回。
pub async fn create_token(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Json(body): Json<CreateTokenBody>,
) -> ApiResult<Json<Value>> {
    reject_token_auth(&auth)?;

    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("令牌名称不能为空".to_string()));
    }
    if name.chars().count() > 128 {
        return Err(ApiError::BadRequest(
            "令牌名称过长（最多 128 字符）".to_string(),
        ));
    }
    if body.scopes.is_empty() {
        return Err(ApiError::BadRequest("至少选择一个 scope".to_string()));
    }
    for raw in &body.scopes {
        let scope = raw.trim();
        if !tokens::ALLOWED_SCOPES.contains(&scope) {
            return Err(ApiError::BadRequest(format!("未知 scope：{scope}")));
        }
        if !auth.has(scope) {
            return Err(ApiError::Forbidden(format!("缺少权限：{scope}")));
        }
    }

    let expires_at = match body.expires_in_days {
        None | Some(0) => None,
        Some(days) if (1..=3650).contains(&days) => Some(now_ts() + days * 86_400),
        Some(days) => {
            return Err(ApiError::BadRequest(format!(
                "expiresInDays 必须在 1..=3650 之间，收到 {days}"
            )))
        }
    };

    let scopes: Vec<String> = body.scopes.iter().map(|s| s.trim().to_string()).collect();
    let (token, plaintext) = tokens::create(
        &state.store,
        &state.config.tenant_id,
        &auth.user.id,
        name,
        &scopes,
        expires_at,
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let after = json!({
        "name": token.name,
        "prefix": token.token_prefix,
        "scopes": token.scopes,
        "expiresAt": token.expires_at,
    });
    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "token.create",
            target_type: "api_token",
            target_id: &token.id,
            before_json: None,
            after_json: Some(&after.to_string()),
        },
    )
    .await?;

    Ok(Json(json!({ "item": view(&token), "token": plaintext })))
}

/// `DELETE /api/admin/tokens/:id` —— 只能吊销自己的令牌。
pub async fn revoke_token(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    reject_token_auth(&auth)?;

    let removed = tokens::revoke(&state.store, &state.config.tenant_id, &auth.user.id, &id).await?;
    if !removed {
        return Err(ApiError::NotFound("令牌不存在".to_string()));
    }

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "token.revoke",
            target_type: "api_token",
            target_id: &id,
            before_json: None,
            after_json: None,
        },
    )
    .await?;

    // 缓存里的鉴权结果按 token 缓存，吊销后立刻清掉该用户所有条目。
    state.auth_cache.invalidate_user(&auth.user.id);
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdminConfig;
    use crate::db::AdminStore;
    use crate::http;
    use crate::rbac;
    use crate::schema::DEFAULT_TENANT;
    use crate::sessions;
    use crate::state::AppState;
    use crate::users;
    use axum::body::Body;
    use axum::http::{header, Method, Request, StatusCode};
    use axum::Router;
    use tower::ServiceExt;

    async fn state() -> Shared {
        let store = AdminStore::connect_in_memory().await.expect("store");
        AppState::new(store, AdminConfig::default())
    }

    fn app(state: Shared) -> Router {
        http::router(state.clone()).with_state(state)
    }

    async fn send_json(
        app: &Router,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
        body: &str,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(value) = cookie {
            req = req.header(header::COOKIE, value);
        }
        if let Some(value) = bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {value}"));
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).expect("request"))
            .await
            .expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(value) = cookie {
            req = req.header(header::COOKIE, value);
        }
        if let Some(value) = bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {value}"));
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::empty()).expect("request"))
            .await
            .expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    async fn super_admin(state: &Shared) -> (String, String) {
        rbac::seed_builtin_roles(&state.store, DEFAULT_TENANT)
            .await
            .expect("seed");
        let user = users::create(&state.store, DEFAULT_TENANT, "root", "超管", "pw-123456")
            .await
            .expect("user");
        rbac::replace_roles(&state.store, DEFAULT_TENANT, &user.id, &[rbac::SUPER_ADMIN])
            .await
            .expect("role");
        let session = sessions::create(&state.store, &user.id, sessions::KIND_ADMIN, 3600)
            .await
            .expect("session");
        (user.id, format!("{}={}", state.config.cookie_name, session))
    }

    async fn cookie_with_perms(state: &Shared, username: &str, perms: &[&str]) -> String {
        rbac::seed_builtin_roles(&state.store, DEFAULT_TENANT)
            .await
            .expect("seed");
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            username,
            username,
            "pw-123456",
        )
        .await
        .expect("user");
        let role_key = format!("{username}_role");
        let role_id = rbac::ensure_role(&state.store, DEFAULT_TENANT, &role_key, &role_key, false)
            .await
            .expect("role");
        let perms: Vec<String> = perms.iter().map(|p| (*p).to_string()).collect();
        rbac::replace_role_permissions(&state.store, &role_id, &perms)
            .await
            .expect("perms");
        rbac::replace_roles(&state.store, DEFAULT_TENANT, &user.id, &[role_key.as_str()])
            .await
            .expect("assign");
        let session = sessions::create(&state.store, &user.id, sessions::KIND_ADMIN, 3600)
            .await
            .expect("session");
        format!("{}={}", state.config.cookie_name, session)
    }

    #[tokio::test]
    async fn create_list_and_revoke_own_token() {
        let state = state().await;
        let (_uid, cookie) = super_admin(&state).await;
        let app = app(state);

        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"CI 发布","scopes":["skill:write","skill:publish"],"expiresInDays":30}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "创建令牌失败：{body}");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        let plaintext = parsed["token"].as_str().expect("token");
        assert!(plaintext.starts_with(tokens::TOKEN_PREFIX));
        assert_eq!(parsed["item"]["name"], "CI 发布");
        assert_eq!(
            parsed["item"]["prefix"].as_str().expect("prefix"),
            &plaintext[..tokens::TOKEN_PREFIX.len() + 6]
        );
        assert!(parsed["item"]["expiresAt"].as_i64().is_some());
        let token_id = parsed["item"]["id"].as_str().expect("id").to_string();

        let (status, body) =
            send(&app, Method::GET, "/api/admin/tokens", Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "列表失败：{body}");
        assert!(body.contains("CI 发布"));
        assert!(!body.contains(plaintext), "列表不能泄露明文");
        assert!(!body.contains("tokenHash"));

        let (status, body) = send(
            &app,
            Method::DELETE,
            &format!("/api/admin/tokens/{token_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "吊销失败：{body}");
        assert!(body.contains("\"ok\":true"));

        let (status, _) = send(
            &app,
            Method::DELETE,
            &format!("/api/admin/tokens/{token_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "重复吊销应 404");
    }

    #[tokio::test]
    async fn token_cannot_manage_tokens() {
        let state = state().await;
        let (_uid, cookie) = super_admin(&state).await;
        let app = app(state.clone());

        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"ci","scopes":["skill:write","skill:publish"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "创建令牌失败：{body}");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        let plaintext = parsed["token"].as_str().expect("token").to_string();
        let token_id = parsed["item"]["id"].as_str().expect("id").to_string();

        // 列表、创建、吊销三个接口都要拒绝 Bearer 令牌。
        let (status, _) = send(
            &app,
            Method::GET,
            "/api/admin/tokens",
            None,
            Some(&plaintext),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            None,
            Some(&plaintext),
            r#"{"name":"again","scopes":["skill:write"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = send(
            &app,
            Method::DELETE,
            &format!("/api/admin/tokens/{token_id}"),
            None,
            Some(&plaintext),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// 平台 OAuth access token 也是 Bearer 凭据：同样不能管理 `ptr_admin_…` 令牌，
    /// 而同一用户的网页 Cookie 会话仍可管理。
    #[tokio::test]
    async fn platform_access_token_cannot_manage_tokens() {
        let state = state().await;
        let (uid, cookie) = super_admin(&state).await;
        let app = app(state.clone());

        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"ci","scopes":["skill:write","skill:publish"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "Cookie 会话创建令牌失败：{body}");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        let token_id = parsed["item"]["id"].as_str().expect("id").to_string();

        // 同一用户的平台 access token（kind=access）。
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access session");

        for (method, path, body) in [
            (Method::GET, "/api/admin/tokens".to_string(), None),
            (
                Method::POST,
                "/api/admin/tokens".to_string(),
                Some(r#"{"name":"again","scopes":["skill:write"]}"#),
            ),
            (
                Method::DELETE,
                format!("/api/admin/tokens/{token_id}"),
                None,
            ),
        ] {
            let (status, text) = match body {
                Some(b) => send_json(&app, method.clone(), &path, None, Some(&access), b).await,
                None => send(&app, method.clone(), &path, None, Some(&access)).await,
            };
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "平台 access token 应 403：{method} {path} -> {text}"
            );
            assert!(
                text.contains("不能管理 API 令牌"),
                "拒绝文案应说明 Bearer 凭据不能管理令牌：{text}"
            );
        }

        // 网页 Cookie 会话仍可管理令牌。
        let (status, body) =
            send(&app, Method::GET, "/api/admin/tokens", Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "Cookie 会话应仍可列出令牌：{body}");
    }

    #[tokio::test]
    async fn create_rejects_unknown_and_missing_scopes() {
        let state = state().await;
        let cookie = cookie_with_perms(&state, "skill_writer", &["skill:write"]).await;
        let app = app(state);

        // 未知 scope → 400
        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"x","scopes":["user:read"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // 合法 scope 但用户没有该权限 → 403
        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"x","scopes":["skill:publish"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        // 空 scope → 400
        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"x","scopes":[]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // 自己有的 scope → 200
        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&cookie),
            None,
            r#"{"name":"ok","scopes":["skill:write"],"expires_in_days":0}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        assert!(parsed["item"]["expiresAt"].is_null(), "0 天 = 永不过期");
    }

    #[tokio::test]
    async fn cannot_revoke_someone_elses_token() {
        let state = state().await;
        let (_root_id, root_cookie) = super_admin(&state).await;
        let other_cookie = cookie_with_perms(&state, "other", &["skill:read"]).await;
        let app = app(state);

        let (status, body) = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            Some(&root_cookie),
            None,
            r#"{"name":"root","scopes":["skill:write"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let parsed: Value = serde_json::from_str(&body).expect("json");
        let token_id = parsed["item"]["id"].as_str().expect("id");

        let (status, _) = send(
            &app,
            Method::DELETE,
            &format!("/api/admin/tokens/{token_id}"),
            Some(&other_cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "不能吊销别人的令牌");
    }
}
