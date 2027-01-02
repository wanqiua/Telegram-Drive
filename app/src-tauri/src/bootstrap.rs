//! Application construction, ordered state setup and owned local services.
mod builder;
mod platform;
mod services;
mod setup;
pub(crate) mod shutdown;
mod state;

pub(crate) use builder::builder;
#[cfg(target_os = "windows")]
pub(crate) use platform::init_com_on_worker_thread;
pub(crate) use services::{generate_stream_token, set_stream_address, stream_base_url};
pub use services::{restart_api_server, restart_webdav_server, stream_port, STREAM_PORT};
pub(crate) use setup::setup;
pub use state::{ActixServerHandle, ApiServerLifecycle, WebDavServerLifecycle};

pub(crate) fn application_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}
