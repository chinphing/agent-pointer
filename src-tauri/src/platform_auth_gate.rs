//! Shared login gate for Tauri commands that need a fresh platform session.

use pointer_core::chat_service::AppState;
use pointer_core::platform_auth::PlatformAuthManager;
use std::sync::Arc;

/// Refresh access if needed, then require `logged_in`.
pub async fn require_logged_in(
    auth: &PlatformAuthManager,
    login_hint: &str,
) -> Result<(), String> {
    auth.refresh_if_needed()
        .await
        .map_err(|e| e.to_string())?;
    if !auth.session_view().logged_in {
        return Err(login_hint.into());
    }
    Ok(())
}

/// 桌面入口的显式操作者绑定：登录用户优先，standalone 归本地操作者。
///
/// 库内部（`storage::settings_owner_id` / `AppState::runtime_settings_user_id`）
/// 不再回落身份，Tauri 命令必须在边界处解析一次再往下走——与
/// `server/src/main.rs` 的 `SessionUserIdGuard::enter(platform_session_user_id(..))`
/// 同一套写法。
///
/// 只用于**同步**命令：`SessionUserIdGuard` 是线程级的，跨 `await` 会丢。
/// 拿不到身份时不绑定，下游按 fail-closed 处理。
pub fn enter_operator(
    state: &Arc<AppState>,
) -> Option<pointer_core::session_user_env::SessionUserIdGuard> {
    operator_user_id(state).map(pointer_core::session_user_env::SessionUserIdGuard::enter)
}

/// 当前桌面操作者的 uid（与 [`enter_operator`] 同一来源）。
///
/// 需要**显式 actor** 的调用（媒体路径解析）用它，而不是让下游去读线程身份。
pub fn operator_user_id(state: &Arc<AppState>) -> Option<String> {
    pointer_core::platform_auth::owner_user_id(state.active_platform_auth().as_ref())
}

/// Desktop attachment / session-scoped paths: refresh, logged_in, and platform user id.
///
/// 身份规则集中在 `pointer_core::platform_auth::owner_user_id`（登录用户优先，
/// standalone 回落到本地操作者），这里只额外负责 platform 模式下的登录刷新。
pub async fn require_platform_user_id(state: &Arc<AppState>) -> Result<String, String> {
    const HINT: &str = "请先登录 Pointer 账户";
    let auth = state.active_platform_auth();
    if !pointer_core::deployment_mode::is_standalone() {
        require_logged_in(auth.as_ref(), HINT).await?;
    }
    pointer_core::platform_auth::owner_user_id(auth.as_ref()).ok_or_else(|| HINT.to_string())
}
