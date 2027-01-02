//! Resolve owned Telegram media and keep ciphertext exports distinct from previews.
use crate::{
    commands::{
        utils::{media_size, resolve_peer},
        TelegramState,
    },
    workspace::{
        store::{Store, WorkspaceFile},
        AccountGuard,
    },
};
use grammers_client::{types::Media, Client};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tauri::Manager;

pub fn file_name(file: &WorkspaceFile) -> String {
    let ext = file
        .file
        .file_ext
        .as_deref()
        .unwrap_or("bin")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>();
    format!(
        "{:x}.{}",
        Sha256::digest(file.key.as_bytes()),
        if ext.is_empty() { "bin" } else { &ext }
    )
}

pub fn cache_root(app: &tauri::AppHandle, owner: i64) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?
        .join("previews")
        .join("workspace")
        .join(owner.to_string()))
}

pub fn stored_file(account: &AccountGuard, key: &str) -> Result<WorkspaceFile, String> {
    account.validate()?;
    Store::open(&account.root, account.owner)?
        .file(key)?
        .ok_or_else(|| "FILE_NOT_INDEXED: Scan this folder to add it to your library".into())
}

pub async fn remote_media(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    file: &WorkspaceFile,
) -> Result<(Client, Media), String> {
    account.validate()?;
    if file.file.reserved_multipart() {
        return Err(crate::multipart::presentation::UNAVAILABLE.into());
    }
    if file.file.encryption_state != "plain" {
        return Err(
            "ENCRYPTED_PREVIEW_UNAVAILABLE: Open protected files through the unlocked vault".into(),
        );
    }
    let (client, message, media) = fetch_owned_media(app, account, file).await?;
    crate::crypto::policy::ensure_plaintext_media(
        account,
        &client,
        file.file.folder_id,
        message.id(),
        &media,
        message.text(),
        crate::crypto::policy::PlaintextUse::WorkspacePreview,
    )
    .await?;
    if media_size(&media) != file.file.size {
        return Err("FILE_CHANGED: Refresh the folder before saving this file".into());
    }
    account.validate()?;
    Ok((client, media))
}

async fn fetch_owned_media(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    file: &WorkspaceFile,
) -> Result<(Client, grammers_client::types::Message, Media), String> {
    account.validate()?;
    let state = app.state::<TelegramState>();
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("NETWORK_UNAVAILABLE: Reconnect to Telegram")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, file.file.folder_id, &state.peer_cache).await?;
    let id = i32::try_from(file.file.id).map_err(|_| "Invalid message identifier")?;
    let message = client
        .get_messages_by_id(&peer, &[id])
        .await
        .map_err(|_| "NETWORK_UNAVAILABLE: Could not read this Telegram file")?
        .into_iter()
        .flatten()
        .next()
        .ok_or("FILE_NOT_FOUND: This file is no longer available in Telegram")?;
    let media = message
        .media()
        .ok_or("FILE_NOT_FOUND: This message has no file")?;
    account.validate()?;
    Ok((client, message, media))
}

pub(crate) struct ExportMedia {
    pub client: Client,
    pub media: Media,
    pub media_id: i64,
    pub size: u64,
    pub envelope: Option<crate::crypto::registry::EncryptedFileRecord>,
}

/// Keep the ciphertext path distinct from plaintext preview and external-opening paths.
pub(crate) async fn export_media(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    file: &WorkspaceFile,
) -> Result<ExportMedia, String> {
    if file.file.reserved_multipart() {
        return Err(crate::multipart::presentation::UNAVAILABLE.into());
    }
    let (client, message, media) = fetch_owned_media(app, account, file).await?;
    let media_id = match &media {
        Media::Document(document) => document.id(),
        Media::Photo(photo) => photo.id(),
        _ => return Err("UNSUPPORTED_EXPORT_MEDIA".into()),
    };
    let size = media_size(&media);
    let envelope = crate::commands::fs::resolve_remote_envelope(
        account,
        &client,
        file.file.folder_id,
        message.id(),
        &media,
        message.text(),
    )
    .await?;
    if envelope.is_some() != (file.file.encryption_state != "plain")
        || (envelope.is_none() && size != file.file.size)
    {
        return Err("FILE_CHANGED".into());
    }
    account.validate()?;
    Ok(ExportMedia {
        client,
        media,
        media_id,
        size,
        envelope,
    })
}
