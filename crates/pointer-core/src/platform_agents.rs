//! 控制面账户信息客户端（桌面 Bearer 鉴权）。
//!
//! 云主机商城（`/api/shop/*`、`/api/agents/*`）已下线，这里只保留
//! `/auth/me` —— 余额条与额度门禁依赖它。

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::platform_auth::PlatformAuthManager;

const HTTP_TIMEOUT_SEC: u64 = 60;

async fn parse_error(resp: reqwest::Response) -> anyhow::Error {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("detail").and_then(|d| d.as_str().map(str::to_string)))
        .unwrap_or_else(|| text.trim().to_string());
    anyhow!("HTTP {status}: {detail}")
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(HTTP_TIMEOUT_SEC))
        .build()
        .context("build platform http client")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PlatformMe {
    pub balance_yuan: String,
    /// 可选展示名。**必须 `default`**：控制面早期版本不返回这个键，
    /// 缺键会让整条响应反序列化失败，余额条退回「--」。
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub token_quota_exhausted: bool,
}

pub async fn fetch_platform_me(auth: &PlatformAuthManager) -> Result<PlatformMe> {
    let url = format!("{}/auth/me", auth.request_base().trim_end_matches('/'));
    let client = http_client()?;
    // 401 只说明本地这份 token 被平台判失效：先刷新再重试一次，
    // 不要把「token 过期」当成会话失效直接抛给前端。
    let resp = auth
        .with_token_retry(|token| {
            let client = client.clone();
            let url = url.clone();
            async move {
                client
                    .get(&url)
                    .header("Authorization", format!("Bearer {token}"))
                    .send()
                    .await
                    .with_context(|| format!("GET {url}"))
            }
        })
        .await?;
    if !resp.status().is_success() {
        return Err(parse_error(resp).await);
    }
    resp.json().await.context("parse /auth/me")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform_auth::{PlatformSession, PlatformUserSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// `set_session` / 刷新会写 auth.dat，必须落在临时 app data 目录。
    /// 退出（含 panic）必须清掉这个进程级覆盖，否则残留的已删除目录会
    /// 拖垮其它并发用例。
    struct AppData {
        _guard: std::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
    }

    impl Drop for AppData {
        fn drop(&mut self) {
            crate::storage::clear_test_app_data_dir();
        }
    }

    fn isolated_app_data() -> AppData {
        let guard = crate::storage::test_app_data_dir_lock();
        let tmp = tempfile::tempdir().expect("tempdir");
        crate::storage::set_test_app_data_dir(tmp.path().to_path_buf());
        AppData {
            _guard: guard,
            _tmp: tmp,
        }
    }

    fn manager_against(server: &MockServer) -> PlatformAuthManager {
        let auth = PlatformAuthManager::new();
        auth.set_request_base_for_test(server.uri());
        auth
    }

    fn session_with(access_token: &str, refresh_token: &str) -> PlatformSession {
        PlatformSession {
            access_token: access_token.to_string(),
            refresh_token: refresh_token.to_string(),
            expires_at: chrono::Utc::now().timestamp() + 3600,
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

    fn me_body() -> serde_json::Value {
        serde_json::json!({
            "balance_yuan": "12.34",
            "nickname": "tester",
            "token_quota_exhausted": false
        })
    }

    fn token_endpoint_calls(requests: &[wiremock::Request]) -> usize {
        requests
            .iter()
            .filter(|r| r.url.path() == "/auth/app/token")
            .count()
    }

    /// 余额条 `/auth/me`：401 先刷新再重试一次，不该直接报登录失效。
    #[tokio::test]
    async fn fetch_platform_me_refreshes_once_on_401() {
        let _app_data = isolated_app_data();
        let server = MockServer::start().await;
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();

        Mock::given(method("GET"))
            .and(path("/auth/me"))
            .and(header("authorization", "Bearer stale-token"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/me"))
            .and(header("authorization", "Bearer fresh-token"))
            .respond_with(move |_: &wiremock::Request| {
                counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(me_body())
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/app/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "fresh-token",
                "refresh_token": "refresh-token-2",
                "expires_in": 3600,
                "agent_id": "agent-1",
                "user": { "id": "test-user" }
            })))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_session(session_with("stale-token", "refresh-token-1"));

        let me = fetch_platform_me(&auth)
            .await
            .expect("401 应被刷新重试吞掉");

        assert_eq!(me.balance_yuan, "12.34");
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "只重试一次");
        assert!(auth.session_view().logged_in, "401 不该清会话");
        assert_eq!(auth.access_token().as_deref(), Some("fresh-token"));

        let requests = server.received_requests().await.unwrap_or_default();
        assert_eq!(token_endpoint_calls(&requests), 1, "刷新只发生一次");
    }

    /// 刷新也被拒：错误文案仍是前端认得的 `platform_token_expired`。
    #[tokio::test]
    async fn fetch_platform_me_surfaces_expired_contract_when_refresh_is_rejected() {
        let _app_data = isolated_app_data();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/me"))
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
        auth.set_session(session_with("stale-token", "dead-refresh"));

        let err = fetch_platform_me(&auth)
            .await
            .expect_err("刷新也被拒时必须报错");
        assert!(
            err.to_string().contains("platform_token_expired"),
            "前端按这个文案映射登录失效：{err:#}"
        );
        assert!(!auth.session_view().logged_in);
    }

    /// 稳态零网络：token 还有余量时不发刷新请求。
    #[tokio::test]
    async fn fetch_platform_me_does_not_refresh_with_a_valid_token() {
        let _app_data = isolated_app_data();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/auth/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(me_body()))
            .mount(&server)
            .await;

        let auth = manager_against(&server);
        auth.set_session(session_with("good-token", "refresh-token-1"));

        fetch_platform_me(&auth).await.expect("有效 token 直接 200");

        let requests = server.received_requests().await.unwrap_or_default();
        assert_eq!(
            token_endpoint_calls(&requests),
            0,
            "有余量时不该发刷新请求"
        );
    }
}
