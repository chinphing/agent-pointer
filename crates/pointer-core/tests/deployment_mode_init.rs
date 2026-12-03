//! 部署档位**不得在信息不全时被首次读取定型**（回归）。
//!
//! 现场风险：`POINTER_DEPLOYMENT_MODE` / `POINTER_API_BASE` 可能由部署配置在启动时
//! 才写进进程环境（`.env` / `pointer-server.toml` → `server_config::apply_config_pairs`）。
//! 若档位在首次读取时就缓存，任何早于配置的读取都会把 platform 部署定格成
//! standalone —— 登录墙、license 校验、balance gate 一起静默失效。
//!
//! 契约：
//! 1. 定型前 `try_deployment_mode()` 返回 `None`，`is_standalone()` 报错（不猜）；
//! 2. `init_from_env()` 是唯一的定型点，且**后一次覆盖前一次** —— 补配置后再定型生效；
//! 3. 判定条件本身不变（显式 `POINTER_DEPLOYMENT_MODE` 优先，其次看控制面是否绑定）。
//!
//! 单独成一个测试二进制：档位是进程级单例，且本文件只放一个 `#[test]`
//! （同一进程内 env 是全局的）。

use pointer_core::deployment_mode as dm;
use pointer_core::deployment_mode::{
    deployment_mode, is_platform, is_standalone, try_deployment_mode, DeploymentMode,
};

/// 显式设置部署输入，避免依赖构建档（managed 构建会注入控制面地址）。
fn set_env(mode: Option<&str>, api_base: Option<&str>) {
    match mode {
        Some(value) => std::env::set_var("POINTER_DEPLOYMENT_MODE", value),
        None => std::env::remove_var("POINTER_DEPLOYMENT_MODE"),
    }
    match api_base {
        Some(value) => std::env::set_var("POINTER_API_BASE", value),
        None => std::env::remove_var("POINTER_API_BASE"),
    }
}

#[test]
fn mode_is_not_frozen_before_deployment_config_is_ready() {
    // ---- 1. 定型前：档位「未确定」，不是 standalone ----
    assert_eq!(
        try_deployment_mode(),
        None,
        "配置还没就绪时档位必须是未定型，不能已经是某个具体档位"
    );

    // 定型前读取直接报错：猜成 standalone 会静默关掉登录墙 / license / balance gate。
    let early_read = std::panic::catch_unwind(is_standalone);
    assert!(
        early_read.is_err(),
        "定型前读取档位必须报错，实际静默返回了结果"
    );
    // panic 之后状态不变：仍然未定型，没有被「首次读取」顺手定型。
    assert_eq!(try_deployment_mode(), None);

    // ---- 2. 配置就绪后定型（显式 standalone） ----
    set_env(Some("standalone"), Some("https://control-plane.example.com"));
    dm::init_from_env();
    assert_eq!(try_deployment_mode(), Some(DeploymentMode::Standalone));
    assert_eq!(deployment_mode(), "standalone");
    assert!(is_standalone() && !is_platform());

    // ---- 3. 再补配置并重新定型：后一次必须覆盖前一次 ----
    // 模拟「只有 POINTER_API_BASE 的环境」：绑定控制面 → platform。
    // 若档位在第一次定型时就冻结，这一步会仍然是 standalone（正是要防的回退）。
    set_env(None, Some("https://control-plane.example.com"));
    dm::init_from_env();
    assert_eq!(
        try_deployment_mode(),
        Some(DeploymentMode::Platform),
        "补上控制面地址后重新定型必须生效（档位不得被首次定型冻结）"
    );
    assert!(is_platform() && !is_standalone());

    // ---- 4. 显式档位仍然优先（判定条件未改） ----
    set_env(Some("standalone"), Some("https://control-plane.example.com"));
    dm::init_from_env();
    assert_eq!(try_deployment_mode(), Some(DeploymentMode::Standalone));
    assert!(is_standalone());

    // 收尾：恢复环境，避免污染同进程内的其它读取。
    set_env(None, None);
    dm::init_from_env();
}
