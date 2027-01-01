mod channel_commands;
mod server_admin_commands;
mod channel_monitor;
mod cloud_commands;
mod commands;
mod escape_guard;
mod platform_auth_gate;
#[cfg(target_os = "macos")]
mod macos_computer_permissions;
#[cfg(target_os = "macos")]
mod macos_permission_commands;
#[cfg(target_os = "macos")]
mod macos_traffic_lights;
mod perf_commands;
mod platform_commands;
mod login_window;
mod popup_windows;
mod task_complete_sound;
mod updater_commands;
mod window_chrome_commands;

use pointer_channels::adapters::register_builtin_channels;
use pointer_channels::{ChannelGateway, ChannelRegistry};
use pointer_core::chat_service::AppState;
use pointer_core::models::StreamEvent;
use pointer_core::skills::external::{sync_bundled_skill_dirs, system_skills_dir};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::{path::PathBuf, sync::Arc};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::WindowEvent;
use tauri::{Emitter, Manager, RunEvent};

#[cfg(target_os = "macos")]
fn traffic_light_inset_log_level(label: &'static str) -> Option<log::Level> {
    match label {
        // Routine repair / delayed passes — too noisy at INFO during resize and reapply storms.
        "reapply-delayed-50"
        | "reapply-delayed-200"
        | "reapply-delayed-500"
        | "window-resized"
        | "scale-factor-changed"
        | "window-focused" => None,
        _ => Some(log::Level::Debug),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn apply_macos_traffic_light_inset(
    win: &tauri::WebviewWindow<tauri::Wry>,
    label: &'static str,
) {
    use tauri::LogicalPosition;

    let Ok(ns_window) = win.ns_window() else {
        log::warn!("macOS window chrome: ns_window unavailable ({label})");
        return;
    };
    macos_traffic_lights::apply_inset(
        ns_window,
        LogicalPosition::new(macos_traffic_lights::INSET_X, macos_traffic_lights::INSET_Y),
    );
    if let Some(level) = traffic_light_inset_log_level(label) {
        log::log!(
            level,
            "macOS traffic lights inset applied ({label}, x={}, y={})",
            macos_traffic_lights::INSET_X,
            macos_traffic_lights::INSET_Y
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn reapply_macos_window_chrome(win: &tauri::WebviewWindow<tauri::Wry>) {
    if window_chrome_commands::is_computer_compact_chrome_active() {
        return;
    }
    apply_macos_overlay_chrome_api(win);

    schedule_macos_overlay_chrome_pass(win, "reapply-delayed-50", 50);
    schedule_macos_overlay_chrome_pass(win, "reapply-delayed-200", 200);
    schedule_macos_overlay_chrome_pass(win, "reapply-delayed-500", 500);
}

#[cfg(target_os = "macos")]
static MACOS_CHROME_REPAIR_GEN: AtomicU64 = AtomicU64::new(0);

/// Re-apply overlay title bar + traffic-light inset without toggling decorations.
#[cfg(target_os = "macos")]
pub(crate) fn repair_macos_overlay_chrome(
    win: &tauri::WebviewWindow<tauri::Wry>,
    label: &'static str,
) {
    if window_chrome_commands::is_computer_compact_chrome_active() {
        return;
    }

    let win_thread = win.clone();
    let win_inset = win.clone();
    if let Err(e) = win_thread.run_on_main_thread(move || {
        if window_chrome_commands::is_computer_compact_chrome_active() {
            return;
        }
        if let Ok(ns_window) = win_inset.ns_window() {
            macos_traffic_lights::apply_overlay_titlebar(ns_window);
            macos_traffic_lights::set_traffic_lights_visible(ns_window, true);
            macos_traffic_lights::enable_window_dragging(ns_window);
            apply_macos_traffic_light_inset(&win_inset, label);
        }
    }) {
        log::warn!("macOS window chrome: repair run_on_main_thread failed ({label}): {e}");
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn schedule_macos_overlay_chrome_repair(
    win: &tauri::WebviewWindow<tauri::Wry>,
    reason: &'static str,
) {
    if window_chrome_commands::is_computer_compact_chrome_active() {
        return;
    }

    let gen = MACOS_CHROME_REPAIR_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let win = win.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        if MACOS_CHROME_REPAIR_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        repair_macos_overlay_chrome(&win, reason);
    });
}

#[cfg(target_os = "macos")]
fn apply_macos_overlay_chrome_api(win: &tauri::WebviewWindow<tauri::Wry>) {
    if window_chrome_commands::is_computer_compact_chrome_active() {
        return;
    }
    use tauri::TitleBarStyle;

    if let Err(e) = win.set_decorations(true) {
        log::warn!("macOS window chrome: set_decorations(true) failed: {e}");
    }
    if let Err(e) = win.set_title_bar_style(TitleBarStyle::Overlay) {
        log::warn!("macOS window chrome: set_title_bar_style(Overlay) failed: {e}");
    }
    if let Err(e) = win.set_title("Pointer Render") {
        log::warn!("macOS window chrome: set_title failed: {e}");
    }

    let win_initial = win.clone();
    if let Err(e) = win.run_on_main_thread(move || {
        if window_chrome_commands::is_computer_compact_chrome_active() {
            return;
        }
        if let Ok(ns_window) = win_initial.ns_window() {
            macos_traffic_lights::set_compact_surface(ns_window, false);
            macos_traffic_lights::apply_overlay_titlebar(ns_window);
            macos_traffic_lights::set_traffic_lights_visible(ns_window, true);
            apply_macos_traffic_light_inset(&win_initial, "reapply");
        }
    }) {
        log::warn!("macOS window chrome: run_on_main_thread failed: {e}");
    }
}

#[cfg(target_os = "macos")]
fn schedule_macos_overlay_chrome_pass(
    win: &tauri::WebviewWindow<tauri::Wry>,
    label: &'static str,
    delay_ms: u64,
) {
    use std::time::Duration;
    use tauri::TitleBarStyle;

    let win_delayed = win.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        if window_chrome_commands::is_computer_compact_chrome_active() {
            return;
        }
        let _ = win_delayed.set_title_bar_style(TitleBarStyle::Overlay);
        let win_apply = win_delayed.clone();
        let _ = win_delayed.run_on_main_thread(move || {
            if window_chrome_commands::is_computer_compact_chrome_active() {
                return;
            }
            if let Ok(ns_window) = win_apply.ns_window() {
                macos_traffic_lights::apply_overlay_titlebar(ns_window);
                macos_traffic_lights::set_traffic_lights_visible(ns_window, true);
            }
            apply_macos_traffic_light_inset(&win_apply, label);
        });
    });
}

#[cfg(target_os = "macos")]
fn configure_macos_window_chrome(app: &tauri::App) {
    let Some(win) = app.get_webview_window("main") else {
        log::warn!("macOS window chrome: main window not found");
        return;
    };
    reapply_macos_window_chrome(&win);

    let win_for_events = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Resized(_) => {
            schedule_macos_overlay_chrome_repair(&win_for_events, "window-resized");
        }
        WindowEvent::ScaleFactorChanged { .. } => {
            schedule_macos_overlay_chrome_repair(&win_for_events, "scale-factor-changed");
        }
        WindowEvent::Focused(true) => {
            schedule_macos_overlay_chrome_repair(&win_for_events, "window-focused");
        }
        _ => {}
    });

    log::info!("macOS window chrome: native traffic lights enabled (decorations + overlay)");
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 档位定型放在第一句：桌面壳不加载 `.env`，进程启动时 `POINTER_API_BASE` /
    // `POINTER_DEPLOYMENT_MODE` 已就绪，不存在"读到半套配置"的窗口。
    // 放在这里而不是 setup 之前，是为了让「任何代码都不可能在定型前读档位」
    // 由调用顺序变成结构性事实——不依赖后续维护者记得别在前面加读取。
    pointer_core::deployment_mode::init_from_env();
    // 桌面壳入口：先声明进程形态，档位判定与库打开都按桌面口径。
    pointer_core::process_entry::set(pointer_core::process_entry::ProcessEntry::Desktop);
    pointer_core::logging::init_backtrace_defaults();
    // 进程级上下文：宿主资源的唯一来源（docs/zh-CN/design/session-environment-context.md 4.2）。
    pointer_core::host::init_process_ctx();
    pointer_core::tls::ensure_rustls_crypto_provider();

    // 上次异常退出可能留下已停止的沙箱容器；只清 `status=exited` 的，不动在跑的。
    std::thread::spawn(|| pointer_core::env::session_env::cleanup_docker_orphans());

    // 发布版默认不含 `pointer_core::provider=debug`；调试模式或 dev 构建见 `logging::default_runtime_log_filter`。
    let default_log_filter = pointer_core::logging::default_runtime_log_filter();
    let log_dir = pointer_core::logging::desktop_log_dir();
    if let Err(err) = pointer_core::logging::init_runtime_logging(&log_dir, default_log_filter) {
        eprintln!(
            "Pointer: file logging unavailable ({err}); logs are stderr-only. log_dir={}",
            log_dir.display()
        );
        pointer_core::logging::init_stderr_only_logging(default_log_filter);
        pointer_core::logging::install_panic_hook();
    }

    pointer_core::provider::set_llm_user_agent("pointer-app")
        .expect("static desktop LLM User-Agent must be valid");

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            // 整个 setup 都进入 Tauri 的 tokio 运行时上下文。
            // core 的后台循环（lane reconcile / MCP watchdog / idle job push）用裸 `tokio::spawn` 启动。
            // `.setup()` 跑在 UI 线程且没有运行时上下文，不进入就会 panic。
            // `handle()` 返回临时值，必须先绑定再 `enter()`；guard 只作用于当前线程。
            let rt = tauri::async_runtime::handle();
            let _rt_guard = rt.inner().enter();

            popup_windows::create_main_window(app)
                .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

            // 开发构建加标题后缀：同一台机器上正式版和调试版可能同时在跑，
            // 标题一样就分不清该操作哪个窗口。
            if cfg!(debug_assertions) {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_title("Pointer · AI 工作台 · 开发版");
                }
            }

            // Close button minimizes to tray instead of quitting.
            // Restore: tray left-click / tray menu「显示」; on macOS also Dock icon (`RunEvent::Reopen`).
            // Quit: tray menu「退出」.
            if let Some(win) = app.get_webview_window("main") {
                let win_close = win.clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win_close.hide();
                        log::info!("main window hidden to tray (close intercepted)");
                    }
                });
            }

            {
                let show_item = match MenuItemBuilder::with_id("show", "显示 Pointer").build(app) {
                    Ok(item) => item,
                    Err(e) => {
                        log::warn!("tray: menu item 'show' failed: {e}");
                        return Ok(());
                    }
                };
                let quit_item = match MenuItemBuilder::with_id("quit", "退出").build(app) {
                    Ok(item) => item,
                    Err(e) => {
                        log::warn!("tray: menu item 'quit' failed: {e}");
                        return Ok(());
                    }
                };
                let menu = match MenuBuilder::new(app).item(&show_item).separator().item(&quit_item).build() {
                    Ok(m) => m,
                    Err(e) => {
                        log::warn!("tray: menu build failed: {e}");
                        return Ok(());
                    }
                };
                let icon = match tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png")) {
                    Ok(icon) => icon,
                    Err(e) => {
                        log::warn!("tray: icon load failed: {e}");
                        return Ok(());
                    }
                };
                match TrayIconBuilder::new()
                    .icon(icon)
                    .tooltip("Pointer")
                    .menu(&menu)
                    .on_menu_event(|app, event| {
                        match event.id().as_ref() {
                            "show" => show_main_window(app),
                            "quit" => {
                                app.exit(0);
                            }
                            _ => {}
                        }
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event {
                            show_main_window(tray.app_handle());
                        }
                    })
                    .build(app)
                {
                    Ok(_tray) => {
                        // keep alive for the lifetime of the app
                        std::mem::forget(_tray);
                    }
                    Err(e) => {
                        log::warn!("tray: TrayIconBuilder failed: {e}");
                    }
                }
            }

            #[cfg(target_os = "macos")]
            configure_macos_window_chrome(app);

            #[cfg(any(target_os = "windows", target_os = "linux"))]
            {
                use tauri::Manager;
                if let Some(win) = app.get_webview_window("main") {
                    window_chrome_commands::configure_frameless_window_chrome(&win);
                } else {
                    log::warn!("frameless window chrome: main window not found at startup");
                }
            }

            if let Err(err) = install_bundled_skills(app) {
                log::warn!("install bundled skills failed: {err}");
            }
            // 随包系统连接器：资源目录 `system-connectors/` → `{app_data}/system-connectors`
            // （`connectors/system` 桶软链到该共享目录）。
            if let Err(err) = install_bundled_system_connectors(app) {
                log::warn!("install bundled system connectors failed: {err}");
            }
            // 桌面三桶：`{pointer_home}/skills/{user,system,org}`（system / org 软链到
            // 共享缓存）。必须在 bundled skills 同步之后：软链目标此时才有内容。
            // 服务端入口不走这里——它按用户档位建树（`ensure_user_layout`）。
            if let Err(err) = pointer_core::skills::external::ensure_host_skill_buckets() {
                log::warn!("ensure host skill buckets failed: {err:#}");
            }
            // 连接器三桶：`{home}/.pointer/connectors/{user,system,org}`（`system` 软链到
            // `{app_data}/system-connectors`，`org` 软链到共享市场包目录）。
            if let Err(err) = pointer_core::connectors::registry::ensure_host_connector_buckets() {
                log::warn!("ensure host connector buckets failed: {err:#}");
            }
            // 升级后的一次性迁移：扁平 `{pointer_home}/skills/<id>` 搬进三桶（幂等）。
            // 必须在建桶之后：`org` / `system` 软链此时才在，落点才对。
            if let Err(err) = pointer_core::skills::migrate::migrate_flat_skills_into_buckets() {
                log::warn!("skills migrate failed: {err:#}");
            }
            // 桌面端入口：显式声明本进程的操作者。standalone 单用户部署下
            // 所有用户级设置都属于本地操作者（`"local"`）；库内部不再自行回落，
            // 这里就是唯一赋值点。managed 桌面端未登录时无归属，按默认值启动。
            let _boot_operator = pointer_core::deployment_mode::is_standalone().then(|| {
                pointer_core::session_user_env::SessionUserIdGuard::enter(
                    pointer_core::platform_auth::LOCAL_USER_ID.to_string(),
                )
            });
            // 会话库打不开就让启动失败：不降级临时库，原因写进日志与错误信息。
            let app_state = match AppState::try_new() {
                Ok(state) => Arc::new(state),
                Err(err) => {
                    log::error!("Pointer 启动失败：会话库不可用：{err:#}");
                    return Err(format!("Pointer 启动失败：会话库不可用：{err:#}").into());
                }
            };
            // 启动兜底（统一入口）：把已启用普通插件的技能合并进 general 启用列表（专家技能只走召唤）。
            if let Err(err) = app_state.init_launch() {
                log::warn!("plugin skill reconcile at startup failed: {err}");
            }
            // 技能目录搬进三桶后，项目/会话里存的工作区路径会悬空（打开就报
            // `workspaceRoot does not exist`）。必须在会话库就绪之后修，幂等。
            if let Err(err) =
                pointer_core::skills::migrate::repair_workspace_references_after_migration()
            {
                log::warn!("skills workspace remap failed: {err:#}");
            }
            drop(_boot_operator);
            app.manage(app_state.clone());
            app.manage(updater_commands::PendingUpdateState::default());
            // Build the channel gateway BEFORE the dispatcher so the dispatcher
            // can register the Run → IM delivery hook (`ImDeliverHook`) with a
            // handle to the gateway. The `im_send` tool is also registered here
            // (via `install_channel_outbound_bridge`) so agents can push to IM
            // dynamically during a run.
            let mut channel_registry = ChannelRegistry::new();
            register_builtin_channels(&mut channel_registry);
            let channel_gateway = Arc::new(
                ChannelGateway::new(app_state.clone(), channel_registry)
                    .map_err(|e| format!("channel gateway init failed: {e:#}"))?,
            );
            pointer_channels::install_channel_outbound_bridge(
                channel_gateway.clone(),
                app_state.tools.clone(),
            );
            // Build the singleton run dispatcher (unified callable / event
            // trigger entry) backed by this AppState. All trigger sources
            // (IPC `send_chat`, HTTP Runs API, webhooks, cron, IM, internal)
            // route through it. Built-in lifecycle hooks are pre-registered
            // inside `build_dispatcher_with_extra_finished_hooks`; the
            // `ImDeliverHook` is appended so cron / HTTP / webhook runs can
            // push their final reply to IM.
            let dispatcher = Arc::new(
                app_state.build_dispatcher_with_extra_finished_hooks(vec![
                    std::sync::Arc::new(
                        pointer_channels::im_deliver_hook::ImDeliverHook::new(
                            channel_gateway.clone(),
                        ),
                    ),
                ]),
            );
            app.manage(dispatcher.clone());
            // Phase 5: cron scheduler. Desktop defaults ON (same as the
            // server / web host). Disable via `POINTER_SCHEDULER_ENABLED=0`.
            // The scheduler reuses the same dispatcher + store.
            let scheduler_on = std::env::var("POINTER_SCHEDULER_ENABLED")
                .map(|v| v != "0" && v.to_ascii_lowercase() != "false")
                .unwrap_or(true);
            if scheduler_on {
                // ticker 走 `tauri::async_runtime::spawn`，而不是 `Scheduler::start`。
                // 后者内部是裸 `tokio::spawn`，只在 setup 线程的运行时 guard 内有效。
                // 跨线程 / 长生命周期的任务一律用 `tauri::async_runtime::spawn`。
                let scheduler = Arc::new(pointer_core::scheduler::Scheduler::new(
                    app_state.clone(),
                    dispatcher.clone(),
                ));
                tauri::async_runtime::spawn(scheduler.clone().run());
                app.manage(scheduler);
                log::info!("desktop: cron scheduler enabled (ticker started)");
            } else {
                log::info!("desktop: cron scheduler disabled by POINTER_SCHEDULER_ENABLED=0");
            }
            let stream_app = app.handle().clone();
            pointer_core::stream_broadcast::subscribe_stream(Arc::new(move |item| {
                if let Err(e) = stream_app.emit(commands::STREAM_EVENT, item.event) {
                    log::warn!("stream broadcast emit failed: {e}");
                }
            }));
            let monitor_handle =
                channel_monitor::ChannelMonitorHandle::new();
            let monitor_supervisor = monitor_handle.supervisor();
            // `MonitorSupervisor::start` 自行解析运行时（`try_current` + 独立运行时兜底）。
            // 因为它也可能在 setup 之外的线程被调用，不能只依赖 setup 线程的 guard。
            monitor_handle.start(channel_gateway.clone());
            app.manage(channel_gateway.clone());
            app.manage(Arc::new(monitor_handle));
            let auth = app_state.platform_auth.clone();
            let app_for_creds = app_state.clone();
            let gateway_for_login = channel_gateway.clone();
            let monitor_supervisor_for_login = monitor_supervisor.clone();
            tauri::async_runtime::spawn(async move {
                app_for_creds.start_background_tasks();
                match auth.load_persisted_session().await {
                    Ok(Some(creds)) => app_for_creds.apply_login_credentials(&creds),
                    Ok(None) => {}
                    Err(e) => log::warn!("platform_auth: persisted session load failed: {e}"),
                }
                match gateway_for_login.sync_desktop_owner() {
                    Ok(Some(owner)) => {
                        log::info!(
                            "channels: desktop owner synced after session load owner={}",
                            owner.as_str()
                        );
                        monitor_supervisor_for_login.restart(gateway_for_login.clone());
                    }
                    Ok(None) => {}
                    Err(e) => log::warn!("channels: desktop owner sync failed: {e:#}"),
                }
                // 登录 / 会话环境就绪后装配已启用插件（工具 / 技能 / 钩子）：
                // 进程重启后不必再点一次「启用」。失败只记 warn，原因随错误带出。
                let owner =
                    pointer_core::platform_auth::owner_user_id(&app_for_creds.platform_auth)
                        .unwrap_or_default();
                if let Err(e) = app_for_creds.apply_plugins_for_user(&owner) {
                    log::warn!("plugins: assemble at startup failed user={owner}: {e:#}");
                }
                if let Err(e) = pointer_core::token_usage_store::finalize_all_stale_accum() {
                    log::warn!("token_usage_store: startup finalize stale failed: {e}");
                }
                if let Err(e) = pointer_core::token_usage_store::flush_pending_reports(&auth).await {
                    log::warn!("token_usage_store: startup flush failed: {e}");
                }
                match pointer_core::token_usage_store::count_unsent_reports() {
                    Ok(n) if n > 0 => log::warn!(
                        "token_usage_store: {n} pending usage report(s) still waiting to upload — restart after login or use flush when online"
                    ),
                    Ok(_) => {}
                    Err(e) => log::warn!("token_usage_store: count pending failed: {e}"),
                }
            });
            app.manage(Arc::new(
                pointer_channels::adapters::weixin::qr_login::QrLoginState::new(),
            ));
            app.manage(Arc::new(
                pointer_channels::registration::ChannelRegistrationState::with_completion(
                    channel_gateway,
                    monitor_supervisor,
                ),
            ));
            let handle = app.handle().clone();
            match pointer_core::agents::computer::capture_debug::purge_computer_captures_older_than_days(
                pointer_core::agents::computer::capture_debug::CAPTURE_RETENTION_DAYS,
            ) {
                Ok(removed) if removed > 0 => {
                    if let Err(e) = handle.emit(
                        commands::STREAM_EVENT,
                        StreamEvent::UiToast {
                            conversation_id: String::new(),
                            message: "截图过期已清理".into(),
                            level: "warning".into(),
                        },
                    ) {
                        log::warn!("emit capture purged toast failed: {e}");
                    }
                }
                Ok(_) => {}
                Err(e) => log::warn!("computer capture purge failed: {e}"),
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::send_chat,
            commands::cancel_chat,
            commands::cancel_background_jobs,
            task_complete_sound::play_task_complete_chime,
            commands::list_workspace_directory,
            commands::search_workspace_entries,
            commands::read_workspace_file,
            commands::delete_workspace_path,
            commands::workspace_policy,
            commands::workspace_list_dirs,
            commands::workspace_create_dir,
            commands::workspace_select,
            commands::worktree_create,
            commands::worktree_inspect,
            commands::get_sandbox_desktop,
            commands::set_sandbox_desktop_active,
            commands::get_sandbox_desktop_clipboard,
            commands::set_sandbox_desktop_clipboard,
            commands::set_sandbox_desktop_size,
            commands::open_sandbox_desktop,
            commands::get_workspace_git_status,
            commands::get_workspace_git_diff,
            commands::get_turn_file_diff,
            commands::list_turn_file_changes,
            commands::save_turn_file_changes,
            commands::create_console_session,
            commands::write_console_session,
            commands::resize_console_session,
            commands::close_console_session,
            commands::abort_terminal_command,
            commands::approve_tool_call,
            commands::submit_ask_user,
            commands::submit_terminal_input,
            commands::dismiss_terminal_input,
            commands::get_settings,
            commands::update_user_settings,
            commands::update_platform_settings,
            commands::update_debug_session_settings,
            commands::set_api_key,
            commands::clear_api_key,
            commands::test_connection,
            commands::list_skills,
            commands::list_available_org_skills,
            commands::org_skill_install_status,
            commands::skill_detail_content,
            commands::skill_org_avatar,
            commands::refresh_org_catalog,
            commands::get_org_recommendations,
            commands::reload_skill_meta,
            commands::get_effective_skill_ids,
            commands::import_skill_zip,
            commands::probe_external_skills,
            commands::import_external_skills,
            commands::dismiss_external_skills_prompt,
            commands::list_plugins,
            commands::list_org_plugins,
            commands::org_plugin_avatar,
            commands::preview_org_plugin,
            commands::install_org_plugin,
            commands::enable_plugin,
            commands::disable_plugin,
            commands::uninstall_plugin,
            commands::import_plugin,
            commands::import_plugin_zip,
            commands::discover_plugins,
            commands::probe_external_plugins,
            commands::import_external_plugin,
            commands::list_mcp_servers,
            commands::save_mcp_servers,
            commands::reload_mcp_servers,
            commands::restart_mcp_server,
            commands::list_connectors,
            commands::get_connector,
            commands::rescan_connectors,
            commands::enable_connector,
            commands::disable_connector,
            commands::unbind_connector,
            commands::save_connector_token,
            commands::clear_connector_token,
            commands::connector_market_catalog,
            commands::connector_market_install,
            commands::connector_market_avatar,
            commands::connector_import_local,
            commands::authorize_connector,
            commands::connector_cli_status,
            commands::connector_cli_install,
            commands::connector_cli_auth,
            commands::connector_cli_auth_cancel,
            commands::connector_cli_install_cancel,
            commands::connector_cli_logout,
            commands::list_tools,
            commands::list_agents,
            commands::get_task_board_snapshot,
            commands::preview_computer_annotated_screen,
            commands::preview_computer_round_screen,
            commands::preview_chat_media,
            commands::get_chat_media_local_path,
            commands::preview_media_ref,
            commands::save_chat_attachment,
            commands::save_chat_attachment_from_path,
            commands::save_bytes_to_path,
            commands::reveal_in_finder,
            commands::missing_local_paths,
            commands::open_path_with_default_app,
            commands::open_chat_media,
            commands::read_local_file_for_attachment,
            commands::get_local_file_size,
            commands::list_computer_monitors,
            commands::set_computer_conversation_monitor,
            commands::confirm_computer_monitor_pick,
            commands::cancel_computer_monitor_pick,
            commands::load_conversations,
            commands::load_conversation_metas,
            commands::load_projects,
            commands::load_sidebar_projects,
            commands::load_project,
            commands::load_project_conversation_metas,
            commands::create_project,
            commands::create_directory,
            commands::update_project,
            commands::delete_project,
            commands::search_conversations,
            commands::list_conversation_search_matches,
            commands::list_conversation_outline,
            commands::set_message_milestone,
            commands::backfill_turn_elapsed,
            commands::load_conversation_message,
            commands::load_conversation_messages,
            commands::load_conversation_messages_page,
            commands::load_scoped_sub_messages_for_trace,
            commands::load_conversation_meta,
            commands::get_conversation_summons,
            commands::set_conversation_summons,
            commands::delete_conversation,
            commands::save_conversation_meta,
            commands::append_conversation_messages,
            commands::delete_conversation_messages,
            commands::list_cron_jobs,
            commands::list_cron_delivery_targets,
            commands::get_dispatcher_queue_snapshot,
            commands::create_cron_job,
            commands::update_cron_job,
            commands::delete_cron_job,
            commands::get_webhook_config,
            commands::set_webhook_source_token,
            commands::patch_webhook_source,
            commands::reveal_webhook_source_token,
            commands::clear_webhook_source_token,
            commands::clear_webhook_legacy_token,
            channel_commands::get_channels_config,
            channel_commands::update_channels_config,
            channel_commands::list_channel_status,
            channel_commands::get_channel_webhook_url,
            channel_commands::get_channel_global_settings,
            channel_commands::update_channel_global_settings,
            server_admin_commands::get_trigger_plugin_hooks_enabled,
            server_admin_commands::set_trigger_plugin_hooks_enabled,
            channel_commands::start_weixin_login,
            channel_commands::get_weixin_login_status,
            channel_commands::has_weixin_credentials,
            channel_commands::start_channel_registration,
            channel_commands::get_channel_registration_status,
            channel_commands::approve_channel_pairing,
            channel_commands::list_channel_pairing_pending,
            platform_commands::get_platform_session,
            platform_commands::get_auth_mode,
            platform_commands::open_platform_login,
            platform_commands::cancel_platform_login,
            platform_commands::refresh_platform_session,
            platform_commands::logout_platform,
            platform_commands::flush_platform_token_usage,
            platform_commands::list_token_usage,
            platform_commands::load_platform_session_persisted,
            platform_commands::load_platform_session_from_keyring,
            platform_commands::get_control_plane_base,
            cloud_commands::get_cloud_platform_me,
            #[cfg(target_os = "macos")]
            macos_permission_commands::register_macos_screen_recording_access,
            #[cfg(target_os = "macos")]
            macos_permission_commands::get_macos_computer_permissions,
            #[cfg(target_os = "macos")]
            macos_permission_commands::open_macos_computer_permission_settings,
            #[cfg(target_os = "macos")]
            macos_permission_commands::begin_macos_permission_drag_flow,
            #[cfg(target_os = "macos")]
            macos_permission_commands::dismiss_macos_permission_drag_guide,
            escape_guard::set_escape_guard,
            window_chrome_commands::set_computer_compact_chrome,
            window_chrome_commands::begin_computer_compact_window,
            window_chrome_commands::restore_computer_compact_window,
            window_chrome_commands::reapply_window_chrome,
            window_chrome_commands::place_computer_compact_window,
            updater_commands::check_for_update,
            updater_commands::download_update,
            updater_commands::pending_update_version,
            updater_commands::install_and_restart,
            updater_commands::restart_app,
            updater_commands::updater_log,
            perf_commands::perf_log,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            match event {
                // macOS: closing the red traffic light hides to tray; Dock click must reopen.
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => {
                    show_main_window(app);
                }
                RunEvent::Exit => {
                    // 退出即回收沙箱（envd + docker 两份缓存）。不清的话容器会一直
                    // 跑到下次启动的孤儿清理，而那只清 status=exited 的。
                    pointer_core::env::session_env::release_all();
                    if let Some(state) = app.try_state::<Arc<AppState>>() {
                        let auth = state.platform_auth.clone();
                        tauri::async_runtime::block_on(async {
                            if let Err(e) =
                                pointer_core::token_usage_store::finalize_all_stale_accum()
                            {
                                log::warn!("token_usage_store: exit finalize stale failed: {e}");
                            }
                            if let Err(e) =
                                pointer_core::token_usage_store::flush_pending_reports(&auth).await
                            {
                                log::warn!("token_usage_store: exit flush failed: {e}");
                            }
                        });
                    }
                }
                _ => {}
            }
        });
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        log::info!("main window restored (show + focus)");
    } else {
        log::warn!("show_main_window: main window not found");
    }
}

fn install_bundled_skills(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let mut sources = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        let bundled = resource_dir.join("skills");
        if bundled.exists() {
            sources.push(bundled);
        }
    }
    // `tauri dev` 时 resource_dir 可能无 skills；回退到仓库 skills/
    let dev_skills = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../skills");
    if dev_skills.exists() {
        sources.push(dev_skills);
    }
    if sources.is_empty() {
        log::warn!("bundled skills: no source directory found");
        return Ok(());
    }
    let installed = sync_bundled_skill_dirs(&sources)?;
    if installed.is_empty() {
        log::info!(
            "bundled skills: all present under {}",
            system_skills_dir()?.display()
        );
    } else {
        log::info!("bundled skills: installed {:?}", installed);
    }
    Ok(())
}

/// 同步随包系统连接器（`system-connectors/<id>/`）到共享系统连接器目录。
fn install_bundled_system_connectors(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let mut sources = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        let bundled = resource_dir.join("system-connectors");
        if bundled.exists() {
            sources.push(bundled);
        }
    }
    // `tauri dev` 时 resource_dir 可能无 system-connectors；回退到仓库 system-connectors/
    let dev_connectors = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../system-connectors");
    if dev_connectors.exists() {
        sources.push(dev_connectors);
    }
    if sources.is_empty() {
        log::warn!("bundled system connectors: no source directory found");
        return Ok(());
    }
    let installed = pointer_core::connectors::registry::sync_system_connector_dirs(&sources)?;
    if installed.is_empty() {
        log::info!(
            "bundled system connectors: all present under {}",
            pointer_core::connectors::registry::shared_system_connectors_dir()?.display()
        );
    } else {
        log::info!("bundled system connectors: installed {:?}", installed);
    }
    Ok(())
}
