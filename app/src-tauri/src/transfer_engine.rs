//! Durable, backend-owned desktop transfer scheduling.
//!
//! Transfer metadata is stored in a dedicated SQLite database. Credential
//! handles are intentionally memory-only and are never serialized or emitted.

use crate::bandwidth::BandwidthManager;
use crate::commands as app_commands;
use crate::commands::download_destination::{
    destination_key, reserve_destination, DownloadCollisionPolicy, DownloadOutcome,
    DownloadPublication,
};
use crate::commands::{fs::DownloadFileRequest, TelegramState};
use crate::crypto::state::CryptoState;
use crate::db::DbConnection;
use crate::vpn_optimizer::NetworkConfig;
pub(crate) use crate::workspace::operation_account;
use crate::workspace::AccountGuard;
use serde::{Deserialize, Serialize};
use sqlite::State as SqliteState;
use std::collections::HashMap;
use std::num::NonZeroI64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Listener, Manager, State};
use tokio::sync::{Mutex as AsyncMutex, Notify, RwLock};

mod activity;
mod commands;
mod executor;
mod lifecycle;
mod models;
mod profile;
mod progress;
mod scheduler;
mod store;

pub use activity::*;
pub use commands::*;
#[cfg(feature = "native-e2e")]
pub(crate) use executor::*;
#[cfg(feature = "native-e2e")]
pub(crate) use lifecycle::*;
pub use models::*;
pub(crate) use profile::PreparedStore;
#[cfg(feature = "native-e2e")]
pub(crate) use scheduler::*;
pub(crate) use store::*;

/// Progress is shown live but written to disk at most this often per job.
/// State changes are always written immediately; a crash can lose at most
/// this much progress display, never a transition.
const PROGRESS_CHECKPOINT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// A removed job's id is remembered this long so a late update from the
/// operation that was running cannot recreate it.
const TOMBSTONE_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;
/// Waits before retrying a transfer that failed on a connection problem.
/// After the last one the job is reported as failed for the user to retry.
const NETWORK_RETRY_BACKOFF_SECS: [i64; 5] = [5, 15, 45, 120, 300];
/// A supervised transfer that cannot start because Telegram is disconnected
/// is handed back to its supervisor after this long.
const SUPERVISED_OFFLINE_GRACE: std::time::Duration = std::time::Duration::from_secs(15);
/// After a supervised transfer is withdrawn, how long to wait for the
/// operation that was running to stop touching its files.
const WITHDRAW_SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// `origin` of a transfer Folder Sync runs and waits for.
pub const ORIGIN_SYNC: &str = "sync";

pub struct TransferEngine {
    app: AppHandle,
    root: PathBuf,
    store: TransferStore,
    jobs: RwLock<HashMap<String, TransferJob>>,
    startup_jobs: Mutex<Option<Vec<TransferJob>>>,
    active: AsyncMutex<HashMap<String, TransferDirection>>,
    mutation_lock: AsyncMutex<()>,
    pending_commits: AsyncMutex<HashMap<String, TransferJob>>,
    prompt_tokens: AsyncMutex<HashMap<String, u64>>,
    /// When each running job's progress was last written to disk.
    progress_checkpoints: AsyncMutex<HashMap<String, std::time::Instant>>,
    rates: AsyncMutex<HashMap<String, crate::transfer_rate::TransferRate>>,
    notify: Notify,
    video_controls: Notify,
    /// Wakes supervisors waiting for a transfer to settle.
    changes: Notify,
    limits: RwLock<TransferLimits>,
    shutting_down: AtomicBool,
    profile_paused: AtomicBool,
}

use crate::commands::flood::seconds as flood_wait_seconds;

fn now_millis() -> i64 {
    crate::app_time::unix_millis()
}
