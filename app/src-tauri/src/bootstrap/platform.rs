//! Platform resources initialized before services or background workers.
#[cfg(desktop)]
use crate::{
    desktop_lifecycle, desktop_notifications, desktop_preferences, desktop_tray,
    native_localization,
};
#[cfg(desktop)]
use tauri::Manager;

/// Initialize COM in Multi-Threaded Apartment mode on Windows worker threads.
/// Tauri's main thread uses STA (required for WebView2/DragDrop), so any spawned
/// background threads that touch COM APIs (e.g., Actix, Tokio, networking)
/// must explicitly init COM as MTA to avoid OLE_E_WRONGCOMPOBJ / RPC_E_CHANGED_MODE
/// errors during startup and teardown.
#[cfg(target_os = "windows")]
pub(crate) fn init_com_on_worker_thread() {
    extern "system" {
        fn CoInitializeEx(reserved: *const std::ffi::c_void, coinit: u32) -> i32;
    }
    const COINIT_MULTITHREADED: u32 = 0x0;
    // HRESULT codes
    const S_OK: i32 = 0;
    const S_FALSE: i32 = 1;
    const RPC_E_CHANGED_MODE: i32 = -2147417850; // 0x80010106

    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED) };
    match hr {
        S_OK | S_FALSE => {
            log::info!(
                "COM MTA initialized on worker thread (hr=0x{:x})",
                hr as u32
            );
        }
        RPC_E_CHANGED_MODE => {
            // Thread was already initialized with a different apartment model.
            // This is non-fatal; the existing mode will be used.
            log::warn!(
                "COM already initialized in a different mode on this worker thread (hr=0x{:x})",
                hr as u32
            );
        }
        _ => {
            log::error!(
                "Failed to initialize COM on worker thread (hr=0x{:x})",
                hr as u32
            );
        }
    }
}

#[cfg(desktop)]
pub(super) fn initialize_desktop(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let preferences =
        desktop_preferences::DesktopPreferencesState::load(app.handle()).map_err(|error| {
            log::error!("Failed to initialize desktop preferences: {error}");
            error
        })?;
    app.manage(preferences);
    let system_language = tauri_plugin_os::locale();
    app.manage(native_localization::NativeLanguageState::load(
        &app.path().app_data_dir()?,
        system_language.as_deref(),
    ));
    app.manage(desktop_lifecycle::DesktopLifecycleState::default());

    match desktop_tray::initialize(app.handle()) {
        Ok(tray) => {
            app.manage(tray);
        }
        Err(error) => {
            // Close-to-background remains disabled because tray_ready
            // was never set. The visible app is still fully usable.
            log::error!("System tray is unavailable; background close is disabled: {error}");
        }
    }

    let notifications = desktop_notifications::DesktopNotificationCoordinator::initialize(
        app.handle(),
    )
    .map_err(|error| {
        log::error!("Failed to initialize desktop notifications: {error}");
        error
    })?;
    app.manage(notifications);
    Ok(())
}
