//! Ordered graceful exit and forced/platform exit fallbacks.
use crate::{
    crypto, sync_engine, vpn_optimizer, ActixServerHandle, ApiServerLifecycle, TelegramState,
    WebDavServerLifecycle,
};
#[cfg(desktop)]
use crate::{desktop_lifecycle, desktop_power, desktop_preferences, transfer_engine};
use std::sync::{atomic::AtomicBool, Arc};
use tauri::Manager;

pub(crate) fn handle_event(
    app_handle: &tauri::AppHandle,
    event: tauri::RunEvent,
    graceful_sync_exit_started: &Arc<AtomicBool>,
) {
    #[cfg(desktop)]
    if let tauri::RunEvent::WindowEvent {
        label,
        event: tauri::WindowEvent::CloseRequested { api, .. },
        ..
    } = &event
    {
        if label == "main" {
            let lifecycle = app_handle.state::<desktop_lifecycle::DesktopLifecycleState>();
            let preferences = app_handle.state::<desktop_preferences::DesktopPreferencesState>();
            if lifecycle.should_hide_on_close(&preferences) {
                api.prevent_close();
                if let Some(window) = app_handle.get_webview_window("main") {
                    match window.hide() {
                        Ok(()) => lifecycle.mark_hidden(app_handle),
                        Err(error) => log::error!(
                            "Could not hide the main window; it will remain visible: {error}"
                        ),
                    }
                }
                return;
            }
            lifecycle.mark_explicit_exit();
        }
    }

    #[cfg(desktop)]
    if matches!(&event, tauri::RunEvent::Resumed) {
        if let Some(power_monitor) =
            app_handle.try_state::<Arc<desktop_power::DesktopPowerMonitor>>()
        {
            power_monitor.check_for_suspend(app_handle);
        }
    }

    if let tauri::RunEvent::ExitRequested { code, api, .. } = &event {
        if !graceful_sync_exit_started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            api.prevent_exit();
            let app_handle = app_handle.clone();
            let exit_code = code.unwrap_or(0);
            crate::async_task::spawn(|| async move {
                if let Some(sync_engine) = app_handle.try_state::<sync_engine::SyncEngine>() {
                    if let Err(error) = sync_engine.shutdown_and_wait().await {
                        log::error!("Folder sync did not shut down cleanly: {error}");
                    }
                }
                #[cfg(desktop)]
                if let Some(transfer_engine) =
                    app_handle.try_state::<Arc<transfer_engine::TransferEngine>>()
                {
                    transfer_engine.begin_shutdown();
                }
                if let Some(streaming_server) = app_handle.try_state::<ActixServerHandle>() {
                    let handle = streaming_server
                        .0
                        .lock()
                        .ok()
                        .and_then(|mut value| value.take());
                    if let Some(handle) = handle {
                        log::info!("Stopping Actix streaming server...");
                        handle.stop(true).await;
                    }
                }
                if let Some(api_server) = app_handle.try_state::<ApiServerLifecycle>() {
                    if let Some(handle) = api_server.0.begin_shutdown() {
                        log::info!("Stopping REST API server...");
                        handle.stop(true).await;
                    }
                }
                if let Some(webdav_server) = app_handle.try_state::<WebDavServerLifecycle>() {
                    if let Some(handle) = webdav_server.0.begin_shutdown() {
                        log::info!("Stopping WebDAV server...");
                        handle.stop(true).await;
                    }
                }
                app_handle.exit(exit_code);
            });
            return;
        }
    }
    if let tauri::RunEvent::Exit = event {
        log::info!("Application exiting — shutting down background services...");

        if let Some(crypto_state) = app_handle.try_state::<crypto::state::CryptoState>() {
            crypto_state.lock();
        }
        if let Some(sync_engine) = app_handle.try_state::<sync_engine::SyncEngine>() {
            sync_engine.shutdown();
        }

        // 1. Shutdown the grammers network runner
        let shutdown_arc = app_handle.state::<TelegramState>().runner_shutdown.clone();
        let runner_tx = shutdown_arc.lock().ok().and_then(|mut g| g.take());
        if let Some(tx) = runner_tx {
            log::info!("Signaling network runner shutdown...");
            let _ = tx.send(());
        }

        // 2. The streaming server is normally awaited during ExitRequested.
        // Keep an immediate fallback for forced/platform exits that bypass it.
        let server_arc = app_handle.state::<ActixServerHandle>().0.clone();
        let server_handle = server_arc.lock().ok().and_then(|mut g| g.take());
        if let Some(handle) = server_handle {
            log::info!("Stopping Actix streaming server immediately...");
            crate::async_task::spawn(|| async move {
                handle.stop(false).await;
            });
        }

        // 3. Immediate fallbacks for local servers when ExitRequested was bypassed.
        if let Some(handle) = app_handle.state::<ApiServerLifecycle>().0.begin_shutdown() {
            log::info!("Stopping REST API server immediately...");
            crate::async_task::spawn(|| async move {
                handle.stop(false).await;
            });
        }
        if let Some(handle) = app_handle
            .state::<WebDavServerLifecycle>()
            .0
            .begin_shutdown()
        {
            log::info!("Stopping WebDAV server immediately...");
            crate::async_task::spawn(|| async move {
                handle.stop(false).await;
            });
        }

        // 4. Stop local SOCKS5 proxy bridge (if running)
        if let Some(net_config) = app_handle.try_state::<Arc<vpn_optimizer::NetworkConfig>>() {
            log::info!("Stopping SOCKS5 bridge...");
            net_config.stop_http_bridge();
        }
    }
}
