//! Keep macOS Esc from leaving OS-level window fullscreen while a fullscreen
//! overlay (image preview, diagram zoom) is open.
//!
//! In native fullscreen macOS handles Esc at the window level before the web
//! view sees a DOM keydown, so the overlay cannot consume it and the window
//! leaves fullscreen. While an overlay holds the guard, a local NSEvent monitor
//! swallows Esc and emits `escape-guard://escape`; the frontend closes the
//! overlay and fullscreen stays put.

use std::sync::atomic::{AtomicBool, Ordering};
use tauri::AppHandle;
#[cfg(target_os = "macos")]
use tauri::Emitter;

pub const ESCAPE_GUARD_EVENT: &str = "escape-guard://escape";
/// macOS virtual key code for Escape.
#[cfg(target_os = "macos")]
const ESCAPE_KEY_CODE: u16 = 53;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
static INSTALLED: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn set_escape_guard(app: AppHandle, active: bool) -> Result<(), String> {
    ACTIVE.store(active, Ordering::SeqCst);

    #[cfg(target_os = "macos")]
    if active && !INSTALLED.load(Ordering::SeqCst) {
        let app_for_block = app.clone();
        app.run_on_main_thread(move || {
            if INSTALLED.swap(true, Ordering::SeqCst) {
                return;
            }
            use block2::{DynBlock, RcBlock};
            use objc2_app_kit::{NSEvent, NSEventMask};
            use std::ptr::NonNull;

            let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
                let ev = unsafe { event.as_ref() };
                if ACTIVE.load(Ordering::SeqCst) && ev.keyCode() == ESCAPE_KEY_CODE {
                    let _ = app_for_block.emit(ESCAPE_GUARD_EVENT, ());
                    return std::ptr::null_mut();
                }
                event.as_ptr()
            });
            let block_ref: &DynBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent> = &block;
            let monitor = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::KeyDown,
                    block_ref,
                )
            };
            if monitor.is_none() {
                INSTALLED.store(false, Ordering::SeqCst);
                log::warn!("escape guard: failed to install local key monitor");
                return;
            }
            // Installed for the app lifetime; ACTIVE gates whether Esc is
            // swallowed. Leak the opaque monitor token so the registration
            // stays alive.
            std::mem::forget(monitor);
        })
        .map_err(|e| format!("escape guard: run_on_main_thread failed: {e}"))?;
    }

    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}
