//! Main window navigation / popup policy:
//! - Keep SPA / local origins in the webview.
//! - Open other http(s) links in the OS default browser.
//! - Allow WeCom bot QR auth popups (`work.weixin.qq.com`) as in-app windows.

use std::sync::atomic::{AtomicU64, Ordering};

use pointer_core::platform_auth::open_url_in_browser;
use tauri::{
    utils::config::{WebviewUrl, WindowConfig},
    webview::{NewWindowFeatures, NewWindowResponse, WebviewWindowBuilder},
    App, Url, Wry,
};

static POPUP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn is_allowed_popup_url(url: &Url) -> bool {
    matches!(url.host_str(), Some("work.weixin.qq.com"))
}

fn is_app_internal_navigation(url: &Url) -> bool {
    match url.scheme() {
        "http" | "https" => matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "tauri.localhost")
        ),
        // Custom protocols (tauri/asset), blank pages, etc. stay in-webview.
        _ => true,
    }
}

fn open_http_url_in_browser(url: &Url) {
    let url_str = url.as_str();
    match open_url_in_browser(url_str) {
        Ok(()) => log::info!("opened external url in default browser: {url_str}"),
        Err(err) => log::warn!("failed to open external url in browser ({url_str}): {err:#}"),
    }
}

fn handle_navigation(url: &Url) -> bool {
    if is_app_internal_navigation(url) {
        return true;
    }
    if matches!(url.scheme(), "http" | "https") {
        open_http_url_in_browser(url);
        return false;
    }
    log::warn!("blocked unexpected webview navigation: {url}");
    false
}

fn handle_new_window(
    app_handle: &tauri::AppHandle,
    url: Url,
    features: NewWindowFeatures,
) -> NewWindowResponse<Wry> {
    if is_allowed_popup_url(&url) {
        let label = format!("popup-{}", POPUP_COUNTER.fetch_add(1, Ordering::Relaxed));
        return match WebviewWindowBuilder::new(app_handle, &label, WebviewUrl::External(url))
            .window_features(features)
            .title("企业微信授权")
            .decorations(true)
            .resizable(false)
            .build()
        {
            Ok(window) => {
                log::info!("popup window created: {label}");
                NewWindowResponse::Create { window }
            }
            Err(err) => {
                log::warn!("popup window create failed ({label}): {err}");
                NewWindowResponse::Deny
            }
        };
    }

    if matches!(url.scheme(), "http" | "https") {
        open_http_url_in_browser(&url);
        return NewWindowResponse::Deny;
    }

    log::warn!("popup blocked: disallowed url {url}");
    NewWindowResponse::Deny
}

/// Gap (logical px) kept between the main window and the monitor work area on
/// each side, so the frame / shadow never covers window content.
const WORK_AREA_PADDING: f64 = 8.0;

/// Main window geometry derived from the configured size and the monitor work area.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MainWindowGeometry {
    width: f64,
    height: f64,
    min_width: f64,
    min_height: f64,
    /// Top-left anchor (logical px), set only when the window had to shrink.
    /// Screens that already fit keep the platform default position.
    position: Option<(f64, f64)>,
}

/// Shrink `config` so the window fits the monitor work area (all values logical px).
///
/// Clinic machines run 1024×768 / 800×600 screens where the configured
/// 1280×820 window hangs off the work area and the sidebar footer (account /
/// settings entry) ends up unreachable. Sizes that already fit are returned
/// untouched, so large screens keep the configured size and position.
fn fit_to_work_area(
    config: &WindowConfig,
    work_area_width: f64,
    work_area_height: f64,
    work_area_x: f64,
    work_area_y: f64,
) -> MainWindowGeometry {
    let available_width = (work_area_width - 2.0 * WORK_AREA_PADDING).max(1.0);
    let available_height = (work_area_height - 2.0 * WORK_AREA_PADDING).max(1.0);

    let width_clamped = config.width > available_width;
    let height_clamped = config.height > available_height;
    let width = if width_clamped {
        available_width.floor()
    } else {
        config.width
    };
    let height = if height_clamped {
        available_height.floor()
    } else {
        config.height
    };

    // A minimum size larger than the screen would keep the window at the old
    // size (window managers clamp every resize to it), so cap it as well.
    let min_width = config.min_width.unwrap_or(0.0).min(width);
    let min_height = config.min_height.unwrap_or(0.0).min(height);

    MainWindowGeometry {
        width,
        height,
        min_width,
        min_height,
        position: (width_clamped || height_clamped)
            .then_some((work_area_x + WORK_AREA_PADDING, work_area_y + WORK_AREA_PADDING)),
    }
}

/// Fit the configured main window to the primary monitor work area.
///
/// Returns `None` when the monitor cannot be queried, leaving the configured
/// size untouched. Only the first window creation is handled; monitor hot-plug
/// is out of scope.
fn main_window_geometry(app: &App, config: &WindowConfig) -> Option<MainWindowGeometry> {
    let monitor = match app.primary_monitor() {
        Ok(monitor) => monitor?,
        Err(err) => {
            log::warn!("main window: primary monitor unavailable ({err}); keeping configured size");
            return None;
        }
    };
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    // Monitor metrics are physical pixels; window config is logical.
    let size = area.size.to_logical::<f64>(scale);
    let origin = area.position.to_logical::<f64>(scale);
    Some(fit_to_work_area(
        config,
        size.width,
        size.height,
        origin.x,
        origin.y,
    ))
}

/// Create the main window from config with external-link + WeCom popup handlers.
pub fn create_main_window(app: &App) -> Result<(), String> {
    let main_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .ok_or_else(|| "main window config not found".to_string())?
        .clone();

    let app_handle = app.handle().clone();
    // Composer OS file drop needs drag_drop_enabled=true (tauri.conf default).
    // false disables native handler; HTML5 drop is unreliable for Finder/Explorer in WebView.
    log::info!(
        "main window drag_drop_enabled={}",
        main_config.drag_drop_enabled
    );
    let mut builder = WebviewWindowBuilder::from_config(app, &main_config)
        .map_err(|e| format!("main window builder: {e}"))?;

    // Small screens (1024×768 / 800×600) cannot hold the configured 1280×820:
    // shrink to the monitor work area so the sidebar footer stays clickable.
    if let Some(geometry) = main_window_geometry(app, &main_config) {
        if let Some((x, y)) = geometry.position {
            log::info!(
                "main window shrunk to {}x{} at ({x}, {y}) to fit monitor work area (config {}x{})",
                geometry.width,
                geometry.height,
                main_config.width,
                main_config.height
            );
            builder = builder
                .inner_size(geometry.width, geometry.height)
                .min_inner_size(geometry.min_width, geometry.min_height)
                .position(x, y);
        }
    }

    builder
        .on_navigation(|url| handle_navigation(url))
        .on_new_window(move |url, features| handle_new_window(&app_handle, url, features))
        .build()
        .map_err(|e| format!("main window build: {e}"))?;

    log::info!("main window created with external-link and popup handlers");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Configured main window: 1280×820 with a 960×640 minimum.
    fn main_window_config() -> WindowConfig {
        WindowConfig {
            width: 1280.0,
            height: 820.0,
            min_width: Some(960.0),
            min_height: Some(640.0),
            ..Default::default()
        }
    }

    #[test]
    fn keeps_configured_size_on_large_screens() {
        let geometry = fit_to_work_area(&main_window_config(), 1920.0, 1040.0, 0.0, 0.0);
        assert_eq!(geometry.width, 1280.0);
        assert_eq!(geometry.height, 820.0);
        assert_eq!(geometry.min_width, 960.0);
        assert_eq!(geometry.min_height, 640.0);
        assert_eq!(
            geometry.position, None,
            "large screens keep the platform default position"
        );
    }

    #[test]
    fn shrinks_to_800x600_work_area() {
        // 800×600 screen with a 40px taskbar → 800×560 work area.
        let geometry = fit_to_work_area(&main_window_config(), 800.0, 560.0, 0.0, 0.0);
        assert_eq!(geometry.width, 784.0);
        assert_eq!(geometry.height, 544.0);
        assert_eq!(
            geometry.min_width, 784.0,
            "min width must not exceed the shrunk width, otherwise the window grows back"
        );
        assert_eq!(geometry.min_height, 544.0);
        assert_eq!(geometry.position, Some((8.0, 8.0)));
    }

    #[test]
    fn shrinks_to_1024x768_work_area() {
        // 1024×768 screen with a 40px taskbar → 1024×728 work area.
        let geometry = fit_to_work_area(&main_window_config(), 1024.0, 728.0, 0.0, 0.0);
        assert_eq!(geometry.width, 1008.0);
        assert_eq!(geometry.height, 712.0);
        assert_eq!(geometry.position, Some((8.0, 8.0)));
    }

    #[test]
    fn clamps_only_the_axis_that_overflows() {
        // Wide but short work area: width fits, height does not.
        let geometry = fit_to_work_area(&main_window_config(), 1600.0, 700.0, 0.0, 0.0);
        assert_eq!(geometry.width, 1280.0);
        assert_eq!(geometry.height, 684.0);
        assert_eq!(geometry.min_height, 640.0);
        assert_eq!(geometry.position, Some((8.0, 8.0)));
    }

    #[test]
    fn anchors_shrunk_window_inside_offset_work_area() {
        // Secondary display to the right: work area starts at x=1024.
        let geometry = fit_to_work_area(&main_window_config(), 1024.0, 728.0, 1024.0, 0.0);
        assert_eq!(geometry.position, Some((1032.0, 8.0)));
    }

    #[test]
    fn ignores_tiny_work_area_without_panicking() {
        let geometry = fit_to_work_area(&main_window_config(), 4.0, 4.0, 0.0, 0.0);
        assert_eq!(geometry.width, 1.0);
        assert_eq!(geometry.height, 1.0);
        assert_eq!(geometry.min_width, 1.0);
        assert_eq!(geometry.min_height, 1.0);
    }
}
