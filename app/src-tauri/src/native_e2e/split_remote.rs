use super::{error, raw_inventory_row};
use crate::{
    workspace::{store::Store, AccountGuard},
    TelegramState,
};
use grammers_client::{
    types::{Message, Peer, PeerMap, User},
    Client,
};
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};
use tauri::Manager;

#[derive(Clone, Serialize, Deserialize)]
struct Row {
    id: i32,
    document: i64,
    name: String,
    caption: String,
    size: u64,
    grouped: Option<i64>,
    random: i64,
    #[serde(default)]
    playable_video: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Remote {
    rows: BTreeMap<i32, Row>,
    next: i32,
    fault: String,
    events: Vec<Value>,
    #[serde(default)]
    upload_mode: bool,
    #[serde(default)]
    part_limit: u64,
    #[serde(default)]
    normalize_names: bool,
    #[serde(default)]
    sent_bytes: u64,
    #[serde(default)]
    hold_upload_at: Option<usize>,
    #[serde(default)]
    staged: BTreeMap<i64, Row>,
    #[serde(skip)]
    path: PathBuf,
}
static REMOTE: LazyLock<Mutex<Option<Remote>>> = LazyLock::new(|| Mutex::new(None));
static UPLOAD_RELEASE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static UPLOAD_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
struct HeldUpload;
impl Drop for HeldUpload {
    fn drop(&mut self) {
        UPLOAD_HELD.store(false, std::sync::atomic::Ordering::Release);
    }
}
pub(crate) fn upload_held() -> bool {
    UPLOAD_HELD.load(std::sync::atomic::Ordering::Acquire)
}
pub(crate) fn hold_upload(ordinal: usize) -> Result<(), String> {
    if ordinal == 0 {
        return Err("Invalid controlled upload ordinal".into());
    }
    let mut guard = REMOTE.lock().map_err(error)?;
    let remote = guard.as_mut().ok_or("Synthetic split upload not started")?;
    remote.hold_upload_at = Some(ordinal);
    remote.save()
}
pub(crate) fn release_upload() -> Result<(), String> {
    let mut guard = REMOTE.lock().map_err(error)?;
    let remote = guard.as_mut().ok_or("Synthetic split upload not started")?;
    remote.hold_upload_at = None;
    remote.save()?;
    UPLOAD_RELEASE.notify_waiters();
    Ok(())
}
impl Remote {
    fn save(&self) -> Result<(), String> {
        crate::atomic_fs::write_private_atomic(
            &self.path,
            &serde_json::to_vec(self).map_err(error)?,
        )
        .map_err(error)
    }
}
fn message(client: &Client, row: &Row) -> Message {
    let mut raw = raw_inventory_row(&json!({ "id":row.id,"documentId":row.document,"name":row.name,"caption":row.caption,"size":row.size,"mime":"video/mp4","date":1000+row.id })).0;
    if let tl::enums::Message::Message(value) = &mut raw {
        value.grouped_id = row.grouped;
        if row.playable_video {
            if let Some(tl::enums::MessageMedia::Document(media)) = &mut value.media {
                if let Some(tl::enums::Document::Document(document)) = &mut media.document {
                    document.attributes.push(
                        grammers_client::types::Attribute::Video {
                            round_message: false,
                            supports_streaming: true,
                            duration: std::time::Duration::from_secs(3),
                            w: 1280,
                            h: 720,
                        }
                        .into(),
                    );
                }
            }
        }
        value.peer_id = tl::types::PeerUser { user_id: 9 }.into();
    }
    Message::from_raw(
        client,
        raw,
        None,
        &PeerMap::new([tl::types::UserEmpty { id: 9 }.into()], []),
    )
}
pub(crate) fn me() -> Option<User> {
    REMOTE.lock().ok()?.as_ref()?;
    Some(User::from_raw(tl::types::UserEmpty { id: 101 }.into()))
}
pub(crate) fn lookup(client: &Client, _peer: &Peer, ids: &[i32]) -> Option<Vec<Option<Message>>> {
    let remote = REMOTE.lock().ok()?;
    let remote = remote.as_ref()?;
    Some(
        ids.iter()
            .map(|id| remote.rows.get(id).map(|row| message(client, row)))
            .collect(),
    )
}
pub(crate) fn inventory(client: &Client) -> Option<Vec<Arc<Message>>> {
    let remote = REMOTE.lock().ok()?;
    let remote = remote.as_ref()?;
    Some(
        remote
            .rows
            .values()
            .map(|row| Arc::new(message(client, row)))
            .collect(),
    )
}
pub(crate) fn upload_part_limit() -> Option<u64> {
    let guard = REMOTE.lock().ok()?;
    let remote = guard.as_ref()?;
    remote.upload_mode.then_some(remote.part_limit)
}
/// Cross the same local-upload entry, staging and account scope as a queue
/// worker. Only the Telegram transport and its small-fixture threshold differ.
pub(crate) async fn upload_entry(
    root: &std::path::Path,
    app: &tauri::AppHandle,
    request: &Value,
) -> Result<Value, String> {
    let owner = request["owner"].as_str().unwrap_or("101");
    let account = AccountGuard::open(root, Some(owner))?;
    let source = super::child(root, super::text(request, "source")?)?;
    let upload = crate::commands::fs::LocalUpload {
        path: source.to_string_lossy().into(),
        transfer_id: Some(
            request["transfer"]
                .as_str()
                .unwrap_or("synthetic-split-upload")
                .into(),
        ),
        sync_path: request["syncPath"].as_str().map(str::to_owned),
        options: crate::commands::fs::UploadOptions {
            folder_id: Some(request["folder"].as_i64().unwrap_or(9)),
            dedup_mode: None,
            protection_mode: Some(request["protection"].as_str().unwrap_or("standard").into()),
            prompt_token: None,
            protect_metadata: Some(false),
            video_upload_mode: Some(request["videoMode"].as_str().unwrap_or("file").into()),
            video_filename_caption: request["filenameCaption"].as_bool(),
        },
    };
    crate::workspace::with_operation_account(
        &account,
        crate::commands::fs::upload_local_file(
            upload,
            crate::commands::fs::TransferContext::from_app(app),
            Some(owner.into()),
        ),
    )
    .await
    .map(|id| json!(id))
}
pub(crate) async fn transmit<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    size: u64,
    name: String,
) -> Result<grammers_client::types::media::Uploaded, String> {
    use tokio::io::AsyncReadExt;
    if size == 0 || size > 1024 * 1024 {
        return Err("Synthetic split upload is outside its byte bound".into());
    }
    let ordinal = {
        let mut guard = REMOTE.lock().map_err(error)?;
        let remote = guard.as_mut().ok_or("Synthetic split upload not started")?;
        let ordinal = remote.staged.len() + 1;
        if remote.fault == format!("upload_part_{ordinal}") {
            remote.fault.clear();
            remote
                .events
                .push(json!({"type":"upload_rejected","ordinal":ordinal,"name":name,"size":size}));
            remote.save()?;
            return Err("MEDIA_SPLIT_FIXTURE_UPLOAD_FAILURE: Controlled part upload failed".into());
        }
        ordinal
    };
    let mut held = None;
    loop {
        let released = UPLOAD_RELEASE.notified();
        let waiting = REMOTE
            .lock()
            .map_err(error)?
            .as_ref()
            .is_some_and(|remote| remote.hold_upload_at == Some(ordinal));
        if !waiting {
            break;
        }
        if held.is_none() {
            UPLOAD_HELD.store(true, std::sync::atomic::Ordering::Release);
            held = Some(HeldUpload);
        }
        released.await;
    }
    drop(held);
    let mut bytes = Vec::new();
    reader
        .take(size + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(error)?;
    if bytes.len() as u64 != size {
        return Err("Synthetic split upload is incomplete".into());
    }
    let mut guard = REMOTE.lock().map_err(error)?;
    let remote = guard.as_mut().ok_or("Synthetic split upload not started")?;
    let document = 20_000 + remote.staged.len() as i64;
    let payload_name = format!("split-uploaded-{document}.mp4");
    let payload_path = remote
        .path
        .parent()
        .ok_or("Synthetic split peer root missing")?
        .join(&payload_name);
    crate::atomic_fs::write_private_atomic(&payload_path, &bytes).map_err(error)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    remote.staged.insert(
        document,
        Row {
            id: 0,
            document,
            name: name.clone(),
            caption: String::new(),
            size,
            grouped: None,
            random: 0,
            playable_video: false,
        },
    );
    remote.sent_bytes += size;
    remote
        .events
        .push(json!({"type":"upload_bytes","document":document,"name":name,"size":size,"payload_path":payload_name,"sha256":digest}));
    remote.save()?;
    Ok(grammers_client::types::media::Uploaded::from_raw(
        tl::types::InputFileBig {
            id: document,
            parts: 1,
            name,
        }
        .into(),
    ))
}
pub(crate) fn upload_media(
    media: &tl::types::InputMediaUploadedDocument,
) -> Option<Result<tl::enums::MessageMedia, String>> {
    let mut guard = REMOTE.lock().ok()?;
    let remote = guard.as_mut()?;
    if !remote.upload_mode {
        return None;
    }
    Some((|| {
        let document = match &media.file {
            tl::enums::InputFile::File(file) => file.id,
            tl::enums::InputFile::Big(file) => file.id,
            _ => return Err("Missing synthetic uploaded file".into()),
        };
        let index = remote
            .staged
            .keys()
            .position(|id| *id == document)
            .ok_or("Missing staged split document")?;
        let row = remote
            .staged
            .get_mut(&document)
            .ok_or("Missing staged split document")?;
        if remote.normalize_names {
            row.name = format!("normalized_video_{}.mp4", index + 1);
        }
        row.playable_video = !media.force_file;
        let mut attributes = media.attributes.clone();
        for attribute in &mut attributes {
            if let tl::enums::DocumentAttribute::Filename(filename) = attribute {
                filename.file_name = row.name.clone();
            }
        }
        let doc = tl::types::Document {
            id: document,
            access_hash: 1,
            file_reference: vec![1],
            date: 1000,
            mime_type: media.mime_type.clone(),
            size: row.size as i64,
            thumbs: None,
            video_thumbs: None,
            dc_id: 1,
            attributes,
        };
        remote.events.push(json!({"type":"upload_media","document":document,"remoteName":row.name,"size":row.size}));
        remote.save()?;
        Ok(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: !media.force_file,
            round: false,
            voice: false,
            document: Some(doc.into()),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        }
        .into())
    })())
}
pub(crate) fn rename(id: i32, caption: &str) -> Option<Result<(), String>> {
    let mut guard = REMOTE.lock().ok()?;
    let remote = guard.as_mut()?;
    Some((|| {
        let row = remote
            .rows
            .get_mut(&id)
            .ok_or("Synthetic rename message missing")?;
        row.caption = caption.to_owned();
        remote
            .events
            .push(json!({"type":"rename","id":id,"caption":caption}));
        remote.save()
    })())
}
pub(crate) fn change_metadata(request: &Value) -> Result<(), String> {
    let mut guard = REMOTE.lock().map_err(error)?;
    let remote = guard.as_mut().ok_or("Synthetic remote not started")?;
    let id = request["id"]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .ok_or("Missing message id")?;
    let row = remote.rows.get_mut(&id).ok_or("Missing remote message")?;
    if let Some(name) = request["name"].as_str() {
        row.name = name.into();
    }
    if let Some(document) = request["document"].as_i64() {
        row.document = document;
    }
    if let Some(size) = request["size"].as_u64() {
        row.size = size;
    }
    if let Some(grouped) = request["grouped"].as_i64() {
        row.grouped = Some(grouped);
    }
    remote.save()
}
pub(crate) fn publish(
    items: &[(i64, tl::enums::InputMedia, String)],
) -> Option<Result<Vec<i32>, String>> {
    let mut guard = REMOTE.lock().ok()?;
    let remote = guard.as_mut()?;
    Some((|| {
        let grouped = i64::from(remote.next);
        if !items.is_empty() {
            crate::upload_publication::native_media_submitted();
        }
        if remote.fault == "file_reference_after_first"
            && remote
                .events
                .iter()
                .any(|event| event["type"] == "send_group")
        {
            remote.fault.clear();
            remote.events.push(json!({"type":"send_group_rejected","count":items.len(),"reason":"FILE_REFERENCE_EXPIRED"}));
            remote.save()?;
            return Err("FILE_REFERENCE_EXPIRED: Synthetic later album reference expired".into());
        }
        let mut ids = Vec::new();
        for (random, media, caption) in items {
            let tl::enums::InputMedia::Document(media) = media else {
                return Err("Unexpected video reupload".into());
            };
            let tl::enums::InputDocument::Document(document) = &media.id else {
                return Err("Missing document reference".into());
            };
            if let Some(row) = remote.rows.values().find(|row| row.random == *random) {
                ids.push(row.id);
                continue;
            }
            let source = remote
                .rows
                .values()
                .find(|row| row.document == document.id)
                .cloned()
                .or_else(|| remote.staged.get(&document.id).cloned())
                .ok_or("Unknown document")?;
            let id = remote.next;
            remote.next += 1;
            remote.rows.insert(
                id,
                Row {
                    id,
                    caption: caption.clone(),
                    grouped: Some(grouped),
                    random: *random,
                    ..source
                },
            );
            ids.push(id);
        }
        remote.events.push(
            json!({"type":"send_group","count":items.len(),"ids":ids,"videoBytesUploaded":0}),
        );
        let lost = remote.fault == "reply_lost";
        if lost {
            remote.fault.clear();
        }
        remote.save()?;
        if lost {
            Err("Synthetic reply lost after publication".into())
        } else {
            Ok(ids)
        }
    })())
}
pub(crate) fn delete(ids: &[i32]) -> Option<Result<(), String>> {
    let mut guard = REMOTE.lock().ok()?;
    let remote = guard.as_mut()?;
    Some((|| {
        if remote.fault == "delete_once" {
            remote.fault.clear();
            remote.save()?;
            return Err("Synthetic cleanup failure".into());
        }
        for id in ids {
            remote.rows.remove(id);
        }
        remote.events.push(json!({"type":"delete","ids":ids}));
        remote.save()
    })())
}
/// A separate client edits the file-backed remote messages; production
/// inventory and metadata readers must discover the new captions themselves.
pub(crate) fn external_changes(request: &Value) -> Result<Vec<i32>, String> {
    let mut guard = REMOTE.lock().map_err(error)?;
    let remote = guard
        .as_mut()
        .ok_or("Synthetic Telegram peer is unavailable")?;
    let mut changed = Vec::new();
    if let Some(edits) = request["edits"].as_array() {
        for edit in edits {
            let id = edit["id"].as_i64().ok_or("Missing synthetic message ID")? as i32;
            let row = remote
                .rows
                .get_mut(&id)
                .ok_or("Missing synthetic message")?;
            row.caption = edit["caption"]
                .as_str()
                .ok_or("Missing synthetic caption")?
                .into();
            changed.push(id);
        }
    }
    if let Some(additions) = request["add"].as_array() {
        for addition in additions {
            let id = addition["id"]
                .as_i64()
                .ok_or("Missing synthetic message ID")? as i32;
            if id <= 0 || remote.rows.contains_key(&id) {
                return Err("Invalid synthetic message addition".into());
            }
            let row = Row {
                id,
                document: 10000 + i64::from(id),
                name: addition["name"]
                    .as_str()
                    .ok_or("Missing synthetic name")?
                    .into(),
                caption: addition["caption"].as_str().unwrap_or_default().into(),
                size: addition["size"].as_u64().unwrap_or(1000),
                grouped: None,
                random: 0,
                playable_video: false,
            };
            remote.rows.insert(id, row);
            changed.push(id);
        }
    }
    if let Some(removals) = request["delete"].as_array() {
        for removal in removals {
            let id = removal.as_i64().ok_or("Missing synthetic removal ID")? as i32;
            remote.rows.remove(&id);
            changed.push(id);
        }
    }
    remote.save()?;
    changed.sort_unstable();
    changed.dedup();
    Ok(changed)
}
pub(crate) async fn start(
    root: &std::path::Path,
    app: &tauri::AppHandle,
    request: &Value,
) -> Result<Value, String> {
    let session = crate::workspace::open_session(root).map_err(error)?;
    crate::workspace::register_session(root, &session)?;
    let pool = grammers_mtsender::SenderPool::new(session.clone(), 1);
    let client = Client::new(&pool);
    drop(pool);
    let state = app.state::<TelegramState>();
    *state.session.lock().await = Some(session);
    *state.client.lock().await = Some(client);
    state.peer_cache.write().await.insert(
        9,
        Peer::User(User::from_raw(tl::types::UserEmpty { id: 9 }.into())),
    );
    let path = root.join("split-remote.json");
    let mut remote: Remote = if path.is_file() {
        serde_json::from_slice(&std::fs::read(&path).map_err(error)?).map_err(error)?
    } else {
        Remote {
            next: 1000,
            ..Remote::default()
        }
    };
    remote.path = path;
    if let Some(fault) = request["fault"].as_str() {
        remote.fault = fault.into();
    }
    if request["upload"] == true {
        remote.upload_mode = true;
        remote.part_limit = request["partLimit"]
            .as_u64()
            .filter(|limit| (4096..=1_048_576).contains(limit))
            .ok_or("Synthetic splitter limit outside byte bound")?;
        remote.normalize_names = request["normalizeNames"] == true;
    }
    let account = AccountGuard::open(root, Some("101"))?;
    let store = Store::open(root, 101)?;
    if remote.rows.is_empty() && !remote.upload_mode {
        let total = request["parts"].as_u64().unwrap_or(7) as usize;
        let mut files = Vec::new();
        for index in 1..=total {
            let id = 200 - index as i32;
            let name = request["names"]
                .as_array()
                .and_then(|names| names.get(index - 1))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Legacy movie - {index:03} of {total:03}.mp4"));
            let caption = request["captions"]
                .as_array()
                .and_then(|captions| captions.get(index - 1))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            remote.rows.insert(
                id,
                Row {
                    id,
                    document: 10000 + i64::from(id),
                    name: name.clone(),
                    caption,
                    size: 1000,
                    grouped: request["grouped"].as_i64(),
                    random: 0,
                    playable_video: request["playableVideo"] == true,
                },
            );
            files.push(serde_json::from_value(json!({"id":id,"folder_id":9,"name":name,"size":1000,"mime_type":"video/mp4","file_ext":"mp4","icon_type":"file","created_at":"2026-12-20T00:00:00Z","encryption_state":"plain"})).map_err(error)?);
        }
        account.commit(|| store.remember_files(&files, "Test videos", "split-remote"))?;
    }
    remote.save()?;
    *REMOTE.lock().map_err(error)? = Some(remote);
    Ok(json!(true))
}
pub(crate) fn report() -> Result<Value, String> {
    let guard = REMOTE.lock().map_err(error)?;
    let remote = guard.as_ref().ok_or("Not started")?;
    let rows: Vec<_> = remote
        .rows
        .values()
        .map(|row| json!({"id":row.id,"document":row.document,"name":row.name,"size":row.size,"caption":row.caption,"grouped":row.grouped}))
        .collect();
    Ok(
        json!({"ids":remote.rows.keys().collect::<Vec<_>>(),"rows":rows,"events":remote.events,"sentBytes":remote.sent_bytes}),
    )
}
