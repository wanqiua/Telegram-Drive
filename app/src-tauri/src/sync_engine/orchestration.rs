//! Watchers, readiness and timer triggers drive one serialized mapping cycle.
use super::{
    config::{self, log_sync, SyncPair},
    local_scan::LocalScanMode,
    readiness,
    reconciliation::reconcile_pair,
    watcher, SyncEngine, SyncPairStatus, SyncStatus, FULL_SCANNER_POLL, FULL_VERIFICATION_INTERVAL,
    INCREMENTAL_REMOTE_POLL,
};
use crate::{commands::TelegramState, db::DbConnection};
use sqlite::State;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Listener, Manager};
use tokio::{sync::RwLock, task::JoinHandle};

pub(super) async fn emit_status(app: &tauri::AppHandle, status: &Arc<RwLock<SyncStatus>>) {
    let snapshot = status.read().await.clone();
    let _ = app.emit("sync-status-changed", snapshot);
}

pub(super) async fn set_pair_status(
    app: &tauri::AppHandle,
    status: &Arc<RwLock<SyncStatus>>,
    pair_status: SyncPairStatus,
) {
    let mut current = status.write().await;
    if let Some(existing) = current
        .pairs
        .iter_mut()
        .find(|entry| entry.pair_id == pair_status.pair_id)
    {
        *existing = pair_status;
    } else {
        current.pairs.push(pair_status);
    }
    drop(current);
    emit_status(app, status).await;
}

async fn set_waiting_status(
    app: &tauri::AppHandle,
    status: &Arc<RwLock<SyncStatus>>,
    pairs: &[SyncPair],
    error: Option<&str>,
) {
    let mut current = status.write().await;
    current.running = false;
    current.last_error = error.map(str::to_owned);
    for pair in pairs {
        if let Some(entry) = current
            .pairs
            .iter_mut()
            .find(|entry| entry.pair_id == pair.id)
        {
            entry.phase = if pair.is_active && error.is_none() {
                "waiting"
            } else {
                "paused"
            }
            .into();
            entry.wait_reason = (pair.is_active && error.is_none()).then_some("telegram");
            entry.last_error = if pair.is_active {
                error.map(str::to_owned)
            } else {
                Some("Paused by you".into())
            };
        }
    }
    drop(current);
    emit_status(app, status).await;
}

/// Releases what the engine loop owns even when its task is abandoned.
struct EngineLoopGuard {
    app: tauri::AppHandle,
    listener: tauri::EventId,
    watcher: JoinHandle<()>,
    running: Arc<AtomicBool>,
}

impl Drop for EngineLoopGuard {
    fn drop(&mut self) {
        self.app.unlisten(self.listener);
        self.watcher.abort();
        self.running.store(false, Ordering::SeqCst);
    }
}

pub(super) async fn engine_loop(
    app: tauri::AppHandle,
    db: DbConnection,
    status: Arc<RwLock<SyncStatus>>,
    running: Arc<AtomicBool>,
    settings: config::SyncSettings,
    pairs: Vec<SyncPair>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    {
        let mut current = status.write().await;
        current.enabled = true;
        current.active_pairs = pairs.iter().filter(|pair| pair.is_active).count();
        current.last_error = None;
        current.pairs = pairs
            .iter()
            .map(|pair| SyncPairStatus {
                pair_id: pair.id,
                phase: if pair.is_active { "waiting" } else { "paused" }.into(),
                ..SyncPairStatus::default()
            })
            .collect();
    }
    emit_status(&app, &status).await;

    // A trigger means "the trees may have changed", not "perform exactly one
    // reconciliation". A capacity of one coalesces filesystem bursts and
    // prevents a large copy from queueing hundreds of full remote scans.
    let (trigger_tx, mut trigger_rx) = tokio::sync::mpsc::channel(1);
    let watcher = watcher::LocalWatcher::spawn(
        pairs
            .iter()
            .filter(|pair| pair.is_active)
            .map(|pair| (PathBuf::from(&pair.local_path), pair.preferences.clone()))
            .collect(),
        Duration::from_millis(settings.debounce_ms),
        shutdown.clone(),
        trigger_tx.clone(),
    );
    let vault_trigger = trigger_tx.clone();
    let listener_id = app.listen("vault-unlocked", move |_| {
        let _ = vault_trigger.try_send(());
    });
    let loop_guard = EngineLoopGuard {
        app: app.clone(),
        listener: listener_id,
        watcher,
        running: running.clone(),
    };
    let _ = trigger_tx.try_send(());
    // The initial trigger handles startup. Avoid a second immediate timer pass.
    let poll = FULL_SCANNER_POLL;
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + poll, poll);
    let readiness = app.state::<TelegramState>().sync_readiness.clone();
    // A retained watch snapshot covers both ready-before-start and readiness
    // changing during a scan. No frontend event or engine restart is required.
    let mut readiness_rx = readiness.subscribe();
    let mut waiting = true;
    let mut retry_delay = readiness::RETRY_MIN;
    let mut retry_at = tokio::time::Instant::now() + retry_delay;
    let mut readiness_error = None;
    let incremental = settings.uses_incremental_scanner();
    let mut last_reconcile: Option<Instant> = None;
    let mut last_full_verification: Option<Instant> = None;

    loop {
        let (triggered, retry, readiness_changed) = tokio::select! {
            changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { break }; continue },
            _ = interval.tick() => (false, false, false),
            event = trigger_rx.recv() => { if event.is_none() { break }; (true, false, false) },
            changed = readiness_rx.changed() => { if changed.is_err() { break }; (true, false, true) },
            _ = tokio::time::sleep_until(retry_at), if waiting => (true, true, false),
        };
        if *shutdown.borrow() {
            break;
        }
        // Readiness changes and its targeted retry are forced triggers. Only
        // ordinary idle ticks retain the incremental scanner's five-minute gate.
        if incremental
            && !triggered
            && !waiting
            && last_reconcile.is_some_and(|at| at.elapsed() < INCREMENTAL_REMOTE_POLL)
        {
            continue;
        }
        while trigger_rx.try_recv().is_ok() {}
        let active = pairs.iter().any(|pair| pair.is_active);
        if readiness_changed {
            readiness_error = None;
        }
        // While waiting, only the backoff timer probes Telegram. Filesystem
        // bursts cannot cause repeated hashing, remote scans or login attempts.
        // Ordinary passes also verify a retained ready connection before work.
        let probe_now =
            active && (retry || (!readiness_changed && readiness.snapshot().owner.is_some()));
        if probe_now {
            let probe = tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                    continue;
                },
                probe = readiness::probe(&app) => probe,
            };
            readiness_error = probe.error;
            retry_at = tokio::time::Instant::now() + probe.retry_after.unwrap_or(retry_delay);
            retry_delay = (retry_delay * 2).min(readiness::RETRY_MAX);
        }
        let ready = readiness_rx.borrow_and_update().owner.is_some();
        if !ready || readiness_error.is_some() || !active {
            if !waiting {
                retry_delay = readiness::RETRY_MIN;
                if !probe_now {
                    retry_at = tokio::time::Instant::now() + retry_delay;
                }
            }
            waiting = active;
            set_waiting_status(
                &app,
                &status,
                &pairs,
                if active {
                    readiness_error.as_deref()
                } else {
                    None
                },
            )
            .await;
            continue;
        }
        waiting = false;
        retry_delay = readiness::RETRY_MIN;
        let verify_every_file = !incremental
            || last_full_verification.is_none_or(|at| at.elapsed() >= FULL_VERIFICATION_INTERVAL);
        let scan_mode = if verify_every_file {
            LocalScanMode::HashEveryFile
        } else {
            LocalScanMode::ReuseRecordedHashes
        };
        {
            let mut current = status.write().await;
            current.running = true;
            current.last_error = None;
        }
        emit_status(&app, &status).await;

        let mut pending = 0usize;
        let mut conflicts = 0usize;
        let mut last_error = None;
        for pair in &pairs {
            if *shutdown.borrow() {
                break;
            }
            if !pair.is_active {
                set_pair_status(
                    &app,
                    &status,
                    SyncPairStatus {
                        pair_id: pair.id,
                        phase: "paused".into(),
                        last_error: Some("Paused by you".into()),
                        ..SyncPairStatus::default()
                    },
                )
                .await;
                continue;
            }
            set_pair_status(
                &app,
                &status,
                SyncPairStatus {
                    pair_id: pair.id,
                    phase: "scanning".into(),
                    ..SyncPairStatus::default()
                },
            )
            .await;
            let engine = app.state::<SyncEngine>();
            let _operation = engine.operation_lock.lock().await;
            // Recheck after the operation lock, before cleanup or local hashing.
            if readiness.snapshot().owner.is_none() {
                waiting = true;
                retry_at = tokio::time::Instant::now() + readiness::RETRY_MIN;
                set_waiting_status(&app, &status, &pairs, None).await;
                break;
            }
            match reconcile_pair(&app, &db, pair, &settings, shutdown.clone(), scan_mode).await {
                Ok((pair_pending, pair_conflicts, pair_error)) => {
                    set_pair_status(
                        &app,
                        &status,
                        SyncPairStatus {
                            pair_id: pair.id,
                            phase: if pair_error.is_some() || pair_conflicts > 0 {
                                "paused"
                            } else {
                                "ready"
                            }
                            .into(),
                            pending_ops: pair_pending,
                            conflicts: pair_conflicts,
                            last_error: pair_error.clone(),
                            last_checked_at: Some(crate::app_time::unix_seconds()),
                            wait_reason: None,
                        },
                    )
                    .await;
                    pending += pair_pending;
                    conflicts += pair_conflicts;
                    if pair_error.is_some() {
                        last_error = pair_error;
                    }
                }
                Err(error) => {
                    if readiness.snapshot().owner.is_none() {
                        waiting = true;
                        retry_at = tokio::time::Instant::now() + readiness::RETRY_MIN;
                        set_waiting_status(&app, &status, &pairs, None).await;
                        break;
                    }
                    set_pair_status(
                        &app,
                        &status,
                        SyncPairStatus {
                            pair_id: pair.id,
                            phase: "paused".into(),
                            last_error: Some(error.clone()),
                            last_checked_at: Some(crate::app_time::unix_seconds()),
                            ..SyncPairStatus::default()
                        },
                    )
                    .await;
                    log::error!("Folder sync pair {} paused: {error}", pair.id);
                    log_sync(
                        db.clone(),
                        Some(pair.id),
                        "error".to_string(),
                        None,
                        Some(error.clone()),
                    )
                    .await;
                    last_error = Some(error);
                }
            }
        }
        conflicts = conflicts.max(count_conflicts(&db).await.unwrap_or(conflicts));
        {
            let mut current = status.write().await;
            current.running = false;
            current.pending_ops = pending;
            current.conflicts = conflicts;
            current.last_error = last_error;
        }
        emit_status(&app, &status).await;
        // An unavailable client did not reconcile or verify any files. Do not
        // postpone the next incremental scan/full verification in that state.
        if !*shutdown.borrow() && !waiting {
            last_reconcile = Some(Instant::now());
            if verify_every_file {
                last_full_verification = last_reconcile;
            }
        }
    }

    drop(loop_guard);
    {
        let mut current = status.write().await;
        current.running = false;
    }
    emit_status(&app, &status).await;
}

async fn count_conflicts(db: &DbConnection) -> Result<usize, String> {
    crate::db::with_connection(db.clone(), |connection| {
        let mut statement = connection
            .prepare("SELECT COUNT(*) FROM sync_state WHERE sync_status = 'conflict'")
            .map_err(|error| error.to_string())?;
        if statement.next().map_err(|error| error.to_string())? == State::Row {
            return Ok(statement.read::<i64, _>(0).unwrap_or(0).max(0) as usize);
        }
        Ok(0)
    })
    .await
}
