//! Application list/launch via OS accessibility (Codex Computer Use aligned).

use super::args_util::require_non_empty_str;
use crate::agents::computer::verify::VerifyHintGenerator;
use crate::env::Environment;
use crate::platform::app_access::{
    self, render_list, AppOpenOptions, AppOpenResult, ListAppsOptions,
};
use anyhow::{anyhow, Result};
use log::info;
use serde_json::Value;
use std::sync::Arc;

pub struct AppAccessTool {
    verify: VerifyHintGenerator,
}

/// §3.3：GUI 自动化只能在本机跑。headless/desktop 没有桌面会话时直接拒绝，
/// 绝不能让 agent 的请求落到宿主桌面。
fn require_desktop(env: &dyn Environment) -> Result<()> {
    // 环境由工具分发点（`ToolRegistry::invoke`）从 `SessionCtx` 传下来：
    // 拿不到就不该走到这里（ctx 是必填参数），不按部署档位回落。
    ensure_desktop(env.capabilities().desktop, env.kind())
}

/// 桌面由执行环境提供时必须落到那里：宿主的 app_access 读的是 Mac 装了哪些
/// 应用，在那里 launch 会打开宿主的同名程序，窗口根本不在沙箱桌面上。
///
/// 判据是环境能力（`kind != Local && desktop`），不是宿主 OS —— 见
/// [`crate::agents::computer::control::env_provides_desktop`]。
fn sandbox_env(env: &Arc<dyn Environment>) -> Option<Arc<dyn Environment>> {
    crate::agents::computer::control::env_provides_desktop(env.as_ref()).then(|| env.clone())
}

/// 清单文案按**执行环境**的 OS 选，不是宿主：容器里的 Linux 应用不该按 macOS 的
/// 格式（bundle id）渲染，宿主是 macOS 时 `cfg!(target_os = "macos")` 会正好搞反。
fn guest_os_lower(env: &dyn Environment) -> String {
    match env.guest_os() {
        Some(os) => os.to_ascii_lowercase(),
        None => std::env::consts::OS.to_ascii_lowercase(),
    }
}

fn ensure_desktop(desktop: bool, kind: crate::env::EnvKind) -> Result<()> {
    if desktop {
        return Ok(());
    }
    anyhow::bail!("当前执行环境没有桌面会话（{kind:?}），无法操作 GUI 应用；请在 local 环境执行")
}

impl AppAccessTool {
    pub fn new() -> Self {
        Self {
            verify: VerifyHintGenerator::new(),
        }
    }

    pub fn execute_list_apps(&self, env: &Arc<dyn Environment>, args: &Value) -> Result<String> {
        require_non_empty_str(args, "goal")?;

        let include_all = args
            .get("include_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let options = ListAppsOptions { include_all };
        let goal = args["goal"].as_str().unwrap_or("").trim();

        // 容器档位：清单分 Running / Launchable 两段，`launch_app` 的 `app` 取值
        // 就写在输出里（Running 段的 `→ app="…"` / Launchable 段 `--` 后面那串）。
        // 宿主档位的渲染（macOS bundle id / Windows 可执行名）一行不动。
        if let Some(sandbox) = sandbox_env(env) {
            let report = super::app_access_container::list_report(&sandbox, include_all)?;
            info!(
                "list_apps(container): running={} launchable={} include_all={include_all}",
                report.running_count(),
                report.launchable_count()
            );
            return Ok(report.render(goal));
        }

        require_desktop(env.as_ref())?;
        let apps = app_access::list_apps(options)?;
        info!("list_apps: count={} include_all={include_all}", apps.len());

        let os = guest_os_lower(env.as_ref());
        let macos = os.contains("mac") || os.contains("darwin");
        let body = render_list(&apps, macos);
        let body = if body.trim().is_empty() {
            if os.contains("win") {
                "No running top-level apps are visible to this Windows runtime.".to_string()
            } else if os.contains("linux") {
                "No running top-level apps are visible to this Linux runtime.".to_string()
            } else {
                "No apps matched the Codex app catalog.".to_string()
            }
        } else {
            body
        };

        Ok(format!(
            "Goal: {goal}. Listed {count} app(s). Pick the target app identifier from the lines below, then call launch_app with `app` set to the name or bundle/executable id:\n\n{body}\n\n{hint}",
            goal = goal,
            count = apps.len(),
            body = body,
            hint = self.verify.list_apps_hint(apps.len(), include_all),
        ))
    }

    pub fn execute_launch_app(&self, env: &Arc<dyn Environment>, args: &Value) -> Result<String> {
        require_non_empty_str(args, "goal")?;
        let app = args
            .get("app")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Missing or empty 'app' for launch_app"))?;
        let activate_only = args
            .get("activate_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let new_instance = args
            .get("new_instance")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let options = AppOpenOptions {
            activate_only,
            new_instance,
        };
        options.validate().map_err(anyhow::Error::msg)?;

        let desktop_from_env = sandbox_env(env);
        let result = match &desktop_from_env {
            Some(sandbox) => super::app_access_container::launch(sandbox, app, options)?,
            None => {
                require_desktop(env.as_ref())?;
                app_access::launch_app(app, options)?
            }
        };
        info!(
            "launch_app: app={app} action={} success={}",
            result.action, result.success
        );
        Ok(format_launch_reply(
            args,
            &result,
            &self.verify,
            desktop_from_env.is_some(),
        ))
    }
}

impl Default for AppAccessTool {
    fn default() -> Self {
        Self::new()
    }
}

fn format_launch_reply(
    args: &Value,
    result: &AppOpenResult,
    verify: &VerifyHintGenerator,
    desktop_from_env: bool,
) -> String {
    let app = args["app"].as_str().unwrap_or("").trim();
    let display_app = result.app_name.as_deref().unwrap_or(app);
    let status = if result.success { "OK" } else { "FAILED" };
    // 告诉模型它在哪块屏：双屏下「看不见刚打开的应用」多半就是采集在另一块屏。
    // 只报编号：`use_screen` 收的就是编号，尺寸对定位没有任何用处。
    //
    // 容器 / 远程沙箱只有一块虚拟屏，编号由采集侧固定（`container:desktop`），
    // 这里**不问宿主**：`monitor_id_for_launched_app` 走 NSWorkspace + CGDisplayBounds，
    // 是同步 hop 到 AppKit 主线程，服务端进程没有主循环，整个回合会卡死在那里。
    let screen = monitor_id_for_launched_app(args, desktop_from_env)
        .map(|id| format!(" It is on display {id}."))
        .unwrap_or_default();
    format!(
        "{status} — {} (action: {}).{screen} {}",
        result.message,
        result.action,
        verify.launch_app_hint(display_app, result.success, &result.action),
    )
}

/// Host-layer outcome parsed from `list_apps` / `launch_app` tool text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum AppAccessHostOutcome {
    Pass,
    Fail,
}

/// Parse OS-level verification encoded in tool reply text.
/// `None` when the text is missing or does not match the expected shape.
#[allow(dead_code)]
pub fn parse_app_access_host_outcome(tool_name: &str, text: &str) -> Option<AppAccessHostOutcome> {
    let lower = text.to_lowercase();
    match tool_name.trim().to_ascii_lowercase().as_str() {
        "launch_app" => {
            if lower.contains(". failed —") || lower.contains("verification failed") {
                return Some(AppAccessHostOutcome::Fail);
            }
            if lower.contains(". ok —") && lower.contains("verified:") {
                return Some(AppAccessHostOutcome::Pass);
            }
            None
        }
        "list_apps" => {
            if lower.contains("listed") && lower.contains("app(s)") {
                return Some(AppAccessHostOutcome::Pass);
            }
            None
        }
        _ => None,
    }
}

#[allow(dead_code)]
pub fn app_access_host_pass_summary(tool_name: &str, text: &str) -> String {
    match tool_name.trim() {
        "launch_app" => {
            let first = text.lines().next().unwrap_or(text).trim();
            if first.is_empty() {
                "Host verified: app launch/activate succeeded.".to_string()
            } else {
                first.to_string()
            }
        }
        "list_apps" => "Host verified: app list returned.".to_string(),
        _ => "Host verified: app access step succeeded.".to_string(),
    }
}

/// 这次工具调用该把采集切到哪块屏 —— `use_screen` 与「自动跟随」共用一套解析，
/// 免得同一个判断在两个地方各写一遍、日后漂移。
///
/// `desktop_from_env` 为真表示桌面由执行环境提供（容器 / 远程沙箱）：只有一块
/// 虚拟屏，采集编号由 `capture_screen` 固定成 `container:desktop`，**没有**可切的
/// 目标，也**不许**去问宿主——宿主那套 `NSWorkspace` / `CGDisplayBounds` 是同步 hop
/// 到 AppKit 主线程，服务端进程没有主循环，调用即永久阻塞。
pub fn resolve_monitor_for_tool(
    tool_id: &str,
    args: &Value,
    desktop_from_env: bool,
) -> Option<String> {
    if desktop_from_env {
        return None;
    }
    match tool_id {
        // 显式换屏：模型传回 `launch_app` / `[CUR_SCREEN]` 里看到的编号。
        // 参数名是 `display`（模型可见层），内部字段仍叫 monitor id；
        // 值可能是字符串 `"3"` 或数字 `3`，两种都收。
        "use_screen" => super::args_util::display_id_from_args(args.get("display"))
            .map(|id| canonical_monitor_id(&id)),
        "launch_app" => monitor_id_for_launched_app(args, desktop_from_env),
        _ => host_monitor_for_frontmost_app(),
    }
}

/// 模型写的编号就是存储用的编号，只需去掉两端空白。
fn canonical_monitor_id(raw: &str) -> String {
    raw.trim().to_string()
}

pub fn monitor_id_for_launched_app(args: &Value, desktop_from_env: bool) -> Option<String> {
    if desktop_from_env {
        return None;
    }
    let app = args
        .get("app")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    host_monitor_for_launched_app(app)
}

/// 宿主平台层的唯一入口（`launch_app` 目标窗口所在显示器）。
///
/// 单独包一层是为了让守卫用例能数到「有没有人从这里走出去」：容器档位的任何
/// 工具入口都不许调它（见 `host_platform_probes`）。
fn host_monitor_for_launched_app(app: &str) -> Option<String> {
    host_platform_probes::record();
    crate::platform::app_access::monitor_id_for_launched_app(app)
}

/// 宿主平台层的唯一入口（前台应用所在显示器）。
fn host_monitor_for_frontmost_app() -> Option<String> {
    host_platform_probes::record();
    crate::platform::app_access::monitor_id_for_frontmost_app()
}

/// 宿主平台层探针：守卫用例据此断言「容器档位的工具入口一次都没走出去」。
///
/// 用计数而不是 panic：宿主侧这些调用在 `cfg(test)` 下会直接在测试线程上跑
/// AppKit（`run_synthetic_input` 在测试里是直通），本身就可能 abort，报错信息
/// 还不如计数清楚。
pub(crate) mod host_platform_probes {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn record() {
        CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn reset() {
        CALLS.store(0, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn count() -> usize {
        CALLS.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_app_host_pass_wechat_activate() {
        let text = "Goal: 打开微信应用. OK — Activated \"WeChat\". Verified: target app is frontmost. (action: activate). launch_app activate for \"WeChat\" reported success with host verification.";
        assert_eq!(
            parse_app_access_host_outcome("launch_app", text),
            Some(AppAccessHostOutcome::Pass)
        );
    }

    #[test]
    fn launch_app_host_fail_not_frontmost() {
        let text = "Goal: open WeChat. FAILED — Activated \"WeChat\". Verification failed: app is running but not frontmost (tray-only or hidden). (action: activate). launch_app activate for \"WeChat\" failed host verification.";
        assert_eq!(
            parse_app_access_host_outcome("launch_app", text),
            Some(AppAccessHostOutcome::Fail)
        );
    }

    // ── 容器档位守卫 ──────────────────────────────────────────────────────
    //
    // 真机复现的卡死：容器档位 `launch_app` 成功后 `format_launch_reply` 去问宿主
    // 「应用在哪块屏」，`monitor_id_for_launched_app` 同步 hop 到 AppKit 主线程；
    // 服务端进程没有主循环，`exec_sync` 永远不返回 —— 工具不返回，回合永久挂住。
    // 下面这些用例锁住「容器档位一次都不许走到宿主平台层」。

    fn launch_result() -> AppOpenResult {
        AppOpenResult {
            success: true,
            action: "launched".to_string(),
            message: "已在容器桌面启动 Chromium".to_string(),
            app_name: Some("Chromium".to_string()),
        }
    }

    /// 容器档位的启动回复不报显示器，也不碰宿主平台层。
    #[test]
    fn container_launch_reply_never_touches_host_monitor_layer() {
        host_platform_probes::reset();
        let reply = format_launch_reply(
            &serde_json::json!({ "goal": "打开浏览器", "app": "Chromium" }),
            &launch_result(),
            &VerifyHintGenerator::new(),
            true,
        );
        assert_eq!(
            host_platform_probes::count(),
            0,
            "容器档位问了宿主显示器：这正是卡死点"
        );
        assert!(
            !reply.contains("It is on display"),
            "容器只有一块虚拟屏，不该报宿主显示器编号: {reply}"
        );
        assert!(reply.contains("OK"), "回复本身要正常: {reply}");
    }

    /// 自动跟随换屏（`launch_app` 分支）在容器档位解析成「没有可切的屏」。
    #[test]
    fn container_resolve_monitor_for_launched_app_is_none() {
        host_platform_probes::reset();
        let id = resolve_monitor_for_tool(
            "launch_app",
            &serde_json::json!({ "app": "Chromium" }),
            true,
        );
        assert_eq!(id, None);
        assert_eq!(host_platform_probes::count(), 0);
    }

    /// 其余工具走的「前台应用所在屏」分支同样不许落到宿主。
    #[test]
    fn container_resolve_monitor_for_other_tools_is_none() {
        host_platform_probes::reset();
        for tool in ["mouse_click_at", "keyboard_type", "hotkey", "wait"] {
            assert_eq!(
                resolve_monitor_for_tool(tool, &serde_json::json!({}), true),
                None,
                "{tool} 在容器档位不该解析显示器"
            );
        }
        assert_eq!(host_platform_probes::count(), 0);
    }

    /// 入口级验证：容器档位的 `launch_app` 立即返回，且不触达宿主平台层。
    #[test]
    fn container_launch_app_entry_returns_without_host_layer() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-container-launch-app";
        crate::agents::computer::tools::test_env::ContainerTestEnv::bind(cid);
        host_platform_probes::reset();

        let reply = AppAccessTool::new()
            .execute_launch_app(
                &crate::env::session_env::env_for_conversation(cid).expect("容器环境"),
                &serde_json::json!({
                    "goal": "打开终端",
                    "app": "xterm",
                    "_conversation_id": cid,
                }),
            )
            .expect("容器档位 launch_app 必须返回");

        assert_eq!(
            host_platform_probes::count(),
            0,
            "容器档位 launch_app 落到了宿主平台层"
        );
        assert!(!reply.contains("It is on display"), "{reply}");
        assert!(reply.contains("XTerm"), "回复里要有启动的应用名: {reply}");
        crate::env::session_env::release(cid);
    }

    /// 入口级验证：容器档位的 `list_apps` 列的是容器清单，按容器 OS（Linux）渲染。
    #[test]
    fn container_list_apps_reads_container_catalog() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-container-list-apps";
        crate::agents::computer::tools::test_env::ContainerTestEnv::bind(cid);
        host_platform_probes::reset();

        let reply = AppAccessTool::new()
            .execute_list_apps(
                &crate::env::session_env::env_for_conversation(cid).expect("容器环境"),
                &serde_json::json!({ "goal": "看看有什么应用", "_conversation_id": cid }),
            )
            .expect("容器档位 list_apps 必须返回");

        assert_eq!(host_platform_probes::count(), 0);
        assert!(
            reply.to_lowercase().contains("chromium"),
            "Running 段要报出正在跑的 chromium 窗口: {reply}"
        );
        assert!(reply.contains("XTerm -- xterm"), "{reply}");
        assert!(reply.contains("Google Chrome -- google-chrome"), "{reply}");
        // 容器是 Linux 桌面：Launchable 段用 `Name -- id`，不是 macOS 的 `Name — bundle.id`。
        assert!(
            reply.contains("Launchable (pass the value after `--` to launch_app's `app`)"),
            "段首要说清 app 参数取哪一列: {reply}"
        );
        assert!(
            reply.contains("Unmatched window classes: chromium"),
            "窗口类名对不上任何条目时必须显式说明，不能静默给空清单: {reply}"
        );
        assert!(
            reply.contains("(Google Chrome declares \"google-chrome\")"),
            "要说明是「有条目但声明对不上」，而不是「没有这个应用」: {reply}"
        );
        assert!(
            !reply.contains("Chromium — "),
            "容器清单不该按 macOS 的 bundle id 格式渲染: {reply}"
        );
        crate::env::session_env::release(cid);
    }
}
