//! Managed session, vault, transport, media and durable engine state.
use crate::{
    bandwidth, crypto, db, fmp4_remux, profiles, server_lifecycle, sync_engine, transcode,
    vpn_optimizer, TelegramState,
};
#[cfg(desktop)]
use crate::{desktop_notifications, desktop_power, transfer_engine};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tauri::{Emitter, Manager};
use tokio::sync::Mutex;

/// Holds the Actix-web server stop handle so we can shut it down
/// from the RunEvent::Exit handler for graceful Ctrl+C termination.
pub struct ActixServerHandle(pub Arc<std::sync::Mutex<Option<actix_web::dev::ServerHandle>>>);

/// Serialized lifecycle for the restartable desktop REST API server.
pub struct ApiServerLifecycle(pub Arc<server_lifecycle::LocalServerLifecycle>);

/// Serialized lifecycle for the restartable desktop WebDAV server.
pub struct WebDavServerLifecycle(pub Arc<server_lifecycle::LocalServerLifecycle>);

pub(super) fn manage_session(app: &mut tauri::App) {
    app.manage(TelegramState {
        client: Arc::new(Mutex::new(None)),
        flood_wait_until_ms: Default::default(),
        flood_notify: Default::default(),
        flood_owners: Default::default(),
        sync_readiness: Default::default(),
        session: Arc::new(Mutex::new(None)),
        phone_login: Arc::new(Mutex::new(None)),
        qr_pending: Default::default(),
        password_token: Arc::new(Mutex::new(None)),
        api_id: Arc::new(Mutex::new(None)),
        auth_attempt_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        runner_shutdown: Arc::new(std::sync::Mutex::new(None)),
        runner_done: Arc::new(tokio::sync::Mutex::new(None)),
        runner_count: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        #[cfg(desktop)]
        scheduled_receipts: Default::default(),
        peer_cache: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        active_file_loads: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        cancelled_transfers: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
    });
    app.manage(Arc::new(bandwidth::BandwidthManager::new(app.handle())));
}

pub(super) fn manage_crypto(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // Initialize the passphrase-protected persistent production vault.
    // Test-only MemoryVault must never be constructed by the app.
    let crypto_data_dir = app.path().app_data_dir().map_err(|e| {
        log::error!("Failed to get app data dir for encryption vault: {}", e);
        e
    })?;
    profiles::startup(&crypto_data_dir)?;
    let crypto_vault_path = profiles::active_vault_path(&crypto_data_dir)?;
    let crypto_vault = Box::new(crypto::vault::file::FileVault::new(crypto_vault_path));
    let crypto_state = crypto::state::CryptoState::new(crypto_vault);
    let crypto_state_for_auto_lock = crypto_state.clone();
    app.manage(crypto_state);
    let crypto_app_handle = app.handle().clone();
    crate::async_task::spawn(|| async move {
        loop {
            crypto_state_for_auto_lock.wait_until_auto_locked().await;
            let _ = crypto_app_handle.emit("vault-locked", "auto_lock");
        }
    });
    Ok(())
}

#[cfg(desktop)]
pub(super) fn manage_power(app: &mut tauri::App) {
    let power_monitor = desktop_power::DesktopPowerMonitor::new();
    power_monitor.start(app.handle().clone());
    app.manage(power_monitor);
}

pub(super) fn manage_network(app: &mut tauri::App) -> Arc<vpn_optimizer::NetworkConfig> {
    let loaded_config = vpn_optimizer::load_network_config(app.handle());
    let net_config = Arc::new(vpn_optimizer::NetworkConfig::new_with_config(loaded_config));
    app.manage(net_config.clone());
    net_config
}

pub(super) fn manage_transcode(
    app: &mut tauri::App,
    net_config: Arc<vpn_optimizer::NetworkConfig>,
) -> Result<Arc<transcode::TranscodeManager>, Box<dyn std::error::Error>> {
    // Initialize TranscodeManager for HLS streaming
    let app_data_dir = app.path().app_data_dir().map_err(|e| {
        log::error!("Failed to get app data dir: {}", e);
        e
    })?;
    let cache_root = app_data_dir.join("streaming");
    let cache_limit = transcode::persisted_cache_limit_bytes(app.handle());
    let transcode_manager =
        transcode::TranscodeManager::new_with_max_cache_bytes(cache_root, cache_limit)
            .with_transport(
                net_config.clone(),
                app.state::<Arc<bandwidth::BandwidthManager>>()
                    .inner()
                    .clone(),
            );
    // Detect FFmpeg (non-blocking spawn)
    let app_handle = app.handle().clone();
    let ffmpeg_path_arc = transcode_manager.ffmpeg_path.clone();
    crate::async_task::spawn(|| async move {
        if let Some(ffmpeg) = transcode::detect_ffmpeg(&app_handle).await {
            *ffmpeg_path_arc.lock().await = Some(ffmpeg);
        }
    });
    let transcode_arc = Arc::new(transcode_manager);
    transcode_arc.start_cache_reconciliation(true);
    app.manage(transcode_arc.clone());
    app.manage(fmp4_remux::Fmp4RemuxState::new());
    Ok(transcode_arc)
}

pub(super) fn manage_engines(
    app: &mut tauri::App,
) -> Result<db::DbConnection, Box<dyn std::error::Error>> {
    // Initialize SQLite Database
    let db_pool = db::init_db(app.handle()).map_err(|e| {
        log::error!("Failed to initialize SQLite database: {}", e);
        e
    })?;
    app.manage(db_pool.clone());
    #[cfg(desktop)]
    {
        let transfer_engine = transfer_engine::TransferEngine::initialize(app.handle().clone())
            .map_err(|error| {
                log::error!("Failed to initialize durable transfer engine: {error}");
                error
            })?;
        let initial_jobs = transfer_engine.startup_snapshot();
        app.manage(transfer_engine.clone());
        if let Some(notifications) =
            app.try_state::<Arc<desktop_notifications::DesktopNotificationCoordinator>>()
        {
            notifications.seed(initial_jobs);
            notifications.start();
        }
        transfer_engine.start();
    }
    let sync_engine = sync_engine::SyncEngine::new(db_pool.clone(), app.handle().clone());
    app.manage(sync_engine);
    let app_for_sync = app.handle().clone();
    crate::async_task::spawn(|| async move {
        if let Err(error) = app_for_sync
            .state::<sync_engine::SyncEngine>()
            .start()
            .await
        {
            log::error!("Failed to initialize folder sync engine: {error}");
        }
    });
    Ok(db_pool)
}
