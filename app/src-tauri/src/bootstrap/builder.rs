//! Plugin order is part of startup ownership and single-instance behavior.
use crate::commands;
#[cfg(desktop)]
use crate::desktop_lifecycle;
use tauri::Manager;

pub(crate) fn builder() -> tauri::Builder<tauri::Wry> {
    let builder = tauri::Builder::default().on_page_load(|view, page| {
        if matches!(page.event(), tauri::webview::PageLoadEvent::Started) {
            commands::archive::release_document_archives(&mut view.resources_table());
        }
    });

    // This must be the first desktop plugin so a secondary process cannot
    // initialize its own transfer engine before it is redirected here.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        if let Err(error) = desktop_lifecycle::show_main_window(
            app,
            desktop_lifecycle::DesktopNavigationRequest::home(),
        ) {
            log::warn!("Could not restore the existing application instance: {error}");
        }
    }));

    let builder = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_clipboard_manager::init());

    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_notification::init());

    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_window_state::Builder::default().build());
    builder
}
