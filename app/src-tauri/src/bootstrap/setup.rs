//! Setup stages keep their original order and fail before exposing readiness.
#[cfg(desktop)]
use super::platform;
use super::{services, state};
#[cfg(desktop)]
use crate::media_window;
use crate::{
    app_log,
    commands::streaming::{StreamConfig, StreamToken},
    file_export, server, server_lifecycle, startup_smoke, ActixServerHandle, ApiServerLifecycle,
    WebDavServerLifecycle, STREAM_PORT,
};
use std::sync::Arc;
use tauri::Manager;

pub(crate) fn setup(
    app: &mut tauri::App,
    stream_token: StreamToken,
    server_handle_for_setup: Arc<std::sync::Mutex<Option<actix_web::dev::ServerHandle>>>,
) -> Result<(), Box<dyn std::error::Error>> {
    startup_smoke::validate_profile(app.handle())?;
    app.manage(file_export::ExportJobs::default());
    // Attach the log file first so every later setup failure is
    // recorded where the startup dialog can point to it.
    match app.path().app_log_dir() {
        Ok(log_directory) => {
            if let Err(error) = app_log::attach_file(&log_directory) {
                log::warn!("The log file could not be opened: {error}");
            }
        }
        Err(error) => log::warn!("The log directory is unavailable: {error}"),
    }
    #[cfg(desktop)]
    platform::initialize_desktop(app)?;
    state::manage_session(app);
    // Bind before the UI asks for stream URLs so the published port is
    // the one that is really listening. A zero port marks the local
    // media server as unavailable in the startup health report.
    let stream_listener = match server::bind_stream_listener(STREAM_PORT) {
        Ok(listener) => Some(listener),
        Err(error) => {
            log::error!("Local media server could not bind a loopback port: {error}");
            None
        }
    };
    let bound_stream_port = stream_listener
        .as_ref()
        .and_then(|listener| listener.local_addr().ok())
        .map(|address| address.port())
        .unwrap_or(0);
    app.manage(StreamConfig {
        token: stream_token.clone(),
        port: bound_stream_port,
    });
    #[cfg(desktop)]
    {
        app.manage(media_window::MediaWindowState::default());
        media_window::monitor(app.handle().clone());
    }
    state::manage_crypto(app)?;
    #[cfg(desktop)]
    state::manage_power(app);
    app.manage(ActixServerHandle(server_handle_for_setup.clone()));
    app.manage(ApiServerLifecycle(
        server_lifecycle::LocalServerLifecycle::new(),
    ));
    app.manage(WebDavServerLifecycle(
        server_lifecycle::LocalServerLifecycle::new(),
    ));
    let net_config = state::manage_network(app);
    let transcode_arc = state::manage_transcode(app, net_config.clone())?;
    services::start_proxy_bridge(net_config.clone());
    let db_pool = state::manage_engines(app)?;
    services::start_media(
        app,
        stream_token,
        server_handle_for_setup,
        stream_listener,
        db_pool,
        transcode_arc,
        net_config.clone(),
    )?;
    services::start_background(app, net_config);
    Ok(())
}
