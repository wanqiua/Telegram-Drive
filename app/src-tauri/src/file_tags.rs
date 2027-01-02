//! Account-scoped tag edits with durable retry state and preserved captions.
use crate::workspace::{
    store::{parse_file_key, Store},
    AccountGuard,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tauri::{Emitter, Manager};
static TAG_EDITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn tag_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
pub(crate) fn normalize(value: &str) -> Result<String, String> {
    use unicode_normalization::UnicodeNormalization;
    let value: String = value.trim().trim_start_matches('#').nfc().collect();
    if value.is_empty()
        || value.chars().count() > 40
        || !value.chars().all(tag_char)
        || value.to_lowercase().starts_with("tdsplit_")
    {
        return Err("TAG_INVALID".into());
    }
    Ok(value.to_lowercase())
}
fn spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut result = Vec::new();
    let chars: Vec<_> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1 == '#' && (i == 0 || !tag_char(chars[i - 1].1)) {
            let start = chars[i].0;
            let mut end = i + 1;
            while end < chars.len() && tag_char(chars[end].1) {
                end += 1;
            }
            let stop = chars.get(end).map(|v| v.0).unwrap_or(text.len());
            if let Ok(tag) = normalize(&text[start..stop]) {
                result.push((start, stop, tag));
            }
            i = end;
        } else {
            i += 1;
        }
    }
    result
}
pub(crate) fn extract(text: &str) -> Vec<String> {
    spans(text)
        .into_iter()
        .map(|v| v.2)
        .filter(|tag| !tag.starts_with("tdsplit_"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
pub(crate) fn internal_split_marker(token: &str) -> Option<String> {
    let hex = token.strip_prefix("#tdsplit_")?;
    ((6..=32).contains(&hex.len()) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| format!("tdsplit_{}", hex.to_ascii_lowercase()))
}
pub(crate) fn split_marker(text: &str) -> Option<String> {
    text.split_whitespace().find_map(internal_split_marker)
}
pub(crate) fn without_internal_markers(text: &str) -> String {
    let mut output = String::new();
    let mut cursor = 0;
    let mut scan = 0;
    for token in text.split_whitespace() {
        let Some(relative) = text[scan..].find(token) else {
            continue;
        };
        let start = scan + relative;
        scan = start + token.len();
        if internal_split_marker(token).is_some() {
            output.push_str(&text[cursor..start]);
            cursor = scan;
        }
    }
    output.push_str(&text[cursor..]);
    output.trim().to_owned()
}
/// Keep a complete internal marker within Telegram's UTF-16 caption budget.
pub(crate) fn split_caption(
    name: &str,
    split_id: &str,
    enabled: Option<bool>,
    description: &str,
) -> String {
    let marker = format!("#tdsplit_{split_id}");
    if !enabled.unwrap_or(true) {
        return marker;
    }
    let mut remaining = 1024usize.saturating_sub(marker.encode_utf16().count() + 1);
    let mut filename = String::new();
    for character in name.chars() {
        let units = character.len_utf16();
        if units > remaining {
            break;
        }
        remaining -= units;
        filename.push(character);
    }
    let mut result = format!("{filename}\n{marker}");
    if !description.is_empty() && remaining > 1 {
        result.push('\n');
        remaining -= 1;
        for character in description.chars() {
            let units = character.len_utf16();
            if units > remaining {
                break;
            }
            remaining -= units;
            result.push(character);
        }
    }
    result
}
pub(crate) fn display_name(text: &str, fallback: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.is_empty() || line.starts_with('#') {
        fallback.into()
    } else {
        let name = without_internal_markers(line);
        if name.is_empty() {
            fallback.into()
        } else {
            name
        }
    }
}
fn changed_caption(text: &str, add: &[String], remove: &[String]) -> String {
    let mut next = String::new();
    let mut at = 0;
    for (start, end, tag) in spans(text) {
        if remove.contains(&tag) {
            next.push_str(&text[at..start]);
            at = end;
        }
    }
    next.push_str(&text[at..]);
    let present = extract(&next);
    let missing: Vec<_> = add
        .iter()
        .filter(|tag| !present.contains(tag))
        .map(|tag| format!("#{tag}"))
        .collect();
    if !missing.is_empty() {
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&missing.join(" "));
    }
    next
}
fn message(text: &str) -> grammers_client::InputMessage {
    let entities = spans(text).into_iter().map(|(start, end, _)| {
        grammers_tl_types::enums::MessageEntity::Hashtag(
            grammers_tl_types::types::MessageEntityHashtag {
                offset: text[..start].encode_utf16().count() as i32,
                length: text[start..end].encode_utf16().count() as i32,
            },
        )
    });
    grammers_client::InputMessage::new()
        .text(text)
        .fmt_entities(entities)
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagEdit {
    pub key: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub sync: bool,
    #[serde(default)]
    pub allow_protected: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagStatus {
    pub key: String,
    pub tags: Vec<String>,
    pub status: String,
    pub error: Option<String>,
    pub pending: Option<TagEdit>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct CommonTag {
    pub name: String,
    pub color: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagState {
    owner_id: String,
    common: Vec<CommonTag>,
    files: Vec<TagStatus>,
}

#[derive(Serialize)]
pub struct TaggedFiles {
    files: Vec<crate::models::FileMetadata>,
    count: usize,
    complete: bool,
}

#[tauri::command]
pub async fn cmd_get_tagged_files(
    app: tauri::AppHandle,
    owner_id: String,
    tags: Vec<String>,
    match_any: bool,
    untagged: bool,
) -> Result<TaggedFiles, String> {
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || {
        let account = AccountGuard::open(&root, Some(&owner_id))?;
        let tags = tags
            .iter()
            .map(|tag| normalize(tag))
            .collect::<Result<Vec<_>, _>>()?;
        if tags.len() > 100 {
            return Err("TAG_LIMIT".into());
        }
        let store = Store::open(&root, account.owner)?;
        let mut files: Vec<_> = store
            .files()?
            .into_iter()
            .filter(|file| {
                if untagged {
                    file.tags.is_empty()
                } else if tags.is_empty() {
                    true
                } else if match_any {
                    tags.iter().any(|tag| file.tags.contains(tag))
                } else {
                    tags.iter().all(|tag| file.tags.contains(tag))
                }
            })
            .map(|file| file.file)
            .collect();
        let count = files.len();
        files.truncate(5000);
        account.validate()?;
        Ok(TaggedFiles {
            complete: count <= 5000,
            files,
            count,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}
#[cfg(feature = "native-e2e")]
pub(crate) struct FixtureTags {
    pub root: std::path::PathBuf,
}

pub(crate) fn import(account: &AccountGuard, key: &str, caption: &str) -> Result<bool, String> {
    account.commit(|| {
        let store = Store::open(&account.root, account.owner)?;
        let previous: Vec<String> = store.record("remote-tags", key)?.unwrap_or_default();
        let next = extract(caption);
        if previous == next {
            return Ok(false);
        }
        let local: Vec<String> = store.record("local-tags", key)?.unwrap_or_default();
        for old in previous
            .iter()
            .filter(|v| !next.contains(v) && !local.contains(v))
        {
            store.tag(&[key.into()], old, false)?;
        }
        for tag in &next {
            store.tag(&[key.into()], tag, true)?;
        }
        store.put_record("remote-tags", key, &next)?;
        Ok(true)
    })
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TagValuesChanged {
    owner_id: String,
    keys: Vec<String>,
}

/// Notify every tag-cache consumer only after successful imports. The caller
/// keeps its listing ticket/publication fence; account replacement is fenced
/// across each bounded event batch. No file metadata or caption is published.
pub(crate) fn emit_changes(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    keys: &[String],
) -> Result<(), String> {
    if keys.is_empty() {
        return Ok(());
    }
    let keys: Vec<_> = keys
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    account.commit(|| {
        for keys in keys.chunks(500) {
            app.emit(
                "file-tag-values-changed",
                TagValuesChanged {
                    owner_id: account.owner.to_string(),
                    keys: keys.to_vec(),
                },
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}
async fn remote(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    key: &str,
    edit: Option<&TagEdit>,
) -> Result<(String, bool), String> {
    #[cfg(feature = "native-e2e")]
    if let Some(fixture) = app.try_state::<FixtureTags>() {
        let path = fixture
            .root
            .join(format!("tag-{}.json", key.replace(':', "-")));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        account.validate()?;
        let protected = record["protected"].as_bool().unwrap_or(false);
        let caption = record["caption"].as_str().unwrap_or_default().to_string();
        if let Some(edit) = edit {
            if protected && !edit.allow_protected {
                return Err("TAG_PROTECTED_LOCAL_ONLY".into());
            }
            if record["refuse"] == true {
                return Err("TAG_PERMISSION".into());
            }
            let next = changed_caption(&caption, &edit.add, &edit.remove);
            record["caption"] = serde_json::json!(next);
            account.commit(|| {
                crate::atomic_fs::write_private_atomic(
                    &path,
                    &serde_json::to_vec(&record).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })?;
            return Ok((next, protected));
        }
        return Ok((caption, protected));
    }
    let (folder, id) = parse_file_key(key).ok_or("TAG_FILE_INVALID")?;
    let target_id = Store::open(&account.root, account.owner)
        .ok()
        .and_then(|store| store.file(key).ok().flatten())
        .and_then(|entry| entry.file.split_media.map(|split| split.caption_message_id))
        .unwrap_or(id);
    let state = app.state::<crate::TelegramState>();
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("NETWORK_UNAVAILABLE")?;
    account.validate_client(&client).await?;
    let peer = crate::commands::utils::resolve_peer(&client, folder, &state.peer_cache).await?;
    let msg = client
        .get_messages_by_id(&peer, &[target_id])
        .await
        .map_err(|e| e.to_string())?
        .pop()
        .flatten()
        .ok_or("TAG_FILE_MISSING")?;
    account.validate()?;
    let protected=msg.text()=="TDENC2" || msg.media().is_some_and(|m|matches!(m,grammers_client::types::Media::Document(d) if d.name().ends_with(".tdenc")));
    let caption = msg.text().to_string();
    if let Some(edit) = edit {
        if protected && !edit.allow_protected {
            return Err("TAG_PROTECTED_LOCAL_ONLY".into());
        }
        let next = changed_caption(&caption, &edit.add, &edit.remove);
        if next.encode_utf16().count() > 1024 {
            return Err("TAG_CAPTION_LIMIT".into());
        }
        if next != caption {
            client
                .edit_message(&peer, target_id, message(&next))
                .await
                .map_err(|e| e.to_string())?;
        }
        account.validate()?;
        crate::file_inventory::changed(account, folder, &[])?;
        return Ok((next, protected));
    }
    Ok((caption, protected))
}
pub(crate) async fn edit(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    mut change: TagEdit,
) -> Result<TagStatus, String> {
    let _edit = TAG_EDITS.lock().await;
    account.validate()?;
    if parse_file_key(&change.key).is_none() {
        return Err("TAG_FILE_INVALID".into());
    }
    change.add = change
        .add
        .iter()
        .map(|v| normalize(v))
        .collect::<Result<BTreeSet<_>, _>>()?
        .into_iter()
        .collect();
    change.remove = change
        .remove
        .iter()
        .map(|v| normalize(v))
        .collect::<Result<BTreeSet<_>, _>>()?
        .into_iter()
        .collect();
    if change.add.len() + change.remove.len() > 100 {
        return Err("TAG_LIMIT".into());
    }
    let store = Store::open(&account.root, account.owner)?;
    if change.sync {
        let pending = TagStatus {
            key: change.key.clone(),
            tags: Vec::new(),
            status: "pending".into(),
            error: None,
            pending: Some(change.clone()),
        };
        account.commit(|| store.put_record("tag-status", &change.key, &pending))?;
        match remote(app, account, &change.key, Some(&change)).await {
            Ok((caption, _)) => {
                import(account, &change.key, &caption)?;
            }
            Err(error) => {
                account.validate()?;
                let failed = TagStatus {
                    status: "failed".into(),
                    error: Some(error),
                    ..pending
                };
                account.commit(|| store.put_record("tag-status", &change.key, &failed))?;
                return Ok(failed);
            }
        }
    }
    account.commit(|| {
        for tag in &change.remove {
            store.tag(&[change.key.clone()], tag, false)?;
        }
        for tag in &change.add {
            store.tag(&[change.key.clone()], tag, true)?;
        }
        if change.sync {
            let mut local: Vec<String> =
                store.record("local-tags", &change.key)?.unwrap_or_default();
            local.retain(|tag| !change.remove.contains(tag));
            store.put_record("local-tags", &change.key, &local)?;
        }
        if !change.sync {
            let mut local: Vec<String> =
                store.record("local-tags", &change.key)?.unwrap_or_default();
            local.retain(|v| !change.remove.contains(v));
            for tag in &change.add {
                if !local.contains(tag) {
                    local.push(tag.clone());
                }
            }
            store.put_record("local-tags", &change.key, &local)?;
        }
        Ok(())
    })?;
    let tags = store
        .file(&change.key)?
        .map(|v| v.tags)
        .unwrap_or_else(|| change.add.clone());
    let result = TagStatus {
        key: change.key.clone(),
        tags,
        status: if change.sync { "synced" } else { "local" }.into(),
        error: None,
        pending: None,
    };
    account.commit(|| store.put_record("tag-status", &change.key, &result))?;
    Ok(result)
}
#[tauri::command]
pub async fn cmd_edit_file_tags(
    app: tauri::AppHandle,
    owner_id: String,
    edits: Vec<TagEdit>,
) -> Result<Vec<TagStatus>, String> {
    if edits.len() > 500 {
        return Err("TAG_LIMIT".into());
    }
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    let mut result = Vec::new();
    for change in edits {
        result.push(edit(&app, &account, change).await?);
    }
    Ok(result)
}
#[tauri::command]
pub async fn cmd_get_tag_state(
    app: tauri::AppHandle,
    owner_id: String,
) -> Result<TagState, String> {
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    let store = Store::open(&root, account.owner)?;
    account.validate()?;
    Ok(TagState {
        owner_id,
        common: store.record("common-tags", "list")?.unwrap_or_default(),
        files: store.records("tag-status")?,
    })
}

#[tauri::command]
pub async fn cmd_get_file_tag_values(
    app: tauri::AppHandle,
    owner_id: String,
    keys: Vec<String>,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, String> {
    if keys.len() > 500 {
        return Err("TAG_LIMIT".into());
    }
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    #[cfg(feature = "native-e2e")]
    let root = app
        .try_state::<FixtureTags>()
        .map(|fixture| fixture.root.clone())
        .unwrap_or(root);
    tokio::task::spawn_blocking(move || {
        let account = AccountGuard::open(&root, Some(&owner_id))?;
        let store = Store::open(&root, account.owner)?;
        let values = store.file_tag_values(&keys)?;
        #[cfg(feature = "native-e2e")]
        crate::native_e2e::file_tags::before_return(&account)?;
        account.validate()?;
        Ok(values)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn cmd_save_common_tags(
    app: tauri::AppHandle,
    owner_id: String,
    tags: Vec<CommonTag>,
) -> Result<(), String> {
    if tags.len() > 100 {
        return Err("TAG_LIMIT".into());
    }
    let mut normalized = Vec::new();
    let mut seen = BTreeSet::new();
    for mut tag in tags {
        tag.name = normalize(&tag.name)?;
        if tag.color.len() != 7
            || !tag.color.starts_with('#')
            || !tag.color[1..].bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("TAG_COLOR_INVALID".into());
        }
        if seen.insert(tag.name.clone()) {
            normalized.push(tag);
        }
    }
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    account.commit(|| {
        Store::open(&root, account.owner)?.put_record("common-tags", "list", &normalized)
    })
}
pub(crate) async fn refresh(
    app: &tauri::AppHandle,
    account: &AccountGuard,
    keys: &[String],
) -> Result<(), String> {
    let mut changed = Vec::new();
    let refreshed = async {
        for key in keys {
            let (caption, _) = remote(app, account, key, None).await?;
            if import(account, key, &caption)? {
                changed.push(key.clone());
            }
        }
        Ok(())
    }
    .await;
    // Earlier files have already committed even when a later remote read
    // fails. Publish only that successful prefix, with the same account fence,
    // then retain the refresh error for the caller.
    emit_changes(app, account, &changed)?;
    refreshed
}
#[tauri::command]
pub async fn cmd_refresh_file_tags(
    app: tauri::AppHandle,
    owner_id: String,
    keys: Vec<String>,
) -> Result<(), String> {
    if keys.len() > 500 {
        return Err("TAG_LIMIT".into());
    }
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    #[cfg(feature = "native-e2e")]
    let root = app
        .try_state::<FixtureTags>()
        .map(|fixture| fixture.root.clone())
        .unwrap_or(root);
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    refresh(&app, &account, &keys).await
}
