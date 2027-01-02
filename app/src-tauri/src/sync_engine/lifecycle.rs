//! Start, reconfigure and bounded shutdown retain the engine's operation barriers.
#[cfg(feature = "native-e2e")]
use super::native_fixture;
use super::{
    config::{load_pairs, load_settings, SyncPair},
    orchestration::{emit_status, engine_loop},
    ActiveSyncTransfer, ActiveTransferGuard, SyncEngine, SyncPairStatus, SyncStatus,
    SHUTDOWN_GRACE,
};
use crate::{commands::TelegramState, db::DbConnection};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Emitter, Manager};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

impl SyncEngine {
    pub fn new(db: DbConnection, app_handle: tauri::AppHandle) -> Self {
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        Self {
            running: Arc::new(AtomicBool::new(false)),
            db,
            app_handle,
            status: Arc::new(RwLock::new(SyncStatus::default())),
            shutdown_tx: Mutex::new(shutdown_tx),
            task: Mutex::new(None),
            operation_lock: AsyncMutex::new(()),
            reconfigure_lock: AsyncMutex::new(()),
            profile_paused: AtomicBool::new(false),
            preview_receipts: Mutex::new(HashMap::new()),
            active_transfer: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers the transfer the executor is about to wait on.
    pub(crate) fn track_transfer(
        &self,
        transfer_id: String,
        temporary: Option<PathBuf>,
    ) -> ActiveTransferGuard {
        if let Ok(mut active) = self.active_transfer.lock() {
            *active = Some(ActiveSyncTransfer {
                transfer_id,
                temporary,
            });
        }
        ActiveTransferGuard(self.active_transfer.clone())
    }

    fn current_transfer(&self) -> Option<ActiveSyncTransfer> {
        self.active_transfer
            .lock()
            .ok()
            .and_then(|active| active.clone())
    }

    /// Asks the in-flight upload or download to stop at its next chunk. The
    /// transfer commands remove their own staging files when cancelled.
    async fn cancel_active_transfer(&self) -> Option<String> {
        let active = self.current_transfer()?;
        let telegram = self.app_handle.try_state::<TelegramState>()?;
        telegram
            .cancelled_transfers
            .write()
            .await
            .insert(active.transfer_id.clone());
        Some(active.transfer_id)
    }

    pub(crate) async fn pause_for_profile(&self) -> Result<(), String> {
        let _reconfigure = self.reconfigure_lock.lock().await;
        self.profile_paused.store(true, Ordering::Release);
        self.app_handle
            .state::<TelegramState>()
            .sync_readiness
            .invalidate();
        self.shutdown_and_wait().await?;
        let _operation = self.operation_lock.lock().await;
        self.preview_receipts
            .lock()
            .map_err(|_| "Sync preview lock poisoned")?
            .clear();
        *self.status.write().await = SyncStatus::default();
        Ok(())
    }

    pub(crate) async fn resume_profile(&self) -> Result<(), String> {
        let _reconfigure = self.reconfigure_lock.lock().await;
        self.profile_paused.store(false, Ordering::Release);
        self.start_locked().await
    }

    pub async fn start(&self) -> Result<(), String> {
        let _reconfigure = self.reconfigure_lock.lock().await;
        self.start_locked().await
    }

    // Startup and commands that reconfigure mappings must obey the same
    // barrier as a profile switch, including when startup has been delayed.
    pub(crate) async fn start_locked(&self) -> Result<(), String> {
        if self.profile_paused.load(Ordering::Acquire) {
            return Ok(());
        }
        let settings = load_settings(self.db.clone()).await?;
        let pairs = load_pairs(self.db.clone(), false).await?;
        if !settings.enabled {
            let status = self.status.clone();
            let app = self.app_handle.clone();
            {
                let snapshot = SyncStatus {
                    enabled: false,
                    active_pairs: pairs.iter().filter(|pair| pair.is_active).count(),
                    pairs: pairs
                        .iter()
                        .map(|pair| SyncPairStatus {
                            pair_id: pair.id,
                            phase: "paused".into(),
                            last_error: Some("Automatic sync is paused".into()),
                            ..SyncPairStatus::default()
                        })
                        .collect(),
                    ..SyncStatus::default()
                };
                *status.write().await = snapshot.clone();
                let _ = app.emit("sync-status-changed", snapshot);
            }
            return Ok(());
        }
        if self.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        *self
            .shutdown_tx
            .lock()
            .map_err(|_| "Sync shutdown lock poisoned")? = shutdown_tx;
        let app = self.app_handle.clone();
        let db = self.db.clone();
        let status = self.status.clone();
        let running = self.running.clone();
        let task = tokio::spawn(async move {
            engine_loop(app, db, status, running, settings, pairs, shutdown_rx).await;
        });
        *self.task.lock().map_err(|_| "Sync task lock poisoned")? = Some(task);
        Ok(())
    }

    pub fn shutdown(&self) {
        if let Ok(sender) = self.shutdown_tx.lock() {
            let _ = sender.send(true);
        }
    }

    pub(crate) fn subscribe_shutdown(&self) -> Result<tokio::sync::watch::Receiver<bool>, String> {
        self.shutdown_tx
            .lock()
            .map(|sender| sender.subscribe())
            .map_err(|_| "Sync shutdown lock poisoned".to_string())
    }

    /// Stops the engine. An in-flight transfer is cancelled first; if the
    /// engine still has not stopped after [`SHUTDOWN_GRACE`], its task is
    /// abandoned so the caller is never blocked indefinitely. Uploads that
    /// finished are already journaled and are completed on the next start.
    pub async fn shutdown_and_wait(&self) -> Result<(), String> {
        self.shutdown();
        let cancelled_transfer = self.cancel_active_transfer().await;
        let task = self
            .task
            .lock()
            .map_err(|_| "Sync task lock poisoned")?
            .take();
        let mut outcome = Ok(());
        if let Some(mut task) = task {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut task).await {
                Ok(result) => {
                    outcome = result
                        .map_err(|error| format!("Sync engine stopped unexpectedly: {error}"));
                }
                Err(_) => {
                    log::warn!(
                        "Folder sync did not stop within {}s; abandoning the current operation",
                        SHUTDOWN_GRACE.as_secs()
                    );
                    task.abort();
                    let _ = task.await;
                    self.discard_abandoned_transfer().await;
                }
            }
        }
        if let Some(transfer_id) = cancelled_transfer {
            // The request is single-use; do not leave it behind for an
            // unrelated transfer if the operation had already finished.
            if let Some(telegram) = self.app_handle.try_state::<TelegramState>() {
                telegram
                    .cancelled_transfers
                    .write()
                    .await
                    .remove(&transfer_id);
            }
        }
        self.running.store(false, Ordering::SeqCst);
        outcome
    }

    /// Clean up after an operation that had to be abandoned mid-flight.
    async fn discard_abandoned_transfer(&self) {
        let abandoned = self
            .active_transfer
            .lock()
            .ok()
            .and_then(|mut active| active.take());
        if let Some(temporary) = abandoned.and_then(|transfer| transfer.temporary) {
            // Only the engine's own reserved staging name is ever removed.
            if temporary
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(".td-sync-tmp"))
            {
                let _ = tokio::fs::remove_file(&temporary).await;
            }
        }
        {
            let mut current = self.status.write().await;
            current.running = false;
        }
        emit_status(&self.app_handle, &self.status).await;
    }

    pub async fn restart(&self) -> Result<(), String> {
        let _reconfigure = self.reconfigure_lock.lock().await;
        self.shutdown_and_wait().await?;
        self.start_locked().await
    }
}

pub async fn restart_sync_engine(app: &tauri::AppHandle) -> Result<(), String> {
    app.state::<SyncEngine>().restart().await
}

pub(crate) fn pair_account(
    app: &tauri::AppHandle,
    pair: &SyncPair,
) -> Result<crate::workspace::AccountGuard, String> {
    let expected = pair
        .account_owner
        .as_deref()
        .ok_or("Review this mapping before activating it for your current Telegram account")?;
    let root = sync_data_dir(app)?;
    crate::workspace::AccountGuard::open(&root, Some(expected))
}

pub(super) fn sync_data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    #[cfg(feature = "native-e2e")]
    if let Some(fixture) = app.try_state::<Arc<native_fixture::NativeSyncFixture>>() {
        return Ok(fixture.root.clone());
    }
    app.path().app_data_dir().map_err(|error| error.to_string())
}
