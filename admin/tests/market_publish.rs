//! 一键发布端到端：用 API 令牌（Bearer）通过 multipart 发布技能与插件。

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use pointer_admin::config::AdminConfig;
use pointer_admin::db::AdminStore;
use pointer_admin::http;
use pointer_admin::rbac;
use pointer_admin::schema::DEFAULT_TENANT;
use pointer_admin::state::{AppState, Shared};
use pointer_admin::tokens;
use pointer_admin::users;
use pointer_admin::versions;
use tower::ServiceExt;

async fn state() -> Shared {
    let store = AdminStore::connect_in_memory().await.expect("store");
    let mut config = AdminConfig::default();
    config.data_dir = versions::temp_data_dir("market-http");
    AppState::new(store, config)
}

fn app(state: Shared) -> Router {
    http::router(state.clone()).with_state(state)
}

/// 建超管 + 全 scope 令牌，返回明文。
async fn bearer_token(state: &Shared) -> String {
    rbac::seed_builtin_roles(&state.store, DEFAULT_TENANT)
        .await
        .expect("seed");
    let user = users::create(&state.store, DEFAULT_TENANT, "ci", "CI", "pw-123456")
        .await
        .expect("user");
    rbac::replace_roles(&state.store, DEFAULT_TENANT, &user.id, &[rbac::SUPER_ADMIN])
        .await
        .expect("role");
    let scopes: Vec<String> = tokens::ALLOWED_SCOPES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let (_token, plaintext) = tokens::create(
        &state.store,
        DEFAULT_TENANT,
        &user.id,
        "CI 发布",
        &scopes,
        None,
    )
    .await
    .expect("token");
    plaintext
}

fn multipart_body(boundary: &str, fields: &[(&str, &str)], file: (&str, &str, &[u8])) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    let (name, filename, bytes) = file;
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

async fn publish(
    app: &Router,
    token: &str,
    fields: &[(&str, &str)],
    file: (&str, &str, &[u8]),
) -> (StatusCode, String) {
    let boundary = "----pointertestboundary";
    let body = multipart_body(boundary, fields, file);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/admin/market/publish")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn token_can_publish_skill_and_plugin_over_multipart() {
    let state = state().await;
    let token = bearer_token(&state).await;
    let app = app(state);

    let skill_zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);
    let (status, body) = publish(
        &app,
        &token,
        &[
            ("kind", "skill"),
            ("slug", "travel"),
            ("version", "1.0.0"),
            ("name", "差旅助手"),
            ("description", "订机票酒店"),
        ],
        ("package", "travel.zip", &skill_zip),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "技能发布失败：{body}");
    assert!(body.contains("\"ok\":true"), "{body}");
    assert!(body.contains("\"created\":true"), "{body}");
    assert!(body.contains("\"enabled\":true"), "{body}");
    assert!(body.contains("\"version\":\"1.0.0\""), "{body}");

    // 同 slug 再发新版本，文件字段用别名 `file`。
    let (status, body) = publish(
        &app,
        &token,
        &[("kind", "skill"), ("slug", "travel"), ("version", "1.1.0")],
        ("file", "travel.zip", &skill_zip),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同 slug 新版本失败：{body}");
    assert!(body.contains("\"created\":false"), "{body}");
    assert!(body.contains("\"version\":\"1.1.0\""), "{body}");

    let plugin_zip = versions::build_zip_with_entries(&[(
        "pointer-plugin.toml",
        "[plugin]\nid = \"com.example.demo\"\nname = \"示例\"\nversion = \"1.0.0\"\n",
    )]);
    let (status, body) = publish(
        &app,
        &token,
        &[
            ("kind", "plugin"),
            ("slug", "demo"),
            ("version", "1.0.0"),
            ("visibility", "none"),
        ],
        ("package", "demo.zip", &plugin_zip),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "插件发布失败：{body}");
    assert!(body.contains("\"created\":true"), "{body}");
    assert!(body.contains("\"kind\":\"plugin\""), "{body}");
}

#[tokio::test]
async fn token_can_publish_connector_over_multipart() {
    let state = state().await;
    let token = bearer_token(&state).await;
    let app = app(state);

    let connector_zip = versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
    let (status, body) = publish(
        &app,
        &token,
        &[
            ("kind", "connector"),
            ("slug", "feishu"),
            ("version", "1.0.0"),
            ("name", "飞书"),
        ],
        ("package", "feishu.zip", &connector_zip),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "连接器发布失败：{body}");
    assert!(body.contains("\"kind\":\"connector\""), "{body}");
    assert!(body.contains("\"enabled\":true"), "{body}");

    // 根目录没有 mcp.json / cli.json → 400
    let bad_zip = versions::build_zip_with_entries(&[("readme.md", "hi")]);
    let (status, body) = publish(
        &app,
        &token,
        &[("kind", "connector"), ("slug", "bad"), ("version", "1.0.0")],
        ("package", "bad.zip", &bad_zip),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn bearer_token_still_rejected_on_token_management() {
    let state = state().await;
    let token = bearer_token(&state).await;
    let app = app(state);

    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/admin/tokens")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn publish_rejects_bad_bearer_and_missing_fields() {
    let state = state().await;
    let token = bearer_token(&state).await;
    let app = app(state);
    let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

    // 无效令牌 → 401
    let (status, _) = publish(
        &app,
        "ptr_admin_invalid",
        &[("kind", "skill"), ("slug", "x"), ("version", "1.0.0")],
        ("package", "x.zip", &zip),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 缺 slug → 400
    let (status, body) = publish(
        &app,
        &token,
        &[("kind", "skill"), ("version", "1.0.0")],
        ("package", "x.zip", &zip),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 缺包体 → 400
    let boundary = "----pointertestboundary";
    let mut no_file = Vec::new();
    for (name, value) in [("kind", "skill"), ("slug", "x"), ("version", "1.0.0")] {
        no_file.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    no_file.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/admin/market/publish")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(no_file))
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
