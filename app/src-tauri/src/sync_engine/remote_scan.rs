//! Complete remote trees, stable message identities and upload read-back verification.
mod protected;
#[cfg(feature = "native-e2e")]
use super::native_fixture;
use super::{
    config::SyncPair,
    local_scan::{canonical_sync_key, is_safe_relative},
    planner::{FileTree, SyncedTree, TreeEntry},
    policy,
};
use crate::commands::{
    utils::{flood_wait_seconds, media_size, resolve_peer},
    TelegramState,
};
use protected::scan_remote_once;
use sha2::{Digest, Sha256};
#[cfg(feature = "native-e2e")]
use std::sync::Arc;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tauri::Manager;

pub(super) fn is_multipart(file: &RemoteFile) -> bool {
    crate::multipart::classify(
        file.document_name.as_deref().unwrap_or_default(),
        &file.caption,
    ) != crate::multipart::Kind::Ordinary
}

#[derive(Default)]
pub(crate) struct RemoteScan {
    pub(super) tree: FileTree,
    pub(super) multipart: std::collections::HashSet<i32>,
}

impl RemoteScan {
    fn skip(&mut self, file: &RemoteFile) -> bool {
        if !is_multipart(file) {
            return false;
        }
        self.multipart.insert(file.message_id);
        true
    }

    // Dropping a message alone would make a previously mapped path look
    // deleted. Exclude both copies and the baseline before *any* planning.
    // Remember that exclusion even if the multipart message later vanishes.
    pub(super) fn exclude(&mut self, local: &mut FileTree, synced: &mut SyncedTree) -> Vec<String> {
        let mut newly_skipped = Vec::new();
        synced.retain(|path, entry| {
            if entry
                .message_id
                .is_some_and(|id| self.multipart.contains(&id))
            {
                if entry.sync_status != "multipart_skipped" {
                    newly_skipped.push(path.clone());
                }
                local.remove(path);
                self.tree.remove(path);
                false
            } else if entry.sync_status == "multipart_skipped" {
                // An ordinary remote item reappearing here needs a new
                // baseline, never the old hashes or deletion history.
                if !self.tree.contains_key(path) {
                    local.remove(path);
                }
                false
            } else {
                true
            }
        });
        newly_skipped
    }
}
pub(super) async fn scan_remote(
    app: &tauri::AppHandle,
    pair: &SyncPair,
    synced: &SyncedTree,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    account: &crate::workspace::AccountGuard,
) -> Result<RemoteScan, String> {
    let mut attempt = 0u32;
    loop {
        account.validate()?;
        match scan_remote_once(app, pair, synced, account, &shutdown).await {
            Ok(tree) => return Ok(tree),
            Err(error) => {
                let Some(server_wait) = flood_wait_seconds(&error) else {
                    return Err(error);
                };
                if attempt >= 5 {
                    return Err(error);
                }
                let wait = server_wait.max(1u64 << attempt.min(8));
                log::warn!("Remote sync scan hit FLOOD_WAIT; retrying in {wait}s");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return Err("Folder sync shutdown requested".to_string());
                        }
                    }
                }
                attempt += 1;
            }
        }
    }
}

/// What one Telegram file message contributes to a mapped folder's remote tree.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteFile {
    pub message_id: i32,
    #[serde(default)]
    pub caption: String,
    /// Document filename. `None` for a photo, which Telegram stores unnamed.
    #[serde(default)]
    pub document_name: Option<String>,
    pub media_id: i64,
    pub file_size: u64,
    pub created_at: i64,
    #[serde(default)]
    pub edited_at: Option<i64>,
    /// For a protected file with no recorded path: the path stored inside its
    /// encrypted metadata by the sync upload that created it.
    #[serde(default)]
    pub sync_path: Option<String>,
    /// A protected file's real size. Telegram reports the envelope's size.
    #[serde(default)]
    pub plaintext_size: Option<u64>,
}

pub(crate) const MAX_REMOTE_FILES: usize = 50_000;

/// Telegram photos have no filename. Naming each after its message keeps
/// several photos in one folder from all claiming the same sync path.
fn photo_file_name(message_id: i32) -> String {
    format!("Photo-{message_id}.jpg")
}

pub(super) fn remote_file_from_message(
    message: &grammers_client::types::Message,
) -> Option<RemoteFile> {
    let media = message.media()?;
    let (document_name, media_id) = match &media {
        grammers_client::types::Media::Document(document) => {
            (Some(document.name().to_string()), document.id())
        }
        grammers_client::types::Media::Photo(photo) => (None, photo.id()),
        _ => return None,
    };
    Some(RemoteFile {
        message_id: message.id(),
        caption: message.text().to_string(),
        document_name,
        media_id,
        file_size: media_size(&media),
        created_at: message.date().timestamp(),
        edited_at: message.edit_date().map(|date| date.timestamp()),
        sync_path: None,
        plaintext_size: None,
    })
}

fn is_protected(file: &RemoteFile) -> bool {
    crate::workspace::envelope_cache::suspected_envelope(
        file.document_name.as_deref().unwrap_or_default(),
        &file.caption,
    )
}

/// The path a remote file occupies: the path recorded for its message, else a
/// safe caption (sync writes the relative path there), else its filename.
fn remote_relative_path(file: &RemoteFile, known_paths: &HashMap<i32, String>) -> Option<String> {
    if let Some(known) = known_paths.get(&file.message_id) {
        return Some(known.clone());
    }
    // A protected file carries the envelope marker as its caption and an
    // opaque remote name; neither is its path. Its path is the one its sync
    // upload stored inside the encrypted metadata. A protected file without
    // one was not uploaded by sync and is left alone rather than synced under
    // a meaningless or shared name.
    if is_protected(file) {
        return file
            .sync_path
            .clone()
            .filter(|path| is_safe_relative(&canonical_sync_key(path)));
    }
    if is_safe_relative(&canonical_sync_key(&file.caption)) {
        return Some(file.caption.clone());
    }
    let name = file
        .document_name
        .clone()
        .unwrap_or_else(|| photo_file_name(file.message_id));
    is_safe_relative(&canonical_sync_key(&name)).then_some(name)
}

pub(super) fn remote_tree_entry(file: &RemoteFile, relative_path: String) -> TreeEntry {
    TreeEntry {
        ambiguous: false,
        relative_path,
        hash: remote_fingerprint(
            file.file_size,
            file.created_at,
            file.edited_at,
            file.message_id,
            file.media_id,
        ),
        // The fingerprint keeps Telegram's own size; comparisons with local
        // files use the size of the content.
        file_size: file.plaintext_size.unwrap_or(file.file_size),
        modified_at: Some(file.edited_at.unwrap_or(file.created_at)),
        message_id: Some(file.message_id),
        publication_identity: crate::upload_publication::PublicationProof {
            message_id: file.message_id,
            document_id: file.media_id,
            stored_size: file.file_size,
        }
        .identity(),
    }
}

/// Add one remote file to the tree. Two messages claiming one path stop the
/// mapping, because deleting or replacing either would be a guess.
fn insert_remote_file(
    tree: &mut FileTree,
    file: &RemoteFile,
    known_paths: &HashMap<i32, String>,
    preferences: &policy::SyncPreferences,
) -> Result<(), String> {
    let Some(relative_path) = remote_relative_path(file, known_paths) else {
        return Ok(());
    };
    let key = canonical_sync_key(&relative_path);
    if let Some(existing) = tree.get_mut(&key) {
        if existing.relative_path != relative_path || existing.ambiguous {
            existing.ambiguous = true;
            return Ok(());
        }
        if preferences.ignores(&key) {
            return Ok(());
        }
        return Err(format!(
            "Multiple Telegram messages map to the same sync path '{relative_path}' (message {} and {}); rename or remove the duplicate before syncing",
            existing.message_id.unwrap_or_default(),
            file.message_id
        ));
    }
    tree.insert(key, remote_tree_entry(file, relative_path));
    Ok(())
}

/// Build a mapping's remote tree from a list of file messages. Production
/// streams the same per-file logic from Telegram; the native E2E driver uses
/// this to supply the Telegram side as a controlled fixture.
#[cfg(feature = "native-e2e")]
pub(crate) fn build_remote_tree(
    files: &[RemoteFile],
    synced: &SyncedTree,
    preferences: &policy::SyncPreferences,
) -> Result<RemoteScan, String> {
    if files.len() > MAX_REMOTE_FILES {
        return Err(format!(
            "Telegram channel contains more than {MAX_REMOTE_FILES} file messages; sync paused rather than building an unsafe remote tree"
        ));
    }
    let known_paths = known_message_paths(synced);
    let mut tree = RemoteScan::default();
    for file in files {
        if tree.skip(file) {
            continue;
        }
        insert_remote_file(&mut tree.tree, file, &known_paths, preferences)?;
    }
    Ok(tree)
}

fn known_message_paths(synced: &SyncedTree) -> HashMap<i32, String> {
    synced
        .values()
        .filter_map(|entry| entry.message_id.map(|id| (id, entry.relative_path.clone())))
        .collect()
}

/// Read back the messages this cycle uploaded, so their fingerprints can be
/// recorded without re-reading the whole Telegram folder.
pub(super) async fn fetch_uploaded_entries(
    app: &tauri::AppHandle,
    pair: &SyncPair,
    account: &crate::workspace::AccountGuard,
    uploads: &[(String, i32)],
) -> Result<FileTree, String> {
    let mut tree = FileTree::new();
    if uploads.is_empty() {
        return Ok(tree);
    }
    let telegram = app.state::<TelegramState>();
    let client = telegram
        .client
        .lock()
        .await
        .clone()
        .ok_or("Telegram is offline; uploaded files will be verified on the next sync")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, Some(pair.channel_id), &telegram.peer_cache).await?;
    for chunk in uploads.chunks(100) {
        let ids: Vec<i32> = chunk.iter().map(|(_, message_id)| *message_id).collect();
        let messages = client
            .get_messages_by_id(&peer, &ids)
            .await
            .map_err(|error| error.to_string())?;
        let files: Vec<RemoteFile> = messages
            .iter()
            .flatten()
            .filter_map(remote_file_from_message)
            .collect();
        tree.extend(uploaded_tree(chunk, &files));
        account.validate()?;
    }
    Ok(tree)
}

/// Remote entries for this cycle's uploads, at the paths they were planned
/// for rather than whatever name Telegram reports for the message.
pub(crate) fn uploaded_tree(uploads: &[(String, i32)], files: &[RemoteFile]) -> FileTree {
    let mut tree = FileTree::new();
    for file in files {
        if is_multipart(file) {
            continue;
        }
        if let Some((relative_path, _)) = uploads
            .iter()
            .find(|(_, message_id)| *message_id == file.message_id)
        {
            tree.insert(
                canonical_sync_key(relative_path),
                remote_tree_entry(file, relative_path.clone()),
            );
        }
    }
    tree
}

fn remote_fingerprint(
    file_size: u64,
    created_at: i64,
    edited_at: Option<i64>,
    message_id: i32,
    media_id: i64,
) -> String {
    format!(
        "v2:{:x}",
        Sha256::digest(
            format!("{file_size}:{created_at}:{edited_at:?}:{message_id}:{media_id}").as_bytes()
        )
    )
}

pub(super) fn message_fingerprint(
    message: &grammers_client::types::Message,
) -> Result<String, String> {
    if crate::multipart::kind(message) != crate::multipart::Kind::Ordinary {
        return Err("multipart_skipped".into());
    }
    let media = message
        .media()
        .ok_or("The remote file has no downloadable media")?;
    let media_id = match &media {
        grammers_client::types::Media::Document(document) => document.id(),
        grammers_client::types::Media::Photo(photo) => photo.id(),
        _ => return Err("The remote media type cannot be compared safely".into()),
    };
    Ok(remote_fingerprint(
        media_size(&media),
        message.date().timestamp(),
        message.edit_date().map(|date| date.timestamp()),
        message.id(),
        media_id,
    ))
}
