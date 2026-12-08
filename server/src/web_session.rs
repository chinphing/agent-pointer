//! Browser-scoped platform OAuth sessions for pointer-server (cookie `pointer_web_session`).

use axum::response::IntoResponse;
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, Request, StatusCode},
    middleware::Next,
    response::Response,
};
use parking_lot::RwLock;
use pointer_core::platform_auth::{PlatformAuthManager, PlatformLoginCredentials};
use pointer_core::web_request_auth::WebSessionAuthKind;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const WEB_SESSION_COOKIE: &str = "pointer_web_session";
const WEB_SESSION_MAX_AGE_SEC: u64 = 30 * 24 * 3600;

#[derive(Clone)]
pub struct WebSessionEntry {
    pub auth: Arc<PlatformAuthManager>,
    pub creds: PlatformLoginCredentials,
    pub kind: WebSessionAuthKind,
    created_at: Instant,
}

#[derive(Default)]
pub struct WebSessionStore {
    inner: RwLock<HashMap<String, WebSessionEntry>>,
}

impl WebSessionStore {
    pub fn insert(
        &self,
        auth: Arc<PlatformAuthManager>,
        creds: PlatformLoginCredentials,
        kind: WebSessionAuthKind,
    ) -> String {
        let id = random_session_id();
        self.inner.write().insert(
            id.clone(),
            WebSessionEntry {
                auth,
                creds,
                kind,
                created_at: Instant::now(),
            },
        );
        id
    }

    pub fn get(&self, session_id: &str) -> Option<WebSessionEntry> {
        let guard = self.inner.read();
        guard.get(session_id).cloned()
    }

    pub fn remove(&self, session_id: &str) {
        self.inner.write().remove(session_id);
    }

    pub fn update_creds(&self, session_id: &str, creds: PlatformLoginCredentials) {
        if let Some(entry) = self.inner.write().get_mut(session_id) {
            entry.creds = creds;
        }
    }

    /// Any active browser session (for webhook/cron on single-tenant cloud hosts).
    pub fn any_session_auth(&self) -> Option<pointer_core::web_request_auth::WebSessionAuth> {
        self.purge_expired();
        let guard = self.inner.read();
        guard
            .values()
            .next()
            .map(|entry| pointer_core::web_request_auth::WebSessionAuth {
                kind: entry.kind,
                auth: entry.auth.clone(),
                creds: entry.creds.clone(),
            })
    }

    pub fn purge_expired(&self) {
        let ttl = Duration::from_secs(WEB_SESSION_MAX_AGE_SEC);
        let now = Instant::now();
        self.inner
            .write()
            .retain(|_, entry| now.duration_since(entry.created_at) < ttl);
    }

    /// One proactive-refresh candidate per live session.
    ///
    /// Local (standalone password) sessions are flagged so the keeper never
    /// reaches for a control plane on their behalf.
    pub fn refresh_targets(&self) -> Vec<pointer_core::platform_auth::SessionRefreshTarget> {
        self.purge_expired();
        self.inner
            .read()
            .iter()
            .map(
                |(id, entry)| pointer_core::platform_auth::SessionRefreshTarget {
                    session_id: id.clone(),
                    auth: entry.auth.clone(),
                    local_session: entry.kind == WebSessionAuthKind::Local,
                },
            )
            .collect()
    }
}

/// Value of one cookie from the request headers.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    let prefix = format!("{name}=");
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix(&prefix) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub fn session_id_from_headers(headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, WEB_SESSION_COOKIE)
}

pub fn set_session_cookie(headers: &mut HeaderMap, session_id: &str, secure: bool) {
    let mut value = format!(
        "{WEB_SESSION_COOKIE}={session_id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={WEB_SESSION_MAX_AGE_SEC}"
    );
    if secure {
        value.push_str("; Secure");
    }
    if let Ok(hv) = axum::http::HeaderValue::from_str(&value) {
        headers.append(header::SET_COOKIE, hv);
    }
}

pub fn clear_session_cookie(headers: &mut HeaderMap, secure: bool) {
    let mut value = format!("{WEB_SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        value.push_str("; Secure");
    }
    if let Ok(hv) = axum::http::HeaderValue::from_str(&value) {
        headers.append(header::SET_COOKIE, hv);
    }
}

/// Resolve browser OAuth session from the cookie store (preferred over task-local capture).
pub fn lookup_session_auth(
    store: &WebSessionStore,
    headers: &HeaderMap,
) -> Option<pointer_core::web_request_auth::WebSessionAuth> {
    let session_id = session_id_from_headers(headers)?;
    let entry = store.get(&session_id)?;
    Some(pointer_core::web_request_auth::WebSessionAuth {
        kind: entry.kind,
        auth: entry.auth,
        creds: entry.creds,
    })
}

/// How often the keeper looks for browser sessions inside the refresh window.
pub const SESSION_KEEPER_INTERVAL_SEC: u64 = 60;

/// One keeper pass: renew the access token of every platform session that is
/// inside the expiry window and store its fresh credentials next to the session.
///
/// Returns how many sessions were renewed. A failed renewal is logged and the
/// session is left untouched — cleanup belongs to the request path's `401` retry,
/// so a control-plane outage never logs a browser out by itself.
pub async fn refresh_due_web_sessions(store: &WebSessionStore) -> usize {
    let refreshed = pointer_core::platform_auth::refresh_due_sessions(store.refresh_targets()).await;
    for (session_id, creds) in &refreshed {
        store.update_creds(session_id, creds.clone());
    }
    refreshed.len()
}

/// Background keeper: every [`SESSION_KEEPER_INTERVAL_SEC`], renew the access
/// tokens of live browser sessions before they lapse.
///
/// Platform access tokens live about an hour; without this, a browser that stays
/// open (no `POST /api/auth/refresh`) would start sending dead tokens and the
/// platform would answer `401` on every call.
pub fn spawn_session_keeper(store: Arc<WebSessionStore>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(SESSION_KEEPER_INTERVAL_SEC));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // `interval` fires its first tick immediately; drop it so startup work is
        // not queued behind a renewal burst.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let refreshed = refresh_due_web_sessions(&store).await;
            if refreshed > 0 {
                log::info!("web_session: keeper renewed {refreshed} session(s)");
            }
        }
    });
}

pub async fn web_session_middleware(
    State(store): State<Arc<WebSessionStore>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    store.purge_expired();
    let session_id = session_id_from_headers(req.headers());
    let Some(session_id) = session_id else {
        return next.run(req).await;
    };
    let Some(mut entry) = store.get(&session_id) else {
        return next.run(req).await;
    };
    if entry.kind == WebSessionAuthKind::Platform
        && pointer_core::server_access::access_restriction_enabled()
    {
        if let Some(uid) = entry.auth.platform_user_id() {
            if !pointer_core::server_access::is_user_allowed(&uid) {
                log::warn!("server_access: evicting browser session for user_id={uid}");
                store.remove(&session_id);
                let mut resp = (StatusCode::FORBIDDEN, "server_access_denied").into_response();
                clear_session_cookie(resp.headers_mut(), cookie_secure_from_env());
                return resp;
            }
        }
    }
    // Renew the platform access token before the request runs, mirroring the
    // desktop client's `require_logged_in` gate. `refresh_if_due` is a local check
    // in the steady state and only reaches the platform inside the expiry window,
    // so this costs nothing per request. Local (standalone password) sessions never
    // talk to a control plane. A failure is logged and the request continues: the
    // business layer's own `401` path decides what to do next.
    if entry.kind == WebSessionAuthKind::Platform {
        match entry.auth.refresh_if_due().await {
            Ok(Some(creds)) => {
                store.update_creds(&session_id, creds.clone());
                entry.creds = creds;
            }
            Ok(None) => {}
            Err(e) => log::warn!("web_session: proactive token refresh failed: {e:#}"),
        }
    }
    pointer_core::web_request_auth::run_scoped(entry.auth, entry.creds, entry.kind, || async move {
        next.run(req).await
    })
    .await
}

fn random_session_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn cookie_secure_from_env() -> bool {
    std::env::var("POINTER_SERVER_PUBLIC_URL")
        .map(|u| u.trim().to_ascii_lowercase().starts_with("https://"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pointer_core::platform_auth::{PlatformSession, PlatformUserSummary};

    /// `set_partner_session` keeps the fixture in memory only — no `auth.dat`
    /// writes from the test process.
    fn session_for(user_id: &str, expires_in_secs: i64) -> Arc<PlatformAuthManager> {
        let auth = Arc::new(PlatformAuthManager::new());
        auth.set_partner_session(PlatformSession {
            access_token: format!("access-{user_id}"),
            refresh_token: format!("refresh-{user_id}"),
            expires_at: chrono::Utc::now().timestamp() + expires_in_secs,
            agent_id: "agent-1".to_string(),
            user: PlatformUserSummary {
                id: user_id.to_string(),
                nickname: None,
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        auth
    }

    fn creds(api_key: &str) -> PlatformLoginCredentials {
        PlatformLoginCredentials {
            api_key: Some(api_key.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn refresh_targets_flag_local_sessions() {
        let store = WebSessionStore::default();
        let platform_id = store.insert(
            session_for("u-1", 120),
            creds("platform-key"),
            WebSessionAuthKind::Platform,
        );
        let local_id = store.insert(
            session_for("local-user", 120),
            creds("local-key"),
            WebSessionAuthKind::Local,
        );

        let targets = store.refresh_targets();
        assert_eq!(targets.len(), 2);
        let platform = targets
            .iter()
            .find(|t| t.session_id == platform_id)
            .expect("platform session listed");
        assert!(!platform.local_session);
        let local = targets
            .iter()
            .find(|t| t.session_id == local_id)
            .expect("local session listed");
        assert!(local.local_session, "local sessions must be flagged");
    }

    /// A keeper pass must never drop a browser session: renewal failures are left
    /// to the request path's `401` retry, which is the only place allowed to log
    /// someone out.
    #[tokio::test]
    async fn keeper_pass_keeps_sessions_alive() {
        let store = WebSessionStore::default();
        let expired_id = store.insert(
            session_for("u-expired", -60),
            creds("platform-key"),
            WebSessionAuthKind::Platform,
        );
        let local_id = store.insert(
            session_for("local-user", -60),
            creds("local-key"),
            WebSessionAuthKind::Local,
        );

        assert_eq!(refresh_due_web_sessions(&store).await, 0);

        let platform = store.get(&expired_id).expect("platform session kept");
        assert_eq!(platform.auth.platform_user_id().as_deref(), Some("u-expired"));
        assert_eq!(platform.creds.api_key.as_deref(), Some("platform-key"));
        let local = store.get(&local_id).expect("local session kept");
        assert_eq!(local.auth.platform_user_id().as_deref(), Some("local-user"));
        assert_eq!(local.creds.api_key.as_deref(), Some("local-key"));
    }
}
