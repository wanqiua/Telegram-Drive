//! Streaming server ownership on Tauri's runtime, with one retained stop handle.
use crate::{
    bandwidth, commands::streaming::StreamToken, crypto, db, server, transcode, vpn_optimizer,
    TelegramState,
};
use std::sync::Arc;
use tauri::Manager;

pub(crate) fn start(
    app: &mut tauri::App,
    stream_token: StreamToken,
    server_handle_for_setup: Arc<std::sync::Mutex<Option<actix_web::dev::ServerHandle>>>,
    stream_listener: Option<std::net::TcpListener>,
    db_pool: db::DbConnection,
    transcode_arc: Arc<transcode::TranscodeManager>,
    net_config: Arc<vpn_optimizer::NetworkConfig>,
) -> Result<(), Box<dyn std::error::Error>> {
    // Actix Web's Server future runs on Tokio without requiring a separate
    // actix_rt::System. Sharing Tauri's runtime avoids nested-runtime
    // panics while preserving the loopback server and route graph.
    let state = Arc::new(app.state::<TelegramState>().inner().clone());
    let token_for_server = stream_token.clone();
    let handle_for_runtime = server_handle_for_setup.clone();
    let db_pool_for_server = db_pool.clone();
    let transcode_for_server = transcode_arc.clone();
    let crypto_for_server = app.state::<crypto::state::CryptoState>().inner().clone();
    let network_for_server = net_config.clone();
    let bandwidth_for_server = app
        .state::<Arc<bandwidth::BandwidthManager>>()
        .inner()
        .clone();
    let share_account_root = app.path().app_data_dir()?;
    crate::async_task::spawn(|| async move {
        let Some(listener) = stream_listener else {
            return;
        };
        match server::start_server_with_listener(
            server::StreamContext {
                state,
                token: token_for_server,
                db_pool: db_pool_for_server,
                transcode_manager: transcode_for_server,
                crypto_state: crypto_for_server,
                account_root: share_account_root,
                network: network_for_server,
                bandwidth: bandwidth_for_server,
            },
            listener,
        ) {
            Ok(server) => {
                let server_handle = server.handle();
                let handle_was_stored = match handle_for_runtime.lock() {
                    Ok(mut handle) => {
                        *handle = Some(server_handle);
                        true
                    }
                    Err(error) => {
                        log::error!("Could not retain streaming server handle: {error}");
                        false
                    }
                };
                if !handle_was_stored {
                    server.handle().stop(false).await;
                    return;
                }

                if let Err(error) = server.await {
                    log::error!("Streaming server stopped with an error: {error}");
                } else {
                    log::info!("Streaming server stopped.");
                }
                if let Ok(mut handle) = handle_for_runtime.lock() {
                    *handle = None;
                }
            }
            Err(error) => log::error!("Streaming server failed to start: {error}"),
        }
    });
    Ok(())
}
