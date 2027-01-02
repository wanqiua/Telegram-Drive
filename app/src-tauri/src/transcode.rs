//! Conversion lifecycle facade; jobs retain their account capability and live worker lease.
#[cfg(feature = "native-e2e")]
#[path = "native_e2e/encoding_fixture.rs"]
pub(crate) mod encoding_fixture;

use crate::workspace::AccountGuard;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use actix_web::{web, HttpRequest, HttpResponse, Responder};
use tokio::io::AsyncBufReadExt;
use tokio::sync::{Mutex, Notify, RwLock};

use crate::commands::TelegramState;
use crate::mp4_utils;
use grammers_client::types::Media;
use tauri::Manager;

// ── Constants ───────────────────────────────────────────────────────────

mod cache;
mod commands;
mod ffmpeg;
mod manager;
mod models;
mod pipeline;
mod reconciliation;
mod routes;
mod source_cache;

pub use cache::*;
pub use commands::*;
pub use ffmpeg::*;
pub use models::*;
use pipeline::*;
pub use routes::*;
pub use source_cache::*;
