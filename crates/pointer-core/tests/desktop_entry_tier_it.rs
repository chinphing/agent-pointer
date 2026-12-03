//! 桌面壳入口的档位口径：`POINTER_SERVER_ENVIRONMENT_PROVIDER` 与桌面无关。
//!
//! 走真实读取路径 `ProviderConfig::from_env()`，只把进程入口标记切成桌面壳。
//! 服务端壳的断言放在同一用例里串行跑，避免并发改写全局标记。

use pointer_core::env::provider::{Backend, ProviderConfig, Tier};
use pointer_core::process_entry::{self, ProcessEntry};

#[test]
fn desktop_entry_ignores_server_provider_env() {
    pointer_core::deployment_mode::init_from_env();

    // 平台部署 + 服务端写着 headless：桌面壳仍必须落到 local + host。
    std::env::set_var("POINTER_DEPLOYMENT_MODE", "platform");
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "headless");
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_BACKENDS", "headless=docker");
    // 集成测试是独立 crate，`pointer-core` 的 `cfg(test)` 例外不适用：
    // `ProviderConfig::from_env()` 会读档位，未定型即 panic。
    pointer_core::deployment_mode::init_from_env();

    // 服务端壳：沿用部署配置（headless + docker），语义不变。
    process_entry::set(ProcessEntry::Server);
    let server = ProviderConfig::from_env().expect("服务端配置必须能解析");
    let server_env = server.resolve(None).expect("服务端档位必须自洽");
    assert_eq!(server_env.tier, Tier::Headless, "服务端壳必须读档位开关");
    assert_eq!(server_env.backend, Backend::Docker);

    // 桌面壳：不读该开关，固定宿主直跑。
    process_entry::set(ProcessEntry::Desktop);
    let desktop = ProviderConfig::from_env().expect("桌面配置必须能解析");
    let desktop_env = desktop.resolve(None).expect("桌面档位必须自洽");
    assert_eq!(desktop_env.tier, Tier::Local, "桌面壳必须固定 local");
    assert_eq!(desktop_env.backend, Backend::Host);
}
