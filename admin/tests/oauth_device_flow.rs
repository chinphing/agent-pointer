//! 设备授权（`pointer-admin-connector`）端到端：发码 → 页面登录 → 允许/拒绝 → 换 token → 刷新。
//!
//! 内联授权页不依赖 admin 前端构建，所以这里用真实路由 + 表单提交走完整链路。

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use pointer_admin::app;
use pointer_admin::config::AdminConfig;
use pointer_admin::db::AdminStore;
use pointer_admin::oauth::clients;
use pointer_admin::schema::DEFAULT_TENANT;
use pointer_admin::sessions;
use pointer_admin::state::{AppState, Shared};
use pointer_admin::users;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSWORD: &str = "pw-123456";
const CONNECTOR: &str = "pointer-admin-connector";

async fn state(captcha_required: bool) -> Shared {
    let store = AdminStore::connect_in_memory().await.expect("store");
    let config = AdminConfig {
        oauth_secret: Some("test-oauth-secret".to_string()),
        captcha_required,
        ..Default::default()
    };
    let state = AppState::new(store, config);
    clients::upsert(
        &state.store,
        clients::CLIENT_CONNECTOR,
        "",
        clients::KIND_CONNECTOR,
        &[],
    )
    .await
    .expect("register connector client");
    state
}

async fn create_user(state: &Shared, username: &str) -> String {
    users::create(&state.store, DEFAULT_TENANT, username, "测试员工", PASSWORD)
        .await
        .expect("create user")
        .id
}

fn urlencode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("响应不是 JSON（{e}）：{}", self.body))
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let resp = app.clone().oneshot(req).await.expect("response");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 512 * 1024)
        .await
        .expect("body");
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).to_string(),
    }
}

async fn get(app: &Router, uri: &str, cookie: Option<&str>) -> Resp {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    send(app, builder.body(Body::empty()).expect("request")).await
}

async fn post_json(app: &Router, uri: &str, body: &Value) -> Resp {
    send(
        app,
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request"),
    )
    .await
}

async fn post_form(
    app: &Router,
    uri: &str,
    form: &[(&str, &str)],
    cookie: Option<&str>,
) -> Resp {
    let body = form
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/x-www-form-urlencoded");
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    send(app, builder.body(Body::from(body)).expect("request")).await
}

async fn request_device_code(app: &Router) -> (String, String) {
    let resp = post_json(
        app,
        "/oauth/device/code",
        &json!({ "client_id": CONNECTOR, "scope": "admin" }),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "body={}", resp.body);
    let v = resp.json();
    (
        v["device_code"].as_str().expect("device_code").to_string(),
        v["user_code"].as_str().expect("user_code").to_string(),
    )
}

#[tokio::test]
async fn device_code_endpoint_returns_verification_uris() {
    let state = state(false).await;
    let router = app::build_app(state);

    let resp = send(
        &router,
        Request::builder()
            .method("POST")
            .uri("/oauth/device/code")
            .header("content-type", "application/json")
            .header("host", "admin.example.com")
            .body(Body::from(
                json!({ "client_id": CONNECTOR, "scope": "admin" }).to_string(),
            ))
            .expect("request"),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "body={}", resp.body);
    let v = resp.json();
    assert!(
        v["device_code"].as_str().is_some_and(|s| s.len() == 64),
        "device_code 应是 32 字节十六进制"
    );
    let user_code = v["user_code"].as_str().expect("user_code");
    assert!(user_code.contains('-'), "user_code={user_code}");
    assert_eq!(v["verification_uri"], "http://admin.example.com/oauth/device");
    assert_eq!(
        v["verification_uri_complete"],
        format!("http://admin.example.com/oauth/device?user_code={user_code}")
    );
    assert_eq!(v["expires_in"], 600);
    assert_eq!(v["interval"], 5);
}

#[tokio::test]
async fn device_code_endpoint_only_accepts_connector_clients() {
    let state = state(false).await;
    clients::upsert(
        &state.store,
        clients::CLIENT_SERVER,
        "s",
        clients::KIND_SERVER,
        &[],
    )
    .await
    .expect("register server");
    let router = app::build_app(state);

    for client_id in ["pointer-server", "unknown", ""] {
        let resp = post_json(
            &router,
            "/oauth/device/code",
            &json!({ "client_id": client_id, "scope": "admin" }),
        )
        .await;
        assert_eq!(
            resp.status,
            StatusCode::BAD_REQUEST,
            "client_id={client_id} body={}",
            resp.body
        );
        assert_eq!(resp.json()["error"], "invalid_client");
    }
}

#[tokio::test]
async fn anonymous_device_page_shows_login_form() {
    let state = state(false).await;
    let router = app::build_app(state);
    let (_, user_code) = request_device_code(&router).await;

    let page = get(&router, &format!("/oauth/device?user_code={user_code}"), None).await;
    assert_eq!(page.status, StatusCode::OK, "body={}", page.body);
    assert!(page.body.contains("Pointer Admin 连接器 请求访问管理端"));
    assert!(page.body.contains("name=\"username\""), "应有账号输入框");
    assert!(page.body.contains("name=\"password\""), "应有密码输入框");
    assert!(
        !page.body.contains("name=\"captcha\""),
        "关闭验证码时不该出现验证码框"
    );
}

#[tokio::test]
async fn login_approve_token_and_refresh_end_to_end() {
    let state = state(false).await;
    create_user(&state, "alice").await;
    let router = app::build_app(state.clone());
    let (device_code, user_code) = request_device_code(&router).await;

    // 1) 登录：设置 admin 会话 Cookie 并跳回授权页。
    let login = post_form(
        &router,
        "/oauth/device/login",
        &[
            ("user_code", user_code.as_str()),
            ("username", "alice"),
            ("password", PASSWORD),
        ],
        None,
    )
    .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER, "body={}", login.body);
    assert_eq!(
        login.header("location").as_deref(),
        Some(format!("/oauth/device?user_code={user_code}").as_str())
    );
    let set_cookie = login.header("set-cookie").expect("set-cookie");
    let cookie = set_cookie.split(';').next().expect("cookie pair").to_string();
    assert!(cookie.starts_with("pointer_admin_session="), "cookie={cookie}");

    // 2) 已登录：确认页展示客户端名称与允许 / 拒绝按钮。
    let confirm = get(
        &router,
        &format!("/oauth/device?user_code={user_code}"),
        Some(&cookie),
    )
    .await;
    assert_eq!(confirm.status, StatusCode::OK, "body={}", confirm.body);
    assert!(confirm.body.contains("Pointer Admin 连接器 请求访问管理端"));
    assert!(confirm.body.contains("value=\"allow\""), "body={}", confirm.body);
    assert!(confirm.body.contains("value=\"deny\""), "body={}", confirm.body);
    assert!(confirm.body.contains("alice"), "应显示当前账号");

    // 3) 还没点允许：轮询返回 authorization_pending。
    let pending = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "client_id": CONNECTOR, "device_code": device_code }),
    )
    .await;
    assert_eq!(pending.status, StatusCode::BAD_REQUEST);
    assert_eq!(pending.json()["error"], "authorization_pending");

    // 4) 点「允许」。
    let allow = post_form(
        &router,
        "/oauth/device/decision",
        &[("user_code", user_code.as_str()), ("decision", "allow")],
        Some(&cookie),
    )
    .await;
    assert_eq!(allow.status, StatusCode::OK, "body={}", allow.body);
    assert!(allow.body.contains("已允许"), "body={}", allow.body);

    // 5) 换 token。
    let token = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "client_id": CONNECTOR, "device_code": device_code }),
    )
    .await;
    assert_eq!(token.status, StatusCode::OK, "body={}", token.body);
    let payload = token.json();
    let access = payload["access_token"]
        .as_str()
        .expect("access_token")
        .to_string();
    let refresh = payload["refresh_token"]
        .as_str()
        .expect("refresh_token")
        .to_string();
    assert_eq!(payload["token_type"], "Bearer");
    assert!(payload["expires_in"].as_i64().is_some_and(|n| n > 0));
    assert_eq!(payload["user"]["nickname"], "测试员工");
    assert_ne!(access, refresh);

    // 6) 同一个 device_code 不能换第二次。
    let replay = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "client_id": CONNECTOR, "device_code": device_code }),
    )
    .await;
    assert_eq!(replay.status, StatusCode::BAD_REQUEST);
    assert_eq!(replay.json()["error"], "invalid_grant");

    // 7) 换到的 access token 可以直接当 Bearer 调管理端接口。
    let me = send(
        &router,
        Request::builder()
            .method("GET")
            .uri("/api/admin/me")
            .header("authorization", format!("Bearer {access}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(me.status, StatusCode::OK, "body={}", me.body);
    assert_eq!(me.json()["user"]["username"], "alice");

    // 8) refresh_token 刷新：新 access、refresh 不轮换。
    let refreshed = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "grant_type": "refresh_token", "refresh_token": refresh }),
    )
    .await;
    assert_eq!(refreshed.status, StatusCode::OK, "body={}", refreshed.body);
    let refreshed_json = refreshed.json();
    let new_access = refreshed_json["access_token"]
        .as_str()
        .expect("new access_token")
        .to_string();
    assert_ne!(new_access, access);
    assert_eq!(refreshed_json["token_type"], "Bearer");
    assert_eq!(refreshed_json["refresh_token"], refresh);

    // 9) 无效 refresh_token → invalid_grant。
    let bad_refresh = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "grant_type": "refresh_token", "refresh_token": "not-a-token" }),
    )
    .await;
    assert_eq!(bad_refresh.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_refresh.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn deny_marks_code_denied_and_token_returns_access_denied() {
    let state = state(false).await;
    let uid = create_user(&state, "bob").await;
    let session = sessions::create(&state.store, &uid, sessions::KIND_ADMIN, 3600)
        .await
        .expect("session");
    let cookie = format!("{}={}", state.config.cookie_name, session);
    let router = app::build_app(state);
    let (device_code, user_code) = request_device_code(&router).await;

    let deny = post_form(
        &router,
        "/oauth/device/decision",
        &[("user_code", user_code.as_str()), ("decision", "deny")],
        Some(&cookie),
    )
    .await;
    assert_eq!(deny.status, StatusCode::OK, "body={}", deny.body);
    assert!(deny.body.contains("已拒绝"), "body={}", deny.body);

    let token = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "client_id": CONNECTOR, "device_code": device_code }),
    )
    .await;
    assert_eq!(token.status, StatusCode::BAD_REQUEST);
    assert_eq!(token.json()["error"], "access_denied");
}

#[tokio::test]
async fn decision_without_session_redirects_to_device_page() {
    let state = state(false).await;
    let router = app::build_app(state);
    let (_, user_code) = request_device_code(&router).await;

    let resp = post_form(
        &router,
        "/oauth/device/decision",
        &[("user_code", user_code.as_str()), ("decision", "allow")],
        None,
    )
    .await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER);
    assert_eq!(
        resp.header("location").as_deref(),
        Some(format!("/oauth/device?user_code={user_code}").as_str())
    );
}

#[tokio::test]
async fn wrong_password_stays_on_login_page_without_cookie() {
    let state = state(false).await;
    create_user(&state, "carol").await;
    let router = app::build_app(state);
    let (_, user_code) = request_device_code(&router).await;

    let login = post_form(
        &router,
        "/oauth/device/login",
        &[
            ("user_code", user_code.as_str()),
            ("username", "carol"),
            ("password", "wrong-password"),
        ],
        None,
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "body={}", login.body);
    assert!(login.body.contains("账号或密码错误"));
    assert!(login.header("set-cookie").is_none(), "失败不能下发会话 Cookie");
}

#[tokio::test]
async fn captcha_required_page_shows_captcha_and_rejects_missing_answer() {
    let state = state(true).await;
    create_user(&state, "dave").await;
    let router = app::build_app(state);
    let (_, user_code) = request_device_code(&router).await;

    let page = get(&router, &format!("/oauth/device?user_code={user_code}"), None).await;
    assert_eq!(page.status, StatusCode::OK, "body={}", page.body);
    assert!(page.body.contains("name=\"captcha\""), "开启验证码时必须渲染验证码");
    assert!(page.body.contains("data:image/png;base64,"));

    let login = post_form(
        &router,
        "/oauth/device/login",
        &[
            ("user_code", user_code.as_str()),
            ("username", "dave"),
            ("password", PASSWORD),
        ],
        None,
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "body={}", login.body);
    assert!(login.body.contains("验证码不正确或已过期"));
    assert!(login.header("set-cookie").is_none());
}

#[tokio::test]
async fn unknown_or_missing_user_code_shows_entry_form() {
    let state = state(false).await;
    let router = app::build_app(state);

    let bad = get(&router, "/oauth/device?user_code=NOPE-NOPE", None).await;
    assert_eq!(bad.status, StatusCode::OK, "body={}", bad.body);
    assert!(bad.body.contains("设备码无效"));

    let empty = get(&router, "/oauth/device", None).await;
    assert_eq!(empty.status, StatusCode::OK, "body={}", empty.body);
    assert!(empty.body.contains("name=\"user_code\""));
    assert!(empty.body.contains("Pointer Admin 连接器 请求访问管理端"));
}

#[tokio::test]
async fn device_endpoints_return_503_when_oauth_is_not_configured() {
    let store = AdminStore::connect_in_memory().await.expect("store");
    let router = app::build_app(AppState::new(store, AdminConfig::default()));

    let code = post_json(
        &router,
        "/oauth/device/code",
        &json!({ "client_id": CONNECTOR, "scope": "admin" }),
    )
    .await;
    assert_eq!(code.status, StatusCode::SERVICE_UNAVAILABLE);

    let page = get(&router, "/oauth/device?user_code=ABCD-EFGH", None).await;
    assert_eq!(page.status, StatusCode::SERVICE_UNAVAILABLE);

    let token = post_json(
        &router,
        "/oauth/device/token",
        &json!({ "client_id": CONNECTOR, "device_code": "x" }),
    )
    .await;
    assert_eq!(token.status, StatusCode::SERVICE_UNAVAILABLE);
}
