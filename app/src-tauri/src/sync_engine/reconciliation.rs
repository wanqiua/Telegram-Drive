//! One mapping's cleanup, scan, prepare, execute and verify sequence.
use super::{
    cleanup::retry_pending_cleanup,
    config::{self, log_sync, SyncPair},
    executor,
    journal::{journal_uploads, record_results},
    lifecycle::pair_account,
    local_scan::LocalScanMode,
    orchestration::set_pair_status,
    planner::{FileTree, SyncOperation},
    preparation::{
        actionable_operations, drop_settled_skips, load_synced_tree, prepare_reconciliation,
    },
    remote_scan::{fetch_uploaded_entries, scan_remote},
    SyncEngine, SyncPairStatus,
};
use crate::db::DbConnection;
use tauri::{Emitter, Manager};

pub(super) async fn reconcile_pair(
    app: &tauri::AppHandle,
    db: &DbConnection,
    pair: &SyncPair,
    settings: &config::SyncSettings,
    shutdown: tokio::sync::watch::Receiver<bool>,
    scan_mode: LocalScanMode,
) -> Result<(usize, usize, Option<String>), String> {
    let account = pair_account(app, pair)?;
    retry_pending_cleanup(app, db, pair, &account).await?;
    let synced = load_synced_tree(db, pair.id).await?;
    let remote = scan_remote(app, pair, &synced, shutdown.clone(), &account).await?;
    account.validate()?;
    let mut prepared = prepare_reconciliation(db, pair, scan_mode, synced, remote)
        .await
        .inspect_err(|message| {
            if message.starts_with("mass deletion protection") {
                let _ = app.emit("sync-mass-deletion-blocked", message);
            }
        })?;
    if scan_mode == LocalScanMode::ReuseRecordedHashes {
        log::debug!(
            "Folder sync pair {} hashed {} local file(s) and reused {} recorded hash(es)",
            pair.id,
            prepared.hashed,
            prepared.reused
        );
    }
    if prepared.multipart_skipped > 0 {
        log_sync(
            db.clone(),
            Some(pair.id),
            "multipart_skipped".into(),
            None,
            Some(format!(
                "Skipped {} multipart objects",
                prepared.multipart_skipped
            )),
        )
        .await;
    }
    if !prepared.baselined.is_empty() {
        log::info!(
            "Folder sync pair {} recorded {} file(s) as already in sync without a transfer",
            pair.id,
            prepared.baselined.len()
        );
    }
    let conflicts = prepared.conflicts;
    if pair.preferences.pause_on_conflicts && conflicts > 0 {
        return Ok((
            actionable_operations(&prepared.operations),
            conflicts,
            Some(
                if prepared.operations.iter().any(SyncOperation::is_collision) {
                    "Rename the conflicting files or folders before syncing. Their names may refer to the same entry.".into()
                } else {
                    "Paused because this mapping has conflicts; review them before continuing"
                        .into()
                },
            ),
        ));
    }
    if prepared
        .operations
        .iter()
        .any(|operation| matches!(operation, SyncOperation::Upload { .. }))
    {
        if let Err(reason) = executor::upload_protection_mode(app, settings) {
            return Ok((
                actionable_operations(&prepared.operations),
                conflicts,
                Some(reason),
            ));
        }
    }
    drop_settled_skips(&mut prepared);
    let operation_count = actionable_operations(&prepared.operations);
    if operation_count > 0 {
        let engine = app.state::<SyncEngine>();
        set_pair_status(
            app,
            &engine.status,
            SyncPairStatus {
                pair_id: pair.id,
                phase: "syncing".into(),
                pending_ops: operation_count,
                conflicts,
                ..SyncPairStatus::default()
            },
        )
        .await;
    }
    let operations = std::mem::take(&mut prepared.operations);
    let results = executor::execute(app, db, pair, settings, operations, &account).await;
    account.validate()?;
    let pending = results
        .iter()
        .filter(|result| !result.success && result.action != "conflict")
        .count();
    let execution_error = results
        .iter()
        .find(|result| !result.success && result.action != "conflict")
        .and_then(|result| result.detail.clone());

    // Our uploads publish replacements as new messages. Journal superseded
    // messages before cleanup so a transient error or restart can retry them.
    for result in results
        .iter()
        .filter(|result| result.success && result.action == "upload")
    {
        let old_message_id = prepared
            .remote
            .get(&result.relative_path)
            .and_then(|entry| entry.message_id);
        if let (Some(old_message_id), Some(new_message_id)) = (old_message_id, result.message_id) {
            if old_message_id != new_message_id {
                let mut pending = config::load_pending_cleanup(db.clone(), pair.id).await?;
                let cleanup = config::PendingCleanup {
                    relative_path: result.relative_path.clone(),
                    old_message_id,
                    new_message_id,
                    new_document_identity: result
                        .publication_proof
                        .as_ref()
                        .filter(|proof| proof.message_id == new_message_id)
                        .and_then(|proof| proof.identity()),
                    old_remote_hash: prepared
                        .remote
                        .get(&result.relative_path)
                        .map(|entry| entry.hash.clone()),
                };
                if !pending.contains(&cleanup) {
                    pending.push(cleanup);
                }
                config::save_pending_cleanup(db.clone(), pair.id, &pending).await?;
            }
        }
    }

    let uploads = journal_uploads(db, pair.id, &prepared.local, &results).await?;

    // Complete durable cleanup even on an idle cycle.
    account.validate()?;
    retry_pending_cleanup(app, db, pair, &account).await?;
    account.validate()?;

    // Only the messages uploaded in this cycle need to be read back. If that
    // is not possible now (offline, or the engine is stopping), they stay
    // journaled as `syncing` and are completed by the next cycle.
    let uploaded = if *shutdown.borrow() {
        FileTree::new()
    } else {
        match fetch_uploaded_entries(app, pair, &account, &uploads).await {
            Ok(tree) => tree,
            Err(error) => {
                log::warn!(
                    "Folder sync pair {} will verify its uploads on the next cycle: {error}",
                    pair.id
                );
                FileTree::new()
            }
        }
    };
    record_results(db, pair.id, &prepared, results, &uploaded).await?;
    Ok((pending, conflicts, execution_error))
}
