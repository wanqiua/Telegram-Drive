//! Serialized WebDAV capabilities and per-generation encrypted exposure.
#[cfg(target_os = "windows")]
use crate::init_com_on_worker_thread;
#[cfg(desktop)]
use crate::{
    app_paths, bandwidth, commands, crypto, server_lifecycle, vpn_optimizer, webdav, TelegramState,
    WebDavServerLifecycle,
};
#[cfg(desktop)]
use std::sync::Arc;
#[cfg(desktop)]
use tauri::Manager;

/// Restart (or stop) the loopback-only WebDAV server using persisted settings.
#[cfg(desktop)]
pub async fn restart_webdav_server(app: &tauri::AppHandle) -> Result<(), String> {
    let lifecycle = app.state::<WebDavServerLifecycle>().0.clone();
    let generation = lifecycle.request_restart();
    let _operation = lifecycle.lock_operation().await;
    if !lifecycle.is_current(generation) {
        return Ok(());
    }

    let old_handle = lifecycle.take_handle();
    if let Some(handle) = old_handle {
        log::info!("Stopping existing WebDAV server...");
        handle.stop(true).await;
    }
    if !lifecycle.is_current(generation) {
        return Ok(());
    }

    let settings = commands::webdav_settings::load_settings(app);
    if !settings.enabled {
        log::info!("WebDAV server disabled");
        return Ok(());
    }
    let Some(token_hash) = settings.token_hash else {
        let message = "Generate a WebDAV connection link before enabling the server".to_string();
        lifecycle.set_error(generation, message.clone());
        return Err(message);
    };

    let telegram_state = Arc::new(app.state::<TelegramState>().inner().clone());
    let bandwidth = app
        .state::<Arc<bandwidth::BandwidthManager>>()
        .inner()
        .clone();
    let network = app
        .state::<Arc<vpn_optimizer::NetworkConfig>>()
        .inner()
        .clone();
    let crypto = app.state::<crypto::state::CryptoState>().inner().clone();
    let expose = settings.expose_unlocked_encrypted;
    let webdav_account_root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let staging_dir = match app_paths::app_cache_subdir(app, "webdav-staging") {
        Ok(path) => path,
        Err(error) => {
            let message = format!("Could not resolve the WebDAV cache directory: {error}");
            lifecycle.set_error(generation, message.clone());
            return Err(message);
        }
    };
    let port = settings.port;
    let write_enabled = settings.write_enabled;
    let lifecycle_for_thread = lifecycle.clone();

    let (startup_sender, startup_receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        init_com_on_worker_thread();
        let system = actix_rt::System::new();
        system.block_on(async move {
            let mut startup_sender = Some(startup_sender);
            if let Err(error) = tokio::fs::create_dir_all(&staging_dir).await {
                let message = format!("Could not create the WebDAV staging directory: {error}");
                log::error!("{message}");
                lifecycle_for_thread.set_error(generation, message.clone());
                if let Some(tx) = startup_sender.take() {
                    let _ = tx.send(Err(message));
                }
                return;
            }
            if let Ok(mut entries) = tokio::fs::read_dir(&staging_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let is_staged_upload = entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("webdav-"));
                    if is_staged_upload {
                        let _ = tokio::fs::remove_file(entry.path()).await;
                    }
                }
            }

            let filesystem = webdav::TelegramDavFs::new(
                telegram_state,
                bandwidth,
                network,
                write_enabled,
                staging_dir,
                webdav_account_root,
            )
            .with_unlocked_encrypted(
                crypto,
                expose,
                lifecycle_for_thread.clone(),
                generation,
            );
            log::info!("Starting WebDAV server on 127.0.0.1:{port}");
            let listener = match server_lifecycle::bind_loopback_with_retry(
                port,
                &lifecycle_for_thread,
                generation,
            )
            .await
            {
                Ok(Some(listener)) => listener,
                Ok(None) => {
                    if let Some(tx) = startup_sender.take() {
                        let _ = tx.send(Ok(()));
                    }
                    return;
                }
                Err(error) => {
                    let message = format!("Could not start WebDAV on port {port}: {error}");
                    log::error!("{message}");
                    lifecycle_for_thread.set_error(generation, message.clone());
                    if let Some(tx) = startup_sender.take() {
                        let _ = tx.send(Err(message));
                    }
                    return;
                }
            };

            let server = match webdav::serve(listener, filesystem, token_hash) {
                Ok(server) => server,
                Err(error) => {
                    let message = format!("Could not start WebDAV on port {port}: {error}");
                    log::error!("{message}");
                    lifecycle_for_thread.set_error(generation, message.clone());
                    if let Some(tx) = startup_sender.take() {
                        let _ = tx.send(Err(message));
                    }
                    return;
                }
            };
            if !lifecycle_for_thread.install_handle(generation, server.handle()) {
                server.handle().stop(false).await;
                if let Some(tx) = startup_sender.take() {
                    let _ = tx.send(Ok(()));
                }
                let _ = server.await;
                return;
            }
            log::info!("WebDAV server started on http://127.0.0.1:{port}");
            if let Some(tx) = startup_sender.take() {
                let _ = tx.send(Ok(()));
            }
            let result = server.await;
            let error = result
                .err()
                .map(|value| format!("WebDAV server stopped: {value}"));
            lifecycle_for_thread.server_finished(generation, error);
        });
    });

    match startup_receiver.await {
        Ok(result) => result,
        Err(_) => {
            let message = "WebDAV startup task ended unexpectedly".to_string();
            lifecycle.set_error(generation, message.clone());
            Err(message)
        }
    }
}
