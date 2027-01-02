//! Confirmed upload receipts: local indexing failures never re-publish bytes.
use crate::workspace::{
    content_hash::plaintext_document_id,
    store::{file_key, Result, Store},
    AccountGuard,
};
use grammers_client::types::Message;

/// A failed local receipt must never cause another network publication.
pub(crate) async fn index_publication(
    account: &AccountGuard,
    folder: Option<i64>,
    message: &Message,
    digest: Option<String>,
    size: u64,
) {
    if message.edit_date().is_some() {
        return;
    }
    if let Some(digest) = digest {
        if let Err(error) = record_document(account, folder, message, digest, size).await {
            log::warn!("Could not index published document: {error}");
        }
    }
}

pub(crate) async fn record_document(
    account: &AccountGuard,
    folder: Option<i64>,
    message: &Message,
    sha256: String,
    size: u64,
) -> Result<()> {
    let media = message.media().ok_or("Document unavailable")?;
    let document_id =
        plaintext_document_id(&media, message.text()).ok_or("Not a plaintext document")?;
    if crate::commands::utils::media_size(&media) != size {
        return Err("Document size changed".into());
    }
    let key = file_key(folder, message.id().into());
    let account = account.clone();
    tokio::task::spawn_blocking(move || {
        let store = Store::open(&account.root, account.owner)?;
        account.commit(|| {
            store.transaction(|| store.put_content_hash(&key, &sha256, size, document_id))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}
