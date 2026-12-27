use pointer_core::chat_service::AppState;
use pointer_core::platform_auth::{
    open_url_in_browser, run_platform_login_flow_with_opener, LoginUrlOpener, PlatformSessionView,
};
use pointer_core::platform_config::apply_login_media_oss;
use pointer_core::token_usage_store;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};

#[tauri::command]
pub fn get_platform_session(state: State<'_, Arc<AppState>>) -> PlatformSessionView {
    state.platform_auth.session_view()
}

fn sync_desktop_channel_owner(
    gateway: &Arc<pointer_channels::ChannelGateway>,
    monitors: &Arc<crate::channel_monitor::ChannelMonitorHandle>,
) {
    match gateway.sync_desktop_owner() {
        Ok(Some(owner)) => {
            log::info!(
                "channels: desktop owner synced after login owner={}",
                owner.as_str()
            );
            monitors.supervisor().restart(gateway.clone());
        }
        Ok(None) => {}
        Err(e) => log::warn!("channels: desktop owner sync failed: {e:#}"),
    }
}

/// Mirror of the web server's `GET /api/auth/mode`: `standalone` when no control
/// plane is bound, `platform` otherwise.
#[tauri::command]
pub fn get_auth_mode() -> String {
    if pointer_core::deployment_mode::is_standalone() {
        "standalone".to_string()
    } else {
        "platform".to_string()
    }
}

#[tauri::command]
pub async fn open_platform_login(
    app_handle: AppHandle,
    state: State<'_, Arc<AppState>>,
    channel_gateway: State<'_, Arc<pointer_channels::ChannelGateway>>,
    monitors: State<'_, Arc<crate::channel_monitor::ChannelMonitorHandle>>,
) -> Result<PlatformSessionView, String> {
    let auth = state.platform_auth.clone();
    let app = state.inner().clone();

    // Windows 上系统浏览器可能只有 IE11（Win7），也可能一个都没关联：授权页打不开、
    // 回调也等不到，固定改用内嵌 WebView2 窗口（不按运行时版本号判定——Win10 上
    // 内嵌窗口与主界面同一引擎，行为一致）。macOS / Linux 注入 `None`，仍走系统
    // 默认浏览器，行为一行不变。
    let login_window: Arc<Mutex<Option<crate::login_window::LoginWindow>>> =
        Arc::new(Mutex::new(None));
    let opener: Option<LoginUrlOpener> = if cfg!(target_os = "windows") {
        let slot = login_window.clone();
        let window_app = app_handle.clone();
        let window_auth = auth.clone();
        Some(Arc::new(move |url: &str| {
            let close_auth = window_auth.clone();
            match crate::login_window::open(&window_app, url, move || {
                close_auth.cancel_pending_login()
            }) {
                Ok(window) => {
                    *slot.lock().unwrap() = Some(window);
                    Ok(())
                }
                Err(err) => {
                    // 内嵌窗口建不起来（WebView2 运行时缺失等）→ 退回系统浏览器；
                    // 两条路都失败才把错误抛给前端，不静默。
                    log::warn!(
                        "platform_auth: embedded login window unavailable ({err}); \
                         falling back to system browser"
                    );
                    open_url_in_browser(url)
                }
            }
        }))
    } else {
        None
    };

    let result = run_platform_login_flow_with_opener(auth, opener).await;
    // 成功、失败、取消都关窗；用户自己关过窗时这里已经拿到一个已关闭的句柄。
    if let Some(window) = login_window.lock().unwrap().take() {
        window.close();
    }

    let (_session, creds) = result.map_err(|e| e.to_string())?;
    app.apply_login_credentials(&creds);
    sync_desktop_channel_owner(channel_gateway.inner(), monitors.inner());
    // 登录预热用户执行环境（**不阻塞登录**）：桌面端是 local 档位，这里建的是该用户
    // 的 home / data 树；服务端容器档位由 server 的登录出口预热沙箱容器。
    if let Some(uid) = app.platform_auth.platform_user_id() {
        pointer_core::user_ctx::warm_async(&uid);
    }
    // 登录后装配已启用插件（工具 / 技能 / 钩子）：进程重启后不必再点一次「启用」。
    // 失败只记 warn（原因随错误带出），不影响登录结果。
    let owner = pointer_core::platform_auth::owner_user_id(&app.platform_auth).unwrap_or_default();
    if let Err(err) = app.apply_plugins_for_user(&owner) {
        log::warn!("plugins: assemble after login failed user={owner}: {err:#}");
    }
    Ok(app.platform_auth.session_view())
}

#[tauri::command]
pub fn cancel_platform_login(state: State<'_, Arc<AppState>>) {
    state.platform_auth.cancel_pending_login();
}

#[tauri::command]
pub async fn refresh_platform_session(
    state: State<'_, Arc<AppState>>,
) -> Result<PlatformSessionView, String> {
    state
        .platform_auth
        .refresh_if_needed()
        .await
        .map_err(|e| e.to_string())?;
    // Fetch LLM creds with a short bound so the UI is not stuck on "等待授权"
    // after oauth exchange already succeeded.
    if state.platform_auth.session_view().logged_in {
        match tokio::time::timeout(
            std::time::Duration::from_secs(8),
            state.platform_auth.fetch_llm_credentials(),
        )
        .await
        {
            Ok(Ok(Some(creds))) => state.apply_login_credentials(&creds),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                log::warn!("platform_auth: refresh llm-credentials failed: {e:#}");
            }
            Err(_) => {
                log::warn!("platform_auth: refresh llm-credentials timed out");
            }
        }
    }
    Ok(state.platform_auth.session_view())
}

#[tauri::command]
pub async fn logout_platform(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    log::info!("platform_auth: logout_platform command start");
    state.platform_auth.clear_session_async().await;
    log::info!("platform_auth: clear_session_async done");
    let mut platform = state.platform_config.write();
    apply_login_media_oss(&mut platform.media_oss, None);
    log::info!("platform_auth: logout_platform command done");
    Ok(())
}

#[tauri::command]
pub async fn flush_platform_token_usage(state: State<'_, Arc<AppState>>) -> Result<u32, String> {
    let n = token_usage_store::flush_pending_reports(&state.platform_auth)
        .await
        .map_err(|e| e.to_string())?;
    Ok(n as u32)
}

#[tauri::command]
pub fn list_token_usage(
    from: Option<String>,
    to: Option<String>,
) -> Result<token_usage_store::TokenUsageListResult, String> {
    token_usage_store::list_token_usage(from.as_deref(), to.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn load_platform_session_persisted(
    state: State<'_, Arc<AppState>>,
    channel_gateway: State<'_, Arc<pointer_channels::ChannelGateway>>,
    monitors: State<'_, Arc<crate::channel_monitor::ChannelMonitorHandle>>,
) -> Result<bool, String> {
    let creds = state
        .platform_auth
        .load_persisted_session()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(c) = creds {
        state.apply_login_credentials(&c);
        sync_desktop_channel_owner(channel_gateway.inner(), monitors.inner());
        // 恢复登录态后装配已启用插件（工具 / 技能 / 钩子）：重启即就位。
        let owner =
            pointer_core::platform_auth::owner_user_id(&state.platform_auth).unwrap_or_default();
        if let Err(err) = state.apply_plugins_for_user(&owner) {
            log::warn!("plugins: assemble after session restore failed user={owner}: {err:#}");
        }
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Back-compat alias.
#[tauri::command]
pub async fn load_platform_session_from_keyring(
    state: State<'_, Arc<AppState>>,
    channel_gateway: State<'_, Arc<pointer_channels::ChannelGateway>>,
    monitors: State<'_, Arc<crate::channel_monitor::ChannelMonitorHandle>>,
) -> Result<bool, String> {
    load_platform_session_persisted(state, channel_gateway, monitors).await
}

/// 当前生效的控制面地址（来自构建期注入或 `POINTER_API_BASE`）。
///
/// 只读：控制面是**部署配置**，不提供运行期改写入口。前端用它拼账单页/下载页
/// 的相对路径，排查时也能确认这个客户端连的是哪个控制面。
#[tauri::command]
pub fn get_control_plane_base() -> String {
    pointer_core::platform_endpoints::api_base()
}
