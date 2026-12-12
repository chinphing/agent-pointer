//! standalone 档位下「无身份 ≠ 本地操作者」的回归测试。
//!
//! 阶段 2 的收口点：`storage::settings_owner_id()` 与
//! `AppState::runtime_settings_user_id()` 不再回落到
//! `platform_auth::LOCAL_USER_ID`（`"local"`）。桌面端单用户身份改由入口层
//! 显式赋值（Tauri 命令 / `pointer-cli` 的 `SessionUserIdGuard`）。
//!
//! 现场症状就是启动期那 32 条 `user layout: user=local conversation=` ——
//! 进程一启动、还没有任何登录时，设置归属被猜成 `local`，于是顺手建出
//! `users/local/` 用户树。
//!
//! 单独成一个测试二进制：`POINTER_DEPLOYMENT_MODE` / `POINTER_APP_DATA_DIR`
//! 必须在 `deployment_mode` / `storage::data_dir` 的 `OnceLock` 首次初始化之前
//! 设置，且同一进程内 env 是全局的，所以本文件只放一个 `#[test]`。

use pointer_core::chat_service::AppState;
use pointer_core::models::UserSettings;

#[test]
fn standalone_boot_without_identity_does_not_become_local() {
    // 部署环境变量必须先设好，再显式定型档位：档位不会在首次读取时定型，
    // 定型前读取会报错（`deployment_mode::init_from_env` 是唯一的定型点）。
    std::env::set_var("POINTER_DEPLOYMENT_MODE", "standalone");
    pointer_core::deployment_mode::init_from_env();
    let data_dir = tempfile::tempdir().expect("temp app data dir");
    std::env::set_var("POINTER_APP_DATA_DIR", data_dir.path());

    assert!(
        pointer_core::deployment_mode::is_standalone(),
        "本用例需要 standalone 档位；实际档位 {}",
        pointer_core::deployment_mode::deployment_mode()
    );

    // 启动期没有任何显式身份：不得猜出「本地操作者」。
    let state = AppState::new();
    assert_eq!(
        state.runtime_settings_user_id(),
        None,
        "standalone 无身份时不得回落到本地操作者"
    );
    assert!(
        !data_dir.path().join("users").join("local").exists(),
        "启动期不得凭空建出 users/local 用户树（`user layout: user=local` 的来源）"
    );

    // 预先放一份 `local` 账号的设置：若还回落，就会读到这里。
    let local_settings = UserSettings {
        theme: "local-account-theme".into(),
        ..Default::default()
    };
    pointer_core::storage::save_user_settings_for("local", &local_settings).expect("save local");

    let seen = pointer_core::storage::load_user_settings().expect("load settings");
    assert_ne!(
        seen.theme, "local-account-theme",
        "无身份时读到了 local 账号的设置：期望 fail-closed（默认值），实际回落到了 LOCAL_USER_ID"
    );

    // 写入必须显式报错，不能静默落到 local 账号。
    let err = pointer_core::storage::save_user_settings(&UserSettings::default())
        .expect_err("save without identity must fail");
    assert!(
        format!("{err:#}").contains("缺少当前用户"),
        "unexpected error: {err:#}"
    );

    // 入口层显式赋值后，行为恢复（桌面端 / CLI 的写法）。
    {
        let _operator = pointer_core::session_user_env::SessionUserIdGuard::enter(
            pointer_core::platform_auth::LOCAL_USER_ID.to_string(),
        );
        assert_eq!(
            state.runtime_settings_user_id().as_deref(),
            Some(pointer_core::platform_auth::LOCAL_USER_ID)
        );
        let explicit = UserSettings {
            theme: "explicit-operator-theme".into(),
            ..Default::default()
        };
        pointer_core::storage::save_user_settings(&explicit).expect("save with explicit operator");
        assert_eq!(
            pointer_core::storage::load_user_settings()
                .expect("load")
                .theme,
            "explicit-operator-theme"
        );
    }
}
