//! Loopback capabilities, generations and background-service startup.
mod api;
mod media;
mod webdav;

#[cfg(desktop)]
use crate::network_keepalive;
use crate::{file_inventory, temp_artifacts, vpn_optimizer, workspace};
pub use api::restart_api_server;
pub(super) use media::start as start_media;
use rand::Rng;
use std::sync::Arc;
pub use webdav::restart_webdav_server;

/// Single source of truth for the Actix streaming server port.
/// Referenced in lib.rs (server startup) and exposed to the frontend
/// via cmd_get_stream_info so no component ever hardcodes the port.
pub const STREAM_PORT: u16 = 14201;

/// Port the loopback media server actually bound. It equals `STREAM_PORT`
/// unless that port was unavailable when the application started.
static ACTIVE_STREAM_ADDRESS: std::sync::Mutex<std::net::SocketAddr> =
    std::sync::Mutex::new(std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
        std::net::Ipv4Addr::LOCALHOST,
        STREAM_PORT,
    )));

/// The loopback port serving streams and share pages.
pub fn stream_port() -> u16 {
    ACTIVE_STREAM_ADDRESS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .port()
}

pub(crate) fn set_stream_address(address: std::net::SocketAddr) {
    *ACTIVE_STREAM_ADDRESS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = address;
}

pub(crate) fn stream_base_url() -> String {
    format!(
        "http://{}",
        ACTIVE_STREAM_ADDRESS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    )
}

/// Generate a random 32-character hex token for streaming server auth
pub(crate) fn generate_stream_token() -> String {
    let mut rng = rand::rng();
    let bytes: Vec<u8> = (0..16).map(|_| rng.random()).collect();
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub(super) fn start_proxy_bridge(net_config: Arc<vpn_optimizer::NetworkConfig>) {
    // Auto-start SOCKS5 bridge on startup if HTTP/HTTPS proxy is configured
    {
        let start_config = net_config.clone();
        crate::async_task::spawn(|| async move {
            let (enabled, is_http_or_https) = {
                let proxy = start_config.proxy.read().unwrap_or_else(|e| e.into_inner());
                (
                    proxy.enabled,
                    proxy.proxy_type == "http" || proxy.proxy_type == "https",
                )
            };
            if enabled && is_http_or_https {
                if let Err(e) = start_config.start_http_bridge() {
                    log::error!("Failed to auto-start SOCKS5 bridge on startup: {}", e);
                }
            }
        });
    }
}

pub(super) fn start_background(
    app: &mut tauri::App,
    net_config: Arc<vpn_optimizer::NetworkConfig>,
) {
    // Start independently configured local servers without blocking setup.
    let api_app = app.handle().clone();
    crate::async_task::spawn(|| async move {
        if let Err(error) = restart_api_server(&api_app).await {
            log::error!("REST API startup failed: {error}");
        }
    });
    let webdav_app = app.handle().clone();
    crate::async_task::spawn(|| async move {
        if let Err(error) = restart_webdav_server(&webdav_app).await {
            log::error!("WebDAV startup failed: {error}");
        }
    });

    // Start VPN keep-alive background task
    #[cfg(desktop)]
    {
        let ka_config = net_config.clone();
        crate::async_task::spawn(|| async move {
            loop {
                let interval = ka_config.keep_alive_interval_sec();
                if interval == 0 {
                    // Disabled — check again in 10s
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    continue;
                }
                tokio::time::sleep(std::time::Duration::from_secs(interval as u64)).await;
                // Resolve Telegram dynamically so keep-alive follows DNS
                // changes and is not coupled to one datacenter address.
                let _ = network_keepalive::probe_telegram().await;
            }
        });
    }

    // Clear staging leftovers from crashed or abandoned transfers.
    tauri::async_runtime::spawn_blocking(temp_artifacts::sweep_stale_staging);

    #[cfg(desktop)]
    {
        use tauri::Manager;
        let app = app.handle().clone();
        crate::async_task::spawn(|| async move {
            loop {
                if let Ok(root) = app.path().app_data_dir() {
                    if let Ok(account) = crate::workspace::AccountGuard::open(&root, None) {
                        match crate::media_split_temp::maintenance_at(&root, &account).await {
                            Ok(result) if result.failed_entries > 0 => {
                                log::warn!("Upload split cleanup remains pending");
                                use tauri::Emitter;
                                let _ = app.emit("media-split-cleanup-result", &result);
                            }
                            Err(error) => {
                                log::warn!("Upload split temporary maintenance failed: {error}")
                            }
                            _ => {}
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
    }

    workspace::start_background(app.handle().clone());
    file_inventory::start_background(app.handle().clone());
}
