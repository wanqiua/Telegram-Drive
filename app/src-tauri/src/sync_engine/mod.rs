//! Folder synchronization facade. The engine owns one lifecycle and operation barrier.
mod cleanup;
pub mod config;
pub mod executor;
mod journal;
mod lifecycle;
mod local_scan;
#[cfg(feature = "native-e2e")]
pub(crate) mod native_fixture;
mod orchestration;
pub mod planner;
pub mod policy;
mod preparation;
pub mod preview;
pub mod readiness;
mod reconciliation;
mod remote_scan;
mod state;
pub mod watcher;

use crate::db::DbConnection;
#[cfg(feature = "native-e2e")]
use config::SyncPair;
pub use lifecycle::restart_sync_engine;
use lifecycle::sync_data_dir;
use planner::{SyncedEntry, SyncedTree, TreeEntry};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, RwLock},
    task::JoinHandle,
};
#[cfg(feature = "native-e2e")]
pub(crate) use {cleanup::*, lifecycle::pair_account};
pub(crate) use {journal::*, local_scan::*, preparation::*, remote_scan::*};

/// How long a shutdown request waits for the engine to stop on its own before
/// the current operation is abandoned. Quitting, updating and reconfiguring a
/// mapping must not hang on a large transfer.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Interval between reconciliations that no local change triggered.
const FULL_SCANNER_POLL: Duration = Duration::from_secs(30);
/// With the incremental scanner an idle mapping re-reads its Telegram folder
/// this often; local changes still reconcile immediately through the watcher.
const INCREMENTAL_REMOTE_POLL: Duration = Duration::from_secs(5 * 60);
/// The incremental scanner re-hashes every file this often, to catch an edit
/// that preserved both size and modification time.
const FULL_VERIFICATION_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// A file modified this recently is always hashed: its whole-second timestamp
/// cannot yet tell a later edit within the same second apart.
const RACY_MTIME_WINDOW_SECS: i64 = 2;

/// The transfer the executor is waiting on, so shutdown can cancel it.
#[derive(Debug, Clone)]
pub(crate) struct ActiveSyncTransfer {
    pub transfer_id: String,
    /// Reserved staging file of an in-flight download.
    pub temporary: Option<PathBuf>,
}

/// Clears the engine's active transfer when the operation ends for any reason.
pub(crate) struct ActiveTransferGuard(Arc<Mutex<Option<ActiveSyncTransfer>>>);

pub struct SyncEngine {
    pub running: Arc<AtomicBool>,
    pub db: DbConnection,
    pub app_handle: tauri::AppHandle,
    pub status: Arc<RwLock<SyncStatus>>,
    shutdown_tx: Mutex<tokio::sync::watch::Sender<bool>>,
    task: Mutex<Option<JoinHandle<()>>>,
    pub(crate) operation_lock: AsyncMutex<()>,
    pub(crate) reconfigure_lock: AsyncMutex<()>,
    profile_paused: AtomicBool,
    pub(crate) preview_receipts: Mutex<HashMap<String, preview::PreviewReceipt>>,
    active_transfer: Arc<Mutex<Option<ActiveSyncTransfer>>>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub enabled: bool,
    pub running: bool,
    pub active_pairs: usize,
    pub pending_ops: usize,
    pub conflicts: usize,
    pub last_error: Option<String>,
    pub pairs: Vec<SyncPairStatus>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPairStatus {
    pub pair_id: i64,
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<&'static str>,
    pub pending_ops: usize,
    pub conflicts: usize,
    pub last_error: Option<String>,
    pub last_checked_at: Option<i64>,
}
