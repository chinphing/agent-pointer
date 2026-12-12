//! 平台部署（多用户 server）下「设置归属」的回归测试（**红色证据**）。
//!
//! 现场故障链的最后一段：并发回合里线程内身份丢失（`current_session_user_id()` 为
//! `None`）之后，设置归属沿回落链静默取到**进程级**身份 ——
//! `AppState::runtime_settings_user_id()` 回落到
//! `platform_auth::owner_user_id(active_platform_auth())`，也就是「最后一个登录的人」；
//! `storage::settings_owner_id()` 在 standalone 下回落到
//! `platform_auth::LOCAL_USER_ID`（`"local"`，`user layout: user=local` ×615 的来源之一）。
//!
//! 结果：B 用户的回合读写到 A 用户的设置。
//!
//! 阶段 2 之后这条回落链已经整体删除：两个入口都只认**显式**身份，拿不到就
//! 返回 `None` / 报错（standalone 也不再回落 `local`，见
//! `tests/standalone_no_local_identity.rs`）。本用例保留为「进程级登录态不得
//! 被当成归属」的防回退断言。
//!
//! 因此它单独成一个测试二进制：`POINTER_DEPLOYMENT_MODE` / `POINTER_APP_DATA_DIR`
//! 必须在 `deployment_mode` / `storage::data_dir` 的 `OnceLock` 首次初始化之前设置，
//! 且本文件只放一个 `#[test]`（同一进程内 env 是全局的）。

use pointer_core::chat_service::AppState;
use pointer_core::platform_auth::{PlatformSession, PlatformUserSummary};

fn platform_session(user_id: &str) -> PlatformSession {
    PlatformSession {
        access_token: "test-access".into(),
        refresh_token: String::new(),
        expires_at: i64::MAX,
        agent_id: "test-agent".into(),
        user: PlatformUserSummary {
            id: user_id.into(),
            nickname: None,
            is_platform_admin: false,
            included_tokens: 0,
            consumed_tokens: 0,
            token_quota_exhausted: false,
        },
    }
}

/// 无回合身份时，设置归属不得取「进程级登录态」。
#[test]
fn platform_mode_settings_ownership_does_not_fall_back_to_process_auth() {
    // 部署环境变量必须先设好，再显式定型档位：档位不会在首次读取时定型，
    // 定型前读取会报错（`deployment_mode::init_from_env` 是唯一的定型点）。
    std::env::set_var("POINTER_DEPLOYMENT_MODE", "platform");
    pointer_core::deployment_mode::init_from_env();
    let data_dir = tempfile::tempdir().expect("temp app data dir");
    std::env::set_var("POINTER_APP_DATA_DIR", data_dir.path());

    assert!(
        pointer_core::deployment_mode::is_platform(),
        "本用例需要 platform 档位（多用户 server）；实际档位 {}",
        pointer_core::deployment_mode::deployment_mode()
    );

    let state = AppState::new();
    // 进程级登录态 = 最后一次登录的用户 A。server 里这是全局单值。
    state
        .platform_auth
        .set_session(platform_session("portal:fanwei1"));
    assert_eq!(
        pointer_core::platform_auth::owner_user_id(&state.platform_auth).as_deref(),
        Some("portal:fanwei1"),
        "前提：进程级登录态是 A 用户"
    );

    // 当前线程没有回合身份 —— 等价于并发回合里 thread-local 被覆盖 / 丢失。
    assert_eq!(
        pointer_core::session_user_env::current_session_user_id(),
        None,
        "前提：本线程没有回合身份"
    );

    // 存储侧对照（platform 档位应当已 fail-closed，用于防回退）：
    let local_settings = pointer_core::models::UserSettings {
        theme: "local-account-theme".into(),
        ..Default::default()
    };
    pointer_core::storage::save_user_settings_for("local", &local_settings).expect("save local");
    let seen = pointer_core::storage::load_user_settings().expect("load settings");
    assert_ne!(
        seen.theme, "local-account-theme",
        "无回合身份时读到了 local 账号的设置：期望 fail-closed（默认值/显式报错），\
         实际回落到了 platform_auth::LOCAL_USER_ID"
    );

    // 红色断言：进程级登录态不得被当成当前回合的设置归属。
    let owner = state.runtime_settings_user_id();
    assert_eq!(
        owner, None,
        "无回合身份时 runtime_settings_user_id 不得回落到进程级登录态：\
         期望 None（fail-closed，由调用方显式传 uid），实际 {:?} —— 该回合的设置读写会落到 A 的账号",
        owner
    );
}
