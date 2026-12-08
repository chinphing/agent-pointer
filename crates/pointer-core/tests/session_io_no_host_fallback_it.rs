//! 守卫：沙箱档位下**没有绑定会话环境**时，各入口不得回落到宿主文件系统。
//!
//! 这条测试挡的是「本地全绿、容器才炸」那一类回归：宿主 `Path::exists()` /
//! `is_file()` / `is_dir()` 问的是本机，容器里的 `~/.pointer/...` 在宿主上永远不存在，
//! 于是真正的原因（没有会话环境）被伪装成「路径不存在」或静默 `Ok(None)`——
//! `run_subagent` 报 `workspace path does not exist`、插件钩子静默不注册、
//! 容器产物 `MEDIA:out/x.png` 被丢掉，都是这么来的。
//!
//! **为什么是集成测试**：`deployment_is_remote()` 把部署档位缓存在进程级
//! `OnceLock` 里。在 `--lib` 的单进程里改环境变量会污染其他单测（那些依赖
//! Local 档位的宿主回落）。独立测试二进制 = 独立进程，改档位只影响自己。
//!
//! 覆盖入口：
//! 1. `workspace_delegation::resolve_explicit_workspace_root`（`run_subagent` 工作区）
//! 2. `tools::terminal::run_terminal_command_streaming`（显式 `cwd`）
//! 3. `plugins::hooks::register_plugin_hooks`（用户级插件钩子）
//! 4. `media::media_marker::resolve_media_marker_path`（MEDIA 产物路径）
//!
//! `file_glob` 的绝对 guest 前缀在同目录的 `tools/file/glob.rs` 单测里覆盖：
//! 那条只靠路径形状判定（`~/.pointer/...`），不需要改部署档位，所以不必进这里。

use std::collections::HashMap;
use std::path::PathBuf;

use pointer_core::dispatcher::HookRegistry;
use pointer_core::media::media_marker::resolve_media_marker_path;
use pointer_core::plugins::hooks::register_plugin_hooks;
use pointer_core::plugins::manifest::PluginManifest;
use pointer_core::plugins::registry::{PluginRecord, PluginStatus};
use pointer_core::plugins::PluginScope;
use pointer_core::workspace_delegation::resolve_explicit_workspace_root;

const GUEST_WORKSPACE: &str = "/home/pointer/.pointer/workspaces/default";
/// 容器里的用户级插件目录（`/home/pointer` 是 guest home，宿主上没有）。
const GUEST_PLUGIN_DIR: &str = "/home/pointer/.pointer/skills/user/guard-plugin";

/// 部署档位 = headless（非 Local），且本线程没有绑定会话环境。
///
/// 必须在任何一次档位解析之前调用：档位在进程内只解析一次。
fn enter_headless_without_session() {
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "headless");
    // headless 的推导默认后端是 envd，校验要求配置控制面地址。
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_SANDBOX_URL", "http://127.0.0.1:9");
    std::env::remove_var("POINTER_SERVER_ENVIRONMENT_BACKEND");
    std::env::remove_var("POINTER_SERVER_ENVIRONMENT_ACCOUNTS");
    std::env::remove_var("POINTER_SERVER_ADMIN_ACCOUNTS");
}

fn assert_missing_session(err: impl std::fmt::Display, entry: &str) {
    let text = format!("{err}");
    assert!(
        text.contains("没有会话环境"),
        "{entry} 应当报「没有会话环境」，实际是: {text}"
    );
}

fn guard_plugin_record() -> PluginRecord {
    let manifest: PluginManifest = toml::from_str(
        r#"
[plugin]
id = "com.example.guard"
name = "guard"
version = "1.0.0"
"#,
    )
    .expect("plugin manifest");
    PluginRecord {
        id: "com.example.guard".to_string(),
        dir: PathBuf::from(GUEST_PLUGIN_DIR),
        scope: PluginScope::User,
        manifest,
        status: PluginStatus::Enabled,
        manifest_hash: String::new(),
        fingerprint: HashMap::new(),
        authorized: true,
        enabled: true,
    }
}

#[test]
fn sandbox_entries_refuse_host_fs_when_no_session_env_is_bound() {
    pointer_core::deployment_mode::init_from_env();

    enter_headless_without_session();

    // 1. run_subagent 的显式工作区：guest 路径不再拿宿主 `exists()` 去验，
    //    直接按字面规范化通过（存在性由容器 bind 阶段校验）。
    let accepted = resolve_explicit_workspace_root(GUEST_WORKSPACE)
        .expect("guest workspace must be accepted without a host fs check");
    assert_eq!(accepted, GUEST_WORKSPACE);

    // 宿主路径仍然要验，但没有会话环境时必须说清原因，不能报「不存在」。
    let err = resolve_explicit_workspace_root("/definitely/not/a/real/workspace/guard")
        .expect_err("host path without session env must fail");
    assert_missing_session(format!("{err:#}"), "resolve_explicit_workspace_root");

    // 2. terminal 显式 cwd：容器里的 guest cwd 不能拿宿主 `exists()` 判。
    //
    // 3F-1 之后「没有会话环境」在**编译期**不可表达：`run_terminal_command_streaming`
    // 的签名要求 `&SessionCtx`，入口只能在构造点失败。这里验证构造点确实拒绝，
    // 而不是悄悄给出一个宿主环境的 ctx。
    let terminal_err =
        match pointer_core::session_ctx::ctx_for_entry(std::path::Path::new(GUEST_WORKSPACE)) {
            Ok(_) => panic!("terminal cwd without session env must fail loudly"),
            Err(err) => err,
        };
    assert_missing_session(format!("{terminal_err:#}"), "terminal cwd");

    // 3. 用户级插件钩子：以前宿主 `is_file()` 恒 false → `Ok(())` 静默不注册。
    //    现在「拿不到会话环境」在类型上就是 `None`：必须显式报错，不能回落宿主。
    let hooks = HookRegistry::new();
    let err = register_plugin_hooks(None, &hooks, &guard_plugin_record())
        .expect_err("plugin hooks without session env must not silently skip");
    assert_missing_session(format!("{err:#}"), "register_plugin_hooks");

    // 4. MEDIA 产物：宿主上真实存在的文件也不算命中——沙箱档位下它不是会话产物，
    //    判定必须问会话环境，而不是宿主文件系统。
    let dir = tempfile::tempdir().expect("tmp");
    let host_file = dir.path().join("guard.png");
    std::fs::write(&host_file, b"png").expect("write host file");
    assert!(
        resolve_media_marker_path(&host_file.display().to_string()).is_none(),
        "沙箱档位无会话环境时不应把宿主文件当会话产物"
    );
    assert!(
        resolve_media_marker_path(&format!("{GUEST_WORKSPACE}/out/x.png")).is_none(),
        "没有会话环境时容器产物应判「取不到」，而不是回落到宿主"
    );
}
