//! Serialized REST stop/restart and generation-fenced startup acknowledgements.
#[cfg(target_os = "windows")]
use crate::init_com_on_worker_thread;
#[cfg(desktop)]
use crate::{
    api_routes, bandwidth, commands, db, server_lifecycle, vpn_optimizer, ApiServerLifecycle,
    TelegramState,
};
#[cfg(desktop)]
use std::sync::Arc;
#[cfg(desktop)]
use tauri::Manager;

/// Restart (or stop) the API server based on current settings.
/// Called from Tauri commands when the user changes API settings.
#[cfg(desktop)]
pub async fn restart_api_server(app: &tauri::AppHandle) -> Result<(), String> {
    let lifecycle = app.state::<ApiServerLifecycle>().0.clone();
    let generation = lifecycle.request_restart();
    let _operation = lifecycle.lock_operation().await;
    if !lifecycle.is_current(generation) {
        return Ok(());
    }

    let old_handle = lifecycle.take_handle();
    if let Some(handle) = old_handle {
        log::info!("Stopping existing API server...");
        handle.stop(true).await;
    }
    if !lifecycle.is_current(generation) {
        return Ok(());
    }

    let settings = commands::api_settings::load_settings(app);
    if !settings.enabled {
        log::info!("API server disabled");
        return Ok(());
    }

    // Need TelegramState to share with the API server
    let tg_state = Arc::new(app.state::<TelegramState>().inner().clone());
    let bw_manager = app
        .state::<Arc<bandwidth::BandwidthManager>>()
        .inner()
        .clone();
    let net_config = app
        .state::<Arc<vpn_optimizer::NetworkConfig>>()
        .inner()
        .clone();
    let db_pool = app.state::<db::DbConnection>().inner().clone();
    let api_port = settings.port;
    let api_account_root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let key_hash = settings.key_hash.clone();
    let lifecycle_for_thread = lifecycle.clone();

    // Resolve cache dirs before the thread spawn since app is a reference
    let preview_dir = app
        .path()
        .app_cache_dir()
        .unwrap_or_default()
        .join("previews");
    let thumbnail_dir = app
        .path()
        .app_data_dir()
        .unwrap_or_default()
        .join("thumbnails");

    let (startup_sender, startup_receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        init_com_on_worker_thread();
        let sys = actix_rt::System::new();
        sys.block_on(async move {
            let mut startup_sender = Some(startup_sender);
            log::info!("Starting REST API server on port {}", api_port);
            let listener = match server_lifecycle::bind_loopback_with_retry(
                api_port,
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
                    let message = format!("Could not start REST API on port {api_port}: {error}");
                    log::error!("{message}");
                    lifecycle_for_thread.set_error(generation, message.clone());
                    if let Some(tx) = startup_sender.take() {
                        let _ = tx.send(Err(message));
                    }
                    return;
                }
            };

            let server = match api_routes::serve(
                listener,
                api_routes::ApiServerParts {
                    telegram: tg_state,
                    key_hash,
                    cache_dirs: api_routes::CacheDirs {
                        account_root: api_account_root,
                        thumbnail_dir,
                        preview_dir,
                    },
                    bandwidth: bw_manager,
                    network: net_config,
                    database: db_pool,
                },
            ) {
                Ok(server) => server,
                Err(error) => {
                    let message = format!("Could not start REST API on port {api_port}: {error}");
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
            log::info!("REST API server started on http://127.0.0.1:{}", api_port);
            if let Some(tx) = startup_sender.take() {
                let _ = tx.send(Ok(()));
            }
            let result = server.await;
            let error = result
                .err()
                .map(|value| format!("REST API server stopped: {value}"));
            lifecycle_for_thread.server_finished(generation, error);
        });
    });

    match startup_receiver.await {
        Ok(result) => result,
        Err(_) => {
            let message = "REST API startup task ended unexpectedly".to_string();
            lifecycle.set_error(generation, message.clone());
            Err(message)
        }
    }
}
