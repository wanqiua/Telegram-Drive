//! Account-scoped message renames, moves and deletions.

use crate::commands::utils::resolve_peer;
use crate::crypto::state::CryptoState;
use crate::db::DbConnection;
use crate::workspace::{encrypted_alias, remote_changes::Change, store::Store, AccountGuard};
use crate::TelegramState;
use grammers_client::types::Media;
use grammers_client::types::{Message, Peer};
use grammers_tl_types as tl;
use tauri::{Manager, State};

use super::resolve_remote_envelope;

pub(super) fn file_mutation_account(
    app: &tauri::AppHandle,
    expected: Option<&str>,
) -> Result<crate::workspace::AccountGuard, String> {
    if let Some(account) = crate::workspace::operation_account()? {
        if expected.is_some_and(|owner| owner != account.owner.to_string()) {
            return Err(
                "ACCOUNT_CHANGED: The file operation belongs to a different account".into(),
            );
        }
        return Ok(account);
    }
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    crate::workspace::AccountGuard::open(&root, expected)
}

pub(crate) use crate::file_service::{
    delete_original, forward, move_files, mutation_messages, verify_forwarded_messages, MoveFailure,
};

enum RenameKind {
    Caption,
    Alias,
}

fn lookup_split_media(
    account: &AccountGuard,
    folder_id: Option<i64>,
    message_id: i32,
) -> Option<crate::models::SplitMediaMetadata> {
    #[cfg(desktop)]
    {
        crate::media_split::cached_split_file(account, folder_id, message_id)
            .ok()
            .flatten()
            .and_then(|file| file.split_media)
    }
    #[cfg(not(desktop))]
    {
        let _ = (account, folder_id, message_id);
        None
    }
}

async fn rename_remote(
    account: &crate::workspace::AccountGuard,
    state: &TelegramState,
    folder_id: Option<i64>,
    message_id: i32,
    new_name: &str,
    crypto: &CryptoState,
    local_only: Option<bool>,
) -> Result<RenameKind, String> {
    if crate::multipart::classify(new_name, new_name) != crate::multipart::Kind::Ordinary {
        return Err(crate::multipart::presentation::UNAVAILABLE.into());
    }
    let target_message_id = lookup_split_media(account, folder_id, message_id)
        .map(|split| split.caption_message_id)
        .unwrap_or(message_id);
    #[cfg(feature = "native-e2e")]
    if local_only != Some(true)
        && crate::api_catalog::fixture_mutation(account, folder_id, message_id, Some(new_name))?
    {
        return Ok(RenameKind::Caption);
    }
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("Client not connected")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, folder_id, &state.peer_cache).await?;
    account.validate()?;
    let messages = mutation_messages(&client, &peer, &[target_message_id]).await?;
    let message = messages
        .first()
        .and_then(Option::as_ref)
        .ok_or("The file was not found; refresh the folder")?;
    if let Some(media) = message.media() {
        if let Some(record) = resolve_remote_envelope(
            account,
            &client,
            folder_id,
            message_id,
            &media,
            message.text(),
        )
        .await?
        {
            let Media::Document(document) = media else {
                return Err("Missing encrypted document".into());
            };
            if local_only == Some(false) {
                return Err("The file is now protected; refresh the folder".into());
            }
            encrypted_alias::set(account, crypto, document.id(), &record, new_name).await?;
            return Ok(RenameKind::Alias);
        }
    }
    // The UI marked this as a private name. Even if Telegram replaced
    // the document since the dialog opened, never send it as a caption.
    if local_only == Some(true) {
        return Err("The protected document changed; refresh the folder".into());
    }
    let input_peer = match &peer {
        Peer::User(u) => {
            let (id, access_hash) = match &u.raw {
                tl::enums::User::User(usr) => (usr.id, usr.access_hash.unwrap_or(0)),
                tl::enums::User::Empty(usr) => (usr.id, 0),
            };
            tl::enums::InputPeer::User(tl::types::InputPeerUser {
                user_id: id,
                access_hash,
            })
        }
        Peer::Channel(c) => tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id: c.raw.id,
            access_hash: c.raw.access_hash.ok_or("No access hash for channel")?,
        }),
        _ => return Err("Unsupported peer type".to_string()),
    };

    account.validate()?;
    let next_caption = if let Some(marker) = crate::file_tags::split_marker(message.text()) {
        let description = if message.text().starts_with('#') {
            message.text()
        } else {
            message
                .text()
                .split_once('\n')
                .map(|(_, description)| description)
                .unwrap_or_default()
        };
        let description = crate::file_tags::without_internal_markers(description);
        crate::file_tags::split_caption(new_name, &marker[8..], Some(true), &description)
    } else if message.text().starts_with('#') {
        format!("{new_name}\n{}", message.text())
    } else {
        match message.text().split_once('\n') {
            Some((_, description)) => format!("{new_name}\n{description}"),
            None => new_name.to_owned(),
        }
    };
    #[cfg(feature = "native-e2e")]
    if let Some(result) = crate::native_e2e::split_remote::rename(target_message_id, &next_caption)
    {
        result?;
        return Ok(RenameKind::Caption);
    }
    client
        .invoke(&tl::functions::messages::EditMessage {
            peer: input_peer,
            id: target_message_id,
            no_webpage: false,
            invert_media: false,
            message: Some(next_caption),
            media: None,
            reply_markup: None,
            entities: None,
            schedule_date: None,
            quick_reply_shortcut_id: None,
            schedule_repeat_period: None,
        })
        .await
        .map_err(|e| format!("Failed to rename file: {}", e))?;

    Ok(RenameKind::Caption)
}

#[tauri::command]
pub async fn cmd_rename_file(
    message_id: i32,
    folder_id: Option<i64>,
    new_name: String,
    state: State<'_, TelegramState>,
    local_only: Option<bool>,
    app: tauri::AppHandle,
    owner_id: Option<String>,
) -> Result<bool, String> {
    let account = file_mutation_account(&app, owner_id.as_deref())?;
    if matches!(
        rename_remote(
            &account,
            state.inner(),
            folder_id,
            message_id,
            &new_name,
            app.state::<CryptoState>().inner(),
            local_only
        )
        .await?,
        RenameKind::Alias
    ) {
        return Ok(true);
    }
    if let Err(error) = crate::workspace::remote_changes::record_and_invalidate(
        &account,
        vec![crate::workspace::remote_changes::Change::Rename {
            folder: folder_id,
            message: message_id,
            name: new_name,
        }],
    )
    .await
    {
        log::warn!("Remote rename succeeded but its account cache could not be updated: {error}");
    }
    account.validate()?;
    Ok(true)
}

async fn delete_remote(
    app: &tauri::AppHandle,
    account: &crate::workspace::AccountGuard,
    state: &TelegramState,
    folder_id: Option<i64>,
    message_id: i32,
) -> Result<Vec<i32>, String> {
    #[cfg(feature = "native-e2e")]
    if crate::api_catalog::fixture_mutation(account, folder_id, message_id, None)? {
        return Ok(vec![message_id]);
    }
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("Client not connected")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, folder_id, &state.peer_cache).await?;
    account.validate()?;
    if let Some(split) = lookup_split_media(account, folder_id, message_id) {
        let ids = split.part_ids();
        if !ids.is_empty() {
            for batch in ids.chunks(100) {
                account.validate()?;
                delete_original(&client, &peer, batch).await?;
            }
            return Ok(ids);
        }
    }
    use crate::multipart::{self, Kind, Scope};
    let scope = Scope {
        account,
        client: &client,
        peer: &peer,
        folder: folder_id,
    };
    let message = scope.messages(&[message_id]).await?.pop().flatten();
    if message
        .as_ref()
        .is_some_and(|m| multipart::kind(m) == Kind::Manifest)
        || multipart::deleting(account, folder_id, message_id)?
    {
        let crypto = app.try_state::<CryptoState>();
        multipart::remove(&scope, message_id, crypto.as_deref()).await?;
        return Ok(vec![message_id]);
    }
    let message = message.ok_or("The file was not found; refresh the folder")?;
    if multipart::kind(&message) != Kind::Ordinary {
        return Err("MULTIPART_UNAVAILABLE".into());
    }
    account.validate()?;
    delete_original(&client, &peer, &[message_id]).await?;
    Ok(vec![message_id])
}

#[tauri::command]
pub async fn cmd_delete_file(
    message_id: i32,
    folder_id: Option<i64>,
    state: State<'_, TelegramState>,
    _db_pool: State<'_, DbConnection>,
    app: tauri::AppHandle,
    owner_id: Option<String>,
) -> Result<bool, String> {
    let account = file_mutation_account(&app, owner_id.as_deref())?;
    let deleted_ids = delete_remote(&app, &account, state.inner(), folder_id, message_id).await?;
    if let Err(error) = crate::workspace::remote_changes::record_and_invalidate(
        &account,
        deleted_ids
            .into_iter()
            .map(|id| crate::workspace::remote_changes::Change::Delete {
                folder: folder_id,
                message: id,
            })
            .collect(),
    )
    .await
    {
        log::warn!("Remote delete succeeded but its account cache could not be updated: {error}");
    }
    account.validate()?;
    Ok(true)
}

#[tauri::command]
pub async fn cmd_move_files(
    message_ids: Vec<i32>,
    source_folder_id: Option<i64>,
    target_folder_id: Option<i64>,
    state: State<'_, TelegramState>,
    db_pool: State<'_, DbConnection>,
    app: tauri::AppHandle,
    owner_id: Option<String>,
) -> Result<bool, String> {
    let account = file_mutation_account(&app, owner_id.as_deref())?;
    if source_folder_id == target_folder_id {
        return Ok(true);
    }
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("Client not connected")?;
    account.validate_client(&client).await?;
    #[cfg(desktop)]
    if let [id] = message_ids.as_slice() {
        let peer = resolve_peer(&client, source_folder_id, &state.peer_cache).await?;
        let message = mutation_messages(&client, &peer, &[*id])
            .await?
            .pop()
            .flatten();
        if message
            .as_ref()
            .is_some_and(|m| crate::multipart::kind(m) == crate::multipart::Kind::Manifest)
            || crate::multipart::deleting(&account, source_folder_id, *id)?
        {
            account.validate()?;
            crate::multipart::cmd_manage_multipart(
                app.clone(),
                account.owner.to_string(),
                source_folder_id,
                target_folder_id,
                *id,
                None,
                "move".into(),
            )
            .await?;
            return Ok(true);
        }
    }
    let mut expanded_ids = Vec::with_capacity(message_ids.len());
    let mut seen_ids = std::collections::HashSet::new();
    for id in &message_ids {
        if let Some(split) = lookup_split_media(&account, source_folder_id, *id) {
            for part_id in split.part_ids() {
                if seen_ids.insert(part_id) {
                    expanded_ids.push(part_id);
                }
            }
        } else if seen_ids.insert(*id) {
            expanded_ids.push(*id);
        }
    }
    move_files(
        &account,
        &client,
        state.inner(),
        db_pool.inner(),
        source_folder_id,
        target_folder_id,
        &expanded_ids,
    )
    .await
    .map_err(|error| error.message)?;
    Ok(true)
}

#[cfg(desktop)]
#[tauri::command]
pub async fn cmd_inspect_split_media(
    message_id: i32,
    message_ids: Option<Vec<i32>>,
    folder_id: Option<i64>,
    owner_id: String,
    app: tauri::AppHandle,
    state: State<'_, TelegramState>,
) -> Result<crate::models::FileMetadata, String> {
    let account = file_mutation_account(&app, Some(&owner_id))?;
    if let Ok(file) = inspect_split_media(&account, folder_id, message_id, message_ids.as_deref()) {
        return Ok(file);
    }
    let crypto = app.state::<CryptoState>();
    super::cmd_get_files(
        folder_id,
        None,
        Some(true),
        Some(owner_id),
        app.clone(),
        state,
        crypto,
    )
    .await?;
    inspect_split_media(&account, folder_id, message_id, message_ids.as_deref())
}

#[cfg(desktop)]
fn inspect_split_media(
    account: &AccountGuard,
    folder: Option<i64>,
    message: i32,
    selected: Option<&[i32]>,
) -> Result<crate::models::FileMetadata, String> {
    if let Some(file) = crate::media_split::cached_split_file(account, folder, message)? {
        if selected.is_none_or(|ids| {
            ids.iter().all(|id| {
                file.split_media
                    .as_ref()
                    .is_some_and(|split| split.parts.iter().any(|part| part.message_id == *id))
            })
        }) {
            return Ok(file);
        }
    }
    let ids = selected.ok_or("SPLIT_PARTS_MISSING_OR_AMBIGUOUS")?;
    if !(2..=128).contains(&ids.len()) {
        return Err("SPLIT_PART_LIMIT".into());
    }
    let store = Store::open(&account.root, account.owner)?;
    let mut unique = std::collections::HashSet::new();
    let mut files = Vec::new();
    for id in ids {
        if !unique.insert(*id) {
            return Err("SPLIT_DUPLICATE_PART".into());
        }
        let entry = store
            .file(&crate::workspace::store::file_key(folder, i64::from(*id)))?
            .ok_or("SPLIT_PART_MISSING")?;
        if entry.file.is_multipart
            || entry.file.split_media.is_some()
            || entry.file.encryption_state != "plain"
        {
            return Err("SPLIT_PART_INCOMPATIBLE".into());
        }
        files.push(entry.file);
    }
    let mut grouped = crate::media_split::aggregate_cached_files(files.clone());
    let file = if grouped.len() == 1 {
        grouped.remove(0)
    } else {
        if files
            .iter()
            .any(|file| crate::media_split::parse_split_part_name(&file.name).is_some())
        {
            return Err("SPLIT_PARTS_MISSING_OR_AMBIGUOUS".into());
        }
        let extension = files[0]
            .name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .ok_or("SPLIT_PART_INCOMPATIBLE")?;
        if !matches!(
            extension.as_str(),
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "wav"
        ) || files.iter().any(|file| {
            !file
                .name
                .to_ascii_lowercase()
                .ends_with(&format!(".{extension}"))
        }) {
            return Err("SPLIT_PART_INCOMPATIBLE".into());
        }
        let mut file = files[0].clone();
        file.size = files.iter().map(|file| file.size).sum();
        file.part_count = Some(files.len());
        file.split_media = Some(crate::models::SplitMediaMetadata {
            kind: if crate::media_split::is_audio_ext(&extension) {
                "audio"
            } else {
                "video"
            }
            .into(),
            parts: files
                .iter()
                .enumerate()
                .map(|(index, file)| crate::models::SplitMediaPart {
                    message_id: file.id as i32,
                    part_index: index + 1,
                    size: file.size,
                    duration_secs: None,
                    name: file.name.clone(),
                })
                .collect(),
            total_duration_secs: None,
            grouped_id: None,
            caption_message_id: file.id as i32,
            is_legacy_ungrouped: true,
        });
        file
    };
    Ok(file)
}

#[cfg(desktop)]
#[tauri::command]
pub async fn cmd_group_split_media(
    message_id: i32,
    message_ids: Option<Vec<i32>>,
    folder_id: Option<i64>,
    owner_id: String,
    app: tauri::AppHandle,
) -> Result<i32, String> {
    let account = file_mutation_account(&app, Some(&owner_id))?;
    let file = inspect_split_media(&account, folder_id, message_id, message_ids.as_deref())?;
    let store = Store::open(&account.root, account.owner)?;
    account.commit(|| store.remember_local_file(&file))?;
    let _ = crate::file_inventory::changed(&account, folder_id, &[]);
    Ok(file.id as i32)
}

#[cfg(desktop)]
#[derive(serde::Serialize, serde::Deserialize)]
struct SplitMergeReceipt {
    old_ids: Vec<i32>,
    batches: Vec<Option<Vec<i32>>>,
    uncertain: Option<usize>,
}

#[cfg(desktop)]
#[tauri::command]
pub async fn cmd_merge_legacy_split_video(
    message_id: i32,
    folder_id: Option<i64>,
    state: State<'_, TelegramState>,
    app: tauri::AppHandle,
    owner_id: Option<String>,
    message_ids: Option<Vec<i32>>,
    remove_originals: Option<bool>,
) -> Result<i32, String> {
    use sha2::{Digest, Sha256};
    let account = file_mutation_account(&app, owner_id.as_deref())?;
    let store = Store::open(&account.root, account.owner)?;
    let file = inspect_split_media(&account, folder_id, message_id, message_ids.as_deref())?;
    let old_key = crate::workspace::store::file_key(folder_id, file.id);
    let entry = store.file(&old_key)?.ok_or("SPLIT_PART_MISSING")?;
    let split = file
        .split_media
        .clone()
        .ok_or_else(|| "This file is not a split video".to_string())?;
    if !split.is_legacy_ungrouped {
        return Err("This split video is already grouped in Telegram".into());
    }
    let old_ids = split.part_ids();
    if old_ids.len() < 2 {
        return Err("Split video requires at least 2 parts to merge".into());
    }

    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("Client not connected")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, folder_id, &state.peer_cache).await?;
    account.validate()?;

    let mut fetched = Vec::with_capacity(old_ids.len());
    for batch in old_ids.chunks(100) {
        let msgs = mutation_messages(&client, &peer, batch).await?;
        for (expected_id, msg_opt) in batch.iter().zip(msgs) {
            let msg = msg_opt
                .filter(|m| m.id() == *expected_id)
                .ok_or("One or more parts were not found; refresh the folder")?;
            fetched.push(msg);
        }
    }

    let mut docs = Vec::with_capacity(fetched.len());
    for msg in &fetched {
        let doc_ref = crate::upload_publication::document_ref_from_message(msg)
            .ok_or("A split part does not contain a Telegram document")?;
        docs.push(doc_ref);
    }

    let batches = crate::media_split::plan_batches(docs.len());
    let receipt_key = format!(
        "{old_key}:{}",
        old_ids
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut receipt = store
        .record::<SplitMergeReceipt>("split-merge", &receipt_key)?
        .unwrap_or(SplitMergeReceipt {
            old_ids: old_ids.clone(),
            batches: vec![None; batches.len()],
            uncertain: None,
        });
    if receipt.old_ids != old_ids || receipt.batches.len() != batches.len() {
        return Err("SPLIT_MERGE_RECEIPT_CHANGED".into());
    }
    let short_hex = format!(
        "{:x}",
        Sha256::digest(format!("merge:{}:{:?}:{old_ids:?}", account.owner, folder_id).as_bytes())
    );
    let short_id = &short_hex[..8];
    let tag_line = entry
        .tags
        .iter()
        .map(|tag| format!("#{tag}"))
        .collect::<Vec<_>>()
        .join(" ");
    let base_caption =
        crate::media_split::split_caption(&entry.file.name, short_id, Some(true), &tag_line);
    let mut new_ids = Vec::with_capacity(docs.len());
    for (batch_idx, range) in batches.iter().enumerate() {
        account.validate()?;
        if let Some(ids) = &receipt.batches[batch_idx] {
            new_ids.extend(ids);
            continue;
        }
        if receipt.uncertain == Some(batch_idx) {
            #[cfg(feature = "native-e2e")]
            let fixture_rows = crate::native_e2e::split_remote::inventory(&client);
            #[cfg(not(feature = "native-e2e"))]
            let fixture_rows: Option<Vec<std::sync::Arc<Message>>> = None;
            let rows = if let Some(rows) = fixture_rows {
                rows
            } else {
                crate::file_inventory::messages_refresh(&account, state.inner(), folder_id, true)
                    .await?
                    .rows
                    .to_vec()
            };
            let mut groups: std::collections::HashMap<i64, Vec<&std::sync::Arc<Message>>> =
                std::collections::HashMap::new();
            for message in &rows {
                if let Some(group) = crate::media_split::message_grouped_id(message) {
                    groups.entry(group).or_default().push(message);
                }
            }
            let mut recovered = None;
            for members in groups.into_values() {
                if !members.iter().any(|message| {
                    crate::media_split::extract_tdsplit_tag(message.text()).as_deref()
                        == Some(&format!("tdsplit_{short_id}"))
                }) {
                    continue;
                }
                let ids: Option<Vec<_>> = range
                    .clone()
                    .map(|index| {
                        members
                            .iter()
                            .find(|message| {
                                crate::upload_publication::document_ref_from_message(message)
                                    .is_some_and(|doc| {
                                        doc.id == docs[index].id && doc.size == docs[index].size
                                    })
                            })
                            .map(|message| message.id())
                    })
                    .collect();
                if let Some(ids) = ids {
                    recovered = Some(ids);
                    break;
                }
            }
            let ids = recovered.ok_or("SPLIT_MERGE_CONFIRMATION_PENDING: Original messages are retained; refresh and retry")?;
            receipt.batches[batch_idx] = Some(ids.clone());
            receipt.uncertain = None;
            account.commit(|| store.put_record("split-merge", &receipt_key, &receipt))?;
            new_ids.extend(ids);
            continue;
        }
        let mut items = Vec::with_capacity(range.len());
        for (offset, part_idx) in range.clone().enumerate() {
            let digest = Sha256::digest(
                format!(
                    "legacy-merge:{}:{:?}:{}:{batch_idx}:{part_idx}",
                    account.owner, folder_id, file.id
                )
                .as_bytes(),
            );
            let raw_id = i64::from_le_bytes(digest[..8].try_into().unwrap_or([1; 8]));
            let random_id = if raw_id == 0 { 1 } else { raw_id };
            let caption = if offset == 0 {
                base_caption.clone()
            } else {
                String::new()
            };
            items.push((
                random_id,
                crate::upload_publication::input_media_from_document_ref(&docs[part_idx]),
                caption,
            ));
        }
        receipt.uncertain = Some(batch_idx);
        account.commit(|| store.put_record("split-merge", &receipt_key, &receipt))?;
        let result = crate::upload_publication::send_multi_media(&client, &peer, items).await;
        let batch_ids = match result {
            Ok(ids) => ids,
            Err(error) => {
                if error.contains("FILE_REFERENCE")
                    || error.contains("FLOOD_WAIT")
                    || error.contains("CHAT_WRITE_FORBIDDEN")
                    || error.contains("MEDIA_INVALID")
                {
                    receipt.uncertain = None;
                    account.commit(|| store.put_record("split-merge", &receipt_key, &receipt))?;
                }
                return Err(error);
            }
        };
        receipt.batches[batch_idx] = Some(batch_ids.clone());
        receipt.uncertain = None;
        account.commit(|| store.put_record("split-merge", &receipt_key, &receipt))?;
        new_ids.extend(batch_ids);
    }

    if new_ids.len() != old_ids.len() {
        return Err("Merged message group is incomplete; originals were kept".into());
    }
    let mut verified_messages = Vec::new();
    for batch in new_ids.chunks(100) {
        let verified = mutation_messages(&client, &peer, batch).await?;
        if verified.len() != batch.len()
            || verified
                .iter()
                .zip(batch)
                .any(|(message, id)| message.as_ref().is_none_or(|message| message.id() != *id))
        {
            return Err("Could not verify merged messages; originals were kept".into());
        }
        verified_messages.extend(verified.into_iter().flatten());
    }
    if verified_messages
        .iter()
        .zip(&docs)
        .any(|(message, expected)| {
            crate::upload_publication::document_ref_from_message(message)
                .is_none_or(|document| document.id != expected.id || document.size != expected.size)
        })
    {
        return Err("SPLIT_MERGE_DOCUMENT_MISMATCH".into());
    }
    for range in &batches {
        let grouped = crate::media_split::message_grouped_id(&verified_messages[range.start]);
        if grouped.is_none()
            || range.clone().any(|index| {
                crate::media_split::message_grouped_id(&verified_messages[index]) != grouped
            })
        {
            return Err("SPLIT_MERGE_GROUP_MISMATCH".into());
        }
    }

    let new_primary_id = new_ids[0];
    let new_key = crate::workspace::store::file_key(folder_id, i64::from(new_primary_id));
    account.commit(|| {
        let store = Store::open(&account.root, account.owner)?;
        let mut merged = file.clone();
        merged.id = i64::from(new_primary_id);
        let mut metadata = split.clone();
        for (part, message) in metadata.parts.iter_mut().zip(&verified_messages) {
            part.message_id = message.id();
        }
        metadata.caption_message_id = new_primary_id;
        metadata.grouped_id = crate::media_split::message_grouped_id(&verified_messages[0]);
        metadata.is_legacy_ungrouped = false;
        merged.split_media = Some(metadata);
        store.remember_local_file(&merged)?;
        for tag in &entry.tags {
            store.tag(std::slice::from_ref(&new_key), tag, true)?;
        }
        if let Some(fav) = store.record::<bool>("favorite", &old_key)? {
            store.put_record("favorite", &new_key, &fav)?;
        }
        if let Some(pin) = store.record::<bool>("pin", &old_key)? {
            store.put_record("pin", &new_key, &pin)?;
        }
        if let Some(local_tags) = store.record::<Vec<String>>("local-tags", &old_key)? {
            store.put_record("local-tags", &new_key, &local_tags)?;
            for tag in &local_tags {
                store.tag(std::slice::from_ref(&new_key), tag, true)?;
            }
        }
        Ok(())
    })?;

    if remove_originals == Some(true) {
        for batch in old_ids.chunks(100) {
            account.validate()?;
            delete_original(&client, &peer, batch).await?;
        }
        crate::workspace::remote_changes::record_and_invalidate(
            &account,
            old_ids
                .iter()
                .map(|id| Change::Delete {
                    folder: folder_id,
                    message: *id,
                })
                .collect(),
        )
        .await?;
    }
    let _ = crate::file_inventory::changed(
        &account,
        folder_id,
        if remove_originals == Some(true) {
            &old_ids
        } else {
            &[]
        },
    );
    Ok(new_primary_id)
}
