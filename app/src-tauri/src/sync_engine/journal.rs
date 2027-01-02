//! Durable upload receipts and verified execution results commit through StateBatch.
use super::{
    executor,
    planner::{self, FileTree, TreeEntry},
    preparation::PreparedReconciliation,
    state::StateBatch,
};
use crate::db::DbConnection;

/// Journal uploaded message ids before anything else. They map encrypted
/// Telegram filenames back to their relative paths, and they let the next
/// cycle finish the bookkeeping if this one is interrupted from here on.
pub(crate) async fn journal_uploads(
    db: &DbConnection,
    pair_id: i64,
    local: &FileTree,
    results: &[executor::ExecutionResult],
) -> Result<Vec<(String, i32)>, String> {
    let mut uploads = Vec::new();
    let mut state = StateBatch::new(pair_id);
    for result in results
        .iter()
        .filter(|result| result.success && result.action == "upload")
    {
        let (Some(message_id), Some(local_entry)) =
            (result.message_id, local.get(&result.relative_path))
        else {
            continue;
        };
        state.receipt(
            &result.relative_path,
            local_entry,
            message_id,
            result.publication_proof.as_ref(),
        );
        uploads.push((result.relative_path.clone(), message_id));
    }
    state.commit(db).await?;
    Ok(uploads)
}

/// Record that `message_id` holds the upload of `local_entry`, before its
/// remote fingerprint is known.
pub(crate) async fn journal_upload(
    db: &DbConnection,
    pair_id: i64,
    relative_path: &str,
    local_entry: &TreeEntry,
    message_id: i32,
    proof: Option<&crate::upload_publication::PublicationProof>,
) -> Result<(), String> {
    // Each published message needs a durable receipt before the executor
    // advances or deletes a previous version.
    let mut state = StateBatch::new(pair_id);
    state.receipt(relative_path, local_entry, message_id, proof);
    state.commit(db).await
}

/// Persist the outcome of every executed operation from the trees the cycle
/// planned against. `uploaded` holds the read-back entries of this cycle's
/// uploads; an upload missing from it stays journaled as `syncing`.
pub(crate) async fn record_results(
    db: &DbConnection,
    pair_id: i64,
    prepared: &PreparedReconciliation,
    results: Vec<executor::ExecutionResult>,
    uploaded: &FileTree,
) -> Result<(), String> {
    let PreparedReconciliation {
        local,
        remote,
        synced,
        ..
    } = prepared;
    let mut state = StateBatch::new(pair_id);
    for result in results {
        let path = result.relative_path.as_str();
        if !result.success {
            let status = if result.action == "conflict" {
                "conflict"
            } else if result
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("VAULT_LOCKED"))
            {
                "paused_vault"
            } else if result.action == "upload"
                && result.detail.as_deref().is_some_and(|detail| {
                    detail.contains("Telegram sync limit") || detail.contains("Telegram size limit")
                })
            {
                "skipped"
            } else {
                "error"
            };
            if synced.contains_key(path) {
                state.status(path, status);
            } else if result
                .detail
                .as_deref()
                .is_some_and(|s| s.starts_with(planner::COLLISION))
            {
                state.put(path, None, None, "conflict");
            } else {
                state.put(path, local.get(path), remote.get(path), status);
            }
            continue;
        }
        match result.action.as_str() {
            // Baseline the exact hash that was planned and verified. If the
            // source changes again afterwards, retaining that earlier hash
            // guarantees the next cycle sees another local change.
            "upload" => {
                if let Some(remote_entry) = uploaded.get(path) {
                    let valid = result.publication_proof.as_ref().is_some_and(|proof| {
                        proof.message_id == remote_entry.message_id.unwrap_or_default()
                            && proof.identity().is_some_and(|identity| {
                                Some(identity) == remote_entry.publication_identity
                            })
                    });
                    // A read-back cannot supply the identity missing from the
                    // publication response: the media may already be replaced.
                    if valid {
                        state.put(path, local.get(path), Some(remote_entry), "synced");
                    } else {
                        state.status(path, "conflict");
                    }
                }
            }
            "download" => {
                let verified_download = result.local_hash.as_ref().and_then(|hash| {
                    remote.get(path).cloned().map(|mut entry| {
                        entry.hash = hash.clone();
                        entry.message_id = None;
                        // The local copy was written just now; a later scan
                        // records its timestamp once it has settled.
                        entry.modified_at = None;
                        entry
                    })
                });
                state.put(path, verified_download.as_ref(), remote.get(path), "synced");
            }
            "delete_local" | "delete_remote" => state.remove(path),
            // `keep_both` and `skip` leave both copies as they were planned.
            _ => match (local.get(path), remote.get(path)) {
                (None, None) => state.remove(path),
                (local_entry, remote_entry) => state.put(path, local_entry, remote_entry, "synced"),
            },
        }
    }
    state.commit(db).await
}
