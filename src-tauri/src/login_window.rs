//! Windows 7 的登录窗口：用内嵌 WebView2 窗口打开控制面授权页。
//!
//! Win7 上系统默认浏览器只有 IE11，控制面授权页（现代前端）打不开或白屏；
//! 机器上没关联任何浏览器时 `rundll32 url.dll,FileProtocolHandler` 还会静默
//! 失败，loopback 回调永远等不到，登录挂到超时。主界面本身就是 WebView2 渲染的，
//! 所以这条链路也放进内嵌窗口。
//!
//! **在 Windows 上固定启用**（`cfg!(target_os = "windows")`）：这条分支就是
//! Win7 兼容线，不再按运行时版本号判定。Win10 上内嵌窗口与主界面同一引擎，
//! 行为一致。macOS / Linux 仍然用系统默认浏览器，行为一行不变。
//!
//! 前提：这条登录链路没有第三方 IdP——授权页是控制面自己的
//! `{api_base}/oauth/authorize`，不存在「第三方登录页拒绝被内嵌」的限制。
//! 若将来接入拒绝内嵌的第三方 IdP，需要在 [`is_login_window_url`] 里单独处理。

use std::sync::atomic::{AtomicU64, Ordering};

use pointer_core::platform_auth::open_url_in_browser;
use pointer_core::platform_endpoints;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// 登录窗口的固定 label：同一时刻只允许一个登录窗口。
pub const LOGIN_WINDOW_LABEL: &str = "platform-login";

/// 每次建窗自增，用来判断某个登录流程手里的窗口是否已被后来的登录顶替。
static OPEN_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 授权页窗口尺寸（逻辑像素）。控制面授权页是窄版布局，480×720 够用。
const LOGIN_WINDOW_WIDTH: f64 = 480.0;
const LOGIN_WINDOW_HEIGHT: f64 = 720.0;

/// 内嵌窗口里允许导航的地址：控制面（授权页 + 登录成功页）与 loopback 回调。
///
/// **loopback 这条必须放行**：回调是 `http://127.0.0.1:<port>/callback?code=...`，
/// 漏了它，回调页会被当成外链甩给系统浏览器 → Win7 上又回到 IE，整个改动失效。
///
/// 控制面 host 来自 `api_base`（部署可配）；未绑定控制面时为 `None`，只放行 loopback。
fn is_login_window_url(url: &Url, control_plane_host: Option<&str>) -> bool {
    match url.scheme() {
        "http" | "https" => {
            if matches!(url.host_str(), Some("127.0.0.1" | "localhost")) {
                return true;
            }
            control_plane_host.is_some_and(|host| url.host_str() == Some(host))
        }
        // 内嵌窗口只跑 http(s)；其余协议（about:blank 等）留在窗口里。
        _ => true,
    }
}

/// 控制面 host（`api_base` 的 host）；未绑定控制面或地址不合法时为 `None`。
fn control_plane_host() -> Option<String> {
    Url::parse(&platform_endpoints::api_base())
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
}

fn handle_navigation(url: &Url, control_plane_host: Option<&str>) -> bool {
    if is_login_window_url(url, control_plane_host) {
        return true;
    }
    if matches!(url.scheme(), "http" | "https") {
        // 授权页上的外链（用户协议、帮助文档等）交给系统浏览器，窗口留在登录流程里。
        let url_str = url.as_str();
        match open_url_in_browser(url_str) {
            Ok(()) => log::info!("login window: opened external url in default browser: {url_str}"),
            Err(err) => {
                log::warn!("login window: failed to open external url ({url_str}): {err:#}")
            }
        }
        return false;
    }
    log::warn!("login window: blocked unexpected navigation: {url}");
    false
}

/// 登录窗口句柄。
pub struct LoginWindow {
    window: WebviewWindow,
    generation: u64,
}

impl LoginWindow {
    /// 关闭窗口。
    ///
    /// 期间若已有新的登录窗口顶替（同一 label），这里不关：旧流程收尾时不能
    /// 把用户刚打开的新窗口关掉。
    pub fn close(&self) {
        if self.generation != OPEN_GENERATION.load(Ordering::SeqCst) {
            log::info!("login window: skip close, superseded by a newer login window");
            return;
        }
        if let Err(err) = self.window.close() {
            log::warn!("login window: close failed: {err}");
        }
    }
}

/// 打开登录窗口并返回句柄。
///
/// `on_user_close` 在用户关窗（标题栏 ×）时调用，用来取消正在等待的登录；
/// 流程自己收尾时由调用方 [`LoginWindow::close`]，那时登录令牌已被清空，
/// 重复取消是空操作。
pub fn open(
    app: &AppHandle,
    url: &str,
    on_user_close: impl Fn() + Send + Sync + 'static,
) -> Result<LoginWindow, String> {
    let parsed = Url::parse(url).map_err(|e| format!("authorize url: {e}"))?;

    // 上一次的登录窗口还在（重复点击 / 上次流程没收尾）就先关掉，避免 label 冲突。
    if let Some(existing) = app.get_webview_window(LOGIN_WINDOW_LABEL) {
        let _ = existing.close();
    }
    let generation = OPEN_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    let host = control_plane_host();
    let window = WebviewWindowBuilder::new(app, LOGIN_WINDOW_LABEL, WebviewUrl::External(parsed))
        .title("登录")
        .inner_size(LOGIN_WINDOW_WIDTH, LOGIN_WINDOW_HEIGHT)
        .resizable(true)
        .center()
        .on_navigation(move |url| handle_navigation(url, host.as_deref()))
        .build()
        .map_err(|e| format!("build login window: {e}"))?;

    let on_user_close = std::sync::Arc::new(on_user_close);
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
            on_user_close();
        }
    });

    log::info!("login window created: {LOGIN_WINDOW_LABEL}");
    Ok(LoginWindow { window, generation })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("valid test url")
    }

    #[test]
    fn allows_control_plane_authorize_page() {
        let u = url("https://api.example.com/oauth/authorize?client_id=pointer-desktop");
        assert!(is_login_window_url(&u, Some("api.example.com")));
    }

    #[test]
    fn allows_loopback_callback_with_any_port() {
        for raw in [
            "http://127.0.0.1:19427/callback?code=abc&state=pointer-app",
            "http://localhost:19428/callback?code=abc",
        ] {
            assert!(
                is_login_window_url(&url(raw), Some("api.example.com")),
                "callback must stay in the webview: {raw}"
            );
        }
    }

    #[test]
    fn blocks_other_hosts() {
        let u = url("https://evil.example.org/login");
        assert!(!is_login_window_url(&u, Some("api.example.com")));
    }

    #[test]
    fn unbound_control_plane_allows_only_loopback() {
        let authorize = url("https://api.example.com/oauth/authorize");
        assert!(!is_login_window_url(&authorize, None));
        let callback = url("http://127.0.0.1:19427/callback?code=abc");
        assert!(is_login_window_url(&callback, None));
    }

    #[test]
    fn keeps_non_http_schemes_in_webview() {
        assert!(is_login_window_url(&url("about:blank"), Some("api.example.com")));
    }
}
