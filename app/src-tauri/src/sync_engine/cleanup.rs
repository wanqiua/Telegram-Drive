//! Pending replacement cleanup requires both original and durable replacement proofs.
use super::{
    config::{self, log_sync, SyncPair},
    executor,
    remote_scan::{is_multipart, remote_file_from_message, remote_tree_entry, RemoteFile},
    state::StateBatch,
};
use crate::{
    commands::{utils::resolve_peer, TelegramState},
    db::DbConnection,
};
use tauri::Manager;

#[derive(Debug, PartialEq, Eq)]
enum CleanupAction {
    DeleteOld,
    AlreadyGone,
    PreserveOld,
}

fn cleanup_action(item: &config::PendingCleanup, files: &[RemoteFile]) -> CleanupAction {
    let old = files
        .iter()
        .find(|file| file.message_id == item.old_message_id);
    let Some(old) = old else {
        return CleanupAction::AlreadyGone;
    };
    let old_unchanged = item.old_remote_hash.as_ref().is_some_and(|expected| {
        &remote_tree_entry(old, item.relative_path.clone()).hash == expected
    });
    let replacement_verified = files
        .iter()
        .find(|file| file.message_id == item.new_message_id)
        .filter(|file| !is_multipart(file))
        .and_then(|file| remote_tree_entry(file, item.relative_path.clone()).publication_identity)
        .zip(item.new_document_identity.as_ref())
        .is_some_and(|(actual, expected)| actual == *expected);
    if old_unchanged && replacement_verified {
        CleanupAction::DeleteOld
    } else {
        CleanupAction::PreserveOld
    }
}

/// Retry cleanup only while the original and the published replacement still
/// match their durable proofs. Legacy records preserve both copies for review.
pub(super) async fn retry_pending_cleanup(
    app: &tauri::AppHandle,
    db: &DbConnection,
    pair: &SyncPair,
    account: &crate::workspace::AccountGuard,
) -> Result<(), String> {
    cleanup_with(
        db,
        pair.id,
        account,
        |item| async move {
            let telegram = app.state::<TelegramState>();
            let client = telegram
                .client
                .lock()
                .await
                .clone()
                .ok_or("Telegram is offline; replacement cleanup will retry when connected")?;
            let peer = resolve_peer(&client, Some(pair.channel_id), &telegram.peer_cache).await?;
            let messages = client
                .get_messages_by_id(&peer, &[item.old_message_id, item.new_message_id])
                .await
                .map_err(|error| {
                    format!("Uploaded replacement is preserved; cleanup will retry: {error}")
                })?;
            Ok(messages
                .iter()
                .flatten()
                .filter_map(remote_file_from_message)
                .collect())
        },
        |id| executor::delete_remote(app, pair.channel_id, id, account),
    )
    .await
}

/// The Telegram transport is supplied by the caller. The durable decisions
/// and writes are the same for production and process-based controlled journeys.
pub(crate) async fn cleanup_with<Inspect, InspectFuture, Delete, DeleteFuture>(
    db: &DbConnection,
    pair_id: i64,
    account: &crate::workspace::AccountGuard,
    mut inspect: Inspect,
    mut delete: Delete,
) -> Result<(), String>
where
    Inspect: FnMut(config::PendingCleanup) -> InspectFuture,
    InspectFuture: std::future::Future<Output = Result<Vec<RemoteFile>, String>>,
    Delete: FnMut(i32) -> DeleteFuture,
    DeleteFuture: std::future::Future<Output = Result<(), String>>,
{
    let mut pending = config::load_pending_cleanup(db.clone(), pair_id).await?;
    while let Some(item) = pending.first().cloned() {
        account.validate()?;
        let files = inspect(item.clone()).await?;
        account.validate()?;
        let action = cleanup_action(&item, &files);
        match action {
            CleanupAction::DeleteOld => delete(item.old_message_id).await?,
            CleanupAction::PreserveOld => {
                let mut state = StateBatch::new(pair_id);
                state.status(&item.relative_path, "conflict");
                state.commit(db).await?;
                log_sync(db.clone(), Some(pair_id), "conflict".into(), Some(item.relative_path.clone()),
                    Some("A remote replacement could not be verified before cleanup; both available copies were preserved".into())).await;
            }
            CleanupAction::AlreadyGone => {}
        }
        account.validate()?;
        pending.remove(0);
        config::save_pending_cleanup(db.clone(), pair_id, &pending).await?;
        if action == CleanupAction::PreserveOld {
            return Err("A remote replacement could not be verified before cleanup. Both available copies were preserved; review the conflict".into());
        }
    }
    Ok(())
}
