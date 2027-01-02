//! Three-way preparation persists bookkeeping while preserving deletion and collision policy.
use super::{
    config::SyncPair,
    local_scan::{canonical_sync_key, is_safe_relative, scan_local, LocalScan, LocalScanMode},
    planner::{self, FileTree, SyncOperation, SyncedEntry, SyncedTree},
    policy,
    remote_scan::RemoteScan,
    state::StateBatch,
};
use crate::db::DbConnection;
use sqlite::State;

pub(super) fn retain_tree_paths(
    local: &mut FileTree,
    remote: &mut FileTree,
    synced: &mut SyncedTree,
    preferences: &policy::SyncPreferences,
) -> usize {
    let ignored: std::collections::BTreeSet<_> = local
        .keys()
        .chain(remote.keys())
        .chain(synced.keys())
        .filter(|path| preferences.ignores(path))
        .cloned()
        .collect();
    for path in &ignored {
        local.remove(path);
        remote.remove(path);
        synced.remove(path);
    }
    ignored.len()
}

pub(crate) async fn load_synced_tree(
    db: &DbConnection,
    pair_id: i64,
) -> Result<SyncedTree, String> {
    crate::db::with_connection(db.clone(), move |connection| {
    let mut statement = connection.prepare(
        "SELECT relative_path, local_hash, remote_hash, file_size, local_mtime, remote_date, message_id, sync_status FROM sync_state WHERE pair_id = ?",
    ).map_err(|error| error.to_string())?;
    statement
        .bind((1, pair_id))
        .map_err(|error| error.to_string())?;
    let mut tree = SyncedTree::new();
    while statement.next().map_err(|error| error.to_string())? == State::Row {
        let relative_path: String = statement.read(0).map_err(|error| error.to_string())?;
        let key = canonical_sync_key(&relative_path);
        if !is_safe_relative(&key) {
            return Err("Unsafe historical sync path. Review the mapping before continuing.".into());
        }
        if tree.contains_key(&key) {
            return Err(format!("case_collision: Ambiguous historical sync records for '{key}'; all records preserved"));
        }
        tree.insert(
            key,
            SyncedEntry {
                relative_path,
                local_hash: statement.read::<Option<String>, _>(1).ok().flatten(),
                remote_hash: statement.read::<Option<String>, _>(2).ok().flatten(),
                file_size: statement.read::<i64, _>(3).unwrap_or(0).max(0) as u64,
                local_mtime: statement.read::<Option<i64>, _>(4).ok().flatten(),
                remote_date: statement.read::<Option<i64>, _>(5).ok().flatten(),
                message_id: statement
                    .read::<Option<i64>, _>(6)
                    .ok()
                    .flatten()
                    .and_then(|id| i32::try_from(id).ok()),
                sync_status: statement.read(7).unwrap_or_else(|_| "synced".to_string()),
            },
        );
    }
    Ok(tree)
    }).await
}

/// What one cycle decided before it touches Telegram or the local folder.
pub(crate) struct PreparedReconciliation {
    pub multipart_skipped: usize,
    pub local: FileTree,
    pub remote: FileTree,
    pub synced: SyncedTree,
    pub operations: Vec<SyncOperation>,
    pub conflicts: usize,
    /// Local files read and hashed by this cycle's scan.
    pub hashed: usize,
    /// Local files whose recorded hash was reused.
    pub reused: usize,
    /// Paths recorded as already in sync without a transfer.
    pub baselined: Vec<String>,
}

/// Scan the local folder, reconcile it with the remote tree and the recorded
/// state, and plan the cycle. Persists only bookkeeping that needs no
/// transfer: vanished entries, completed or adopted baselines, and conflicts.
pub(crate) async fn prepare_reconciliation(
    db: &DbConnection,
    pair: &SyncPair,
    scan_mode: LocalScanMode,
    mut synced: SyncedTree,
    mut scan: RemoteScan,
) -> Result<PreparedReconciliation, String> {
    let LocalScan {
        tree: mut local,
        hashed,
        reused,
        refresh_metadata,
    } = scan_local(
        &pair.local_path,
        &pair.preferences,
        scan_mode,
        Some(&synced),
    )
    .await?;
    let mut state = StateBatch::new(pair.id);
    state.normalize_keys(&mut synced);
    let multipart_skipped = scan.multipart.len();
    for path in scan.exclude(&mut local, &mut synced) {
        state.status(&path, "multipart_skipped");
    }
    let mut remote = scan.tree;
    retain_tree_paths(&mut local, &mut remote, &mut synced, &pair.preferences);
    let collisions = planner::collision_paths(&local, &remote);
    for vanished_path in synced
        .keys()
        .filter(|path| !local.contains_key(*path) && !remote.contains_key(*path))
    {
        state.remove(vanished_path);
    }
    // Finish uploads that were journaled but not verified before the engine
    // last stopped, then record files an adopting mapping already shares.
    let mut baselined =
        planner::resume_interrupted_uploads(&local, &remote, &mut synced, &collisions);
    for (path, previous) in &synced {
        if previous.sync_status == "conflict" {
            state.status(path, "conflict");
        }
    }
    if pair.preferences.adopt_matching_files {
        baselined.extend(planner::adopt_matching_files(
            &local,
            &remote,
            &mut synced,
            &collisions,
        ));
    }
    for path in &baselined {
        state.put(path, local.get(path), remote.get(path), "synced");
    }
    state.refresh(refresh_metadata.into_iter().filter(|entry| {
        local.contains_key(&entry.relative_path) && !collisions.contains(&entry.relative_path)
    }));
    let operations = planner::plan_for_policy(
        &local,
        &remote,
        &synced,
        &pair.sync_direction,
        pair.preferences.propagate_deletions,
        &collisions,
    )
    .map_err(|error| error.to_string())?;
    let conflicts = operations
        .iter()
        .filter(|operation| matches!(operation, SyncOperation::Conflict { .. }))
        .count();
    for operation in operations
        .iter()
        .filter(|operation| matches!(operation, SyncOperation::Conflict { .. }))
    {
        let path = operation.path();
        if synced.contains_key(path) {
            state.status(path, "conflict");
        } else if operation.is_collision() {
            // An alias must not select an arbitrary remote message.
            state.put(path, None, None, "conflict");
        } else {
            state.put(path, local.get(path), remote.get(path), "conflict");
        }
    }
    state.commit(db).await?;
    Ok(PreparedReconciliation {
        multipart_skipped,
        local,
        remote,
        synced,
        operations,
        conflicts,
        hashed,
        reused,
        baselined,
    })
}

/// Operations that still need a transfer or a deletion.
pub(super) fn actionable_operations(operations: &[SyncOperation]) -> usize {
    operations
        .iter()
        .filter(|operation| {
            !matches!(
                operation,
                SyncOperation::Skip { .. } | SyncOperation::Conflict { .. }
            )
        })
        .count()
}

/// Existing unchanged entries need no transfer or database write. Keeping
/// them out of the executor avoids one log row per file every poll cycle.
pub(crate) fn drop_settled_skips(prepared: &mut PreparedReconciliation) {
    let PreparedReconciliation {
        local,
        remote,
        synced,
        operations,
        ..
    } = prepared;
    operations.retain(|operation| {
        !matches!(operation, SyncOperation::Skip { .. })
            || !synced.contains_key(operation.path())
            || (local
                .get(operation.path())
                .zip(remote.get(operation.path()))
                .zip(synced.get(operation.path()))
                .is_some_and(|((local, remote), previous)| {
                    previous.local_hash.as_deref() != Some(local.hash.as_str())
                        || previous.remote_hash.as_deref() != Some(remote.hash.as_str())
                }))
    });
}
