//! Isolated backend process for native E2E journeys, excluded from normal builds.
//!
//! The protocol drives production storage, crypto and loopback HTTP services.
//! It does not simulate a Tauri window or claim authenticated Telegram coverage.
mod assets;
pub(crate) mod encrypted_moves;
pub(crate) mod file_tags;
pub(crate) mod flood_wait;
mod http;
pub(crate) mod media_hls;
mod media_reader;
mod media_split_lifecycle;
mod media_split_temp;
pub(crate) mod multipart;
mod multipart_surfaces;
mod offline_resume;
mod organization;
mod profiles;
pub(crate) mod remote_upload;
pub(crate) mod split_remote;
mod sync;
mod transfer;
pub(crate) mod upload_dedup;
mod upload_order;
mod video_preview;
mod workspace;

use crate::commands::{download_destination, TelegramState};
use crate::crypto::{
    self,
    envelope::encrypt_reader::{EncryptingReader, EncryptionSession},
    envelope::EnvelopeHeader,
    secret::SecretKey,
    state::CryptoState,
    vault::FileVault,
};
use crate::sync_engine::{
    self, config as sync_config, native_fixture::NativeSyncFixture, policy::StoredPairPolicy,
    SyncEngine,
};
use crate::transfer_engine::{TransferDirection, TransferJob, TransferLimits, TransferStore};
use crate::workspace::{store::Store, AccountGuard};
use grammers_session::{storages::SqliteSession, types::PeerInfo, Session};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64},
        Arc,
    },
};
use tauri::{Emitter, Manager};
use tokio::sync::{Mutex, RwLock};

// Allow bounded source work while lifecycle journeys exercise notifications and retention.
const INVENTORY_FIXTURE_RECONCILIATION: Duration = Duration::from_secs(30);

// Construct large fixture futures outside the caller's async frame. Calling
// Box::pin directly in each match arm can still reserve space for every
// temporary on the same stack in debug builds.
#[inline(never)]
fn on_heap<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn text<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request[key]
        .as_str()
        .ok_or_else(|| format!("Missing {key}"))
}

fn child(root: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || Path::new(name).components().count() != 1 || name == "." || name == ".." {
        return Err("Expected a fixture filename".into());
    }
    Ok(root.join(name))
}
/// Stands in for Telegram's part storage: every part is kept as a file, and
/// one chosen part can be refused to interrupt the upload.
struct FixtureSink {
    directory: PathBuf,
    fail_at: Option<i32>,
    saved: std::sync::Mutex<Vec<i32>>,
}

impl crate::resumable_upload::PartSink for FixtureSink {
    async fn save_part(
        &self,
        file_id: i64,
        part: i32,
        _total_parts: i32,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if self.fail_at == Some(part) {
            return Err("Upload failed: connection reset by peer".into());
        }
        tokio::fs::write(self.directory.join(format!("{file_id}-{part}.part")), bytes)
            .await
            .map_err(error)?;
        self.saved
            .lock()
            .map_err(|_| "Fixture sink lock poisoned".to_string())?
            .push(part);
        Ok(())
    }
}

struct FixtureProxySecret(PathBuf);
impl crate::vpn_optimizer::ProxySecretStore for FixtureProxySecret {
    fn read(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.0) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }
    fn write(&self, value: Option<&str>) -> Result<(), String> {
        match value {
            Some(value) => std::fs::write(&self.0, value).map_err(error),
            None => match std::fs::remove_file(&self.0) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.to_string()),
            },
        }
    }
}

struct SlowFixtureProxySecret {
    root: PathBuf,
}

impl crate::vpn_optimizer::ProxySecretStore for SlowFixtureProxySecret {
    fn read(&self) -> Result<Option<String>, String> {
        std::fs::write(self.root.join("proxy-io-started"), b"started").map_err(error)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !self.root.join("proxy-io-release").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        crate::vpn_optimizer::ProxySecretStore::read(&FixtureProxySecret(
            self.root.join("proxy-credential"),
        ))
    }
    fn write(&self, value: Option<&str>) -> Result<(), String> {
        crate::vpn_optimizer::ProxySecretStore::write(
            &FixtureProxySecret(self.root.join("proxy-credential")),
            value,
        )
    }
}

/// The folder every upload journey targets.
const UPLOAD_FOLDER: i64 = 4242;

// Control the Telegram RPCs and scan notification. Run the production
// polling, DC migration and challenge handoff against this child's session.
async fn fixture_qr_sign_in(
    app: &tauri::App,
    session: &SqliteSession,
    attempt: u64,
    outcome: &str,
) -> Result<Value, String> {
    use grammers_mtsender::InvocationError;
    use grammers_session::updates::UpdatesLike;
    use grammers_tl_types::{enums, types};
    let state = app.state::<TelegramState>();
    let feed = state.scheduled_receipts.connect();
    let original_dc = session.home_dc_id();
    let mut imports = 0;
    let mut exports = 0;
    let password_needed = || {
        InvocationError::Rpc(
            types::RpcError {
                error_code: 401,
                error_message: "SESSION_PASSWORD_NEEDED".into(),
            }
            .into(),
        )
    };
    let mut step = async |starting| {
        crate::commands::auth::handle_qr_login_token(
            None,
            &state,
            attempt,
            starting,
            async |_| {
                exports += 1;
                if starting {
                    Ok(types::auth::LoginToken {
                        token: vec![1],
                        expires: i32::MAX,
                    }
                    .into())
                } else if outcome == "direct" {
                    Err(password_needed())
                } else {
                    Ok(types::auth::LoginTokenMigrateTo {
                        dc_id: 4,
                        token: vec![42],
                    }
                    .into())
                }
            },
            async |_, dc, token| {
                imports += 1;
                assert_eq!(dc, 4);
                assert_eq!(token, vec![42]);
                if outcome == "success" {
                    return Ok(types::auth::LoginTokenSuccess {
                        authorization: types::auth::Authorization {
                            setup_password_required: false,
                            otherwise_relogin_days: None,
                            tmp_sessions: None,
                            future_auth_token: None,
                            user: types::UserEmpty { id: 101 }.into(),
                        }
                        .into(),
                    }
                    .into());
                }
                if outcome == "reconnect_import" {
                    state.sync_readiness.invalidate();
                }
                if outcome == "cancel_import" {
                    crate::commands::cmd_auth_cancel_code(app.state())
                        .await
                        .unwrap();
                }
                Err(password_needed())
            },
            async |_| {
                let expected = if outcome == "direct" { original_dc } else { 4 };
                if session.home_dc_id() != expected {
                    return Err("Challenge requested on the wrong DC".into());
                }
                Ok(fixture_password_challenge("qr hint"))
            },
        )
        .await
    };
    let initial = step(true).await?;
    let waiting = step(false).await?;
    feed.observe(UpdatesLike::Updates(
        types::UpdateShort {
            update: enums::Update::LoginToken,
            date: 1,
        }
        .into(),
    ));
    let (reply, failure) = match step(false).await {
        Ok(reply) => (Some(reply), None),
        Err(error) => (None, Some(error)),
    };
    Ok(json!({
        "error":failure,
        "initial":initial, "waiting":waiting, "reply":reply, "imports":imports,
        "exports":exports, "originalDc":original_dc, "dc":session.home_dc_id(),
    }))
}

// Run real local settings commands concurrently. The integration profile is
// disposable and neither local server is enabled.
#[cfg(desktop)]
async fn persist_settings_concurrently(
    app: tauri::AppHandle,
    data: PathBuf,
) -> Result<Value, String> {
    use crate::commands::{api_settings, webdav_settings};
    api_settings::cmd_update_api_settings(false, 8550, app.clone()).await?;
    webdav_settings::cmd_update_webdav_settings(false, 8551, false, None, app.clone()).await?;
    #[cfg(unix)]
    {
        // Model older permissive settings even on hosts with a strict umask.
        use std::os::unix::fs::PermissionsExt;
        for name in ["api_settings.json", "webdav_settings.json"] {
            std::fs::set_permissions(data.join(name), std::fs::Permissions::from_mode(0o644))
                .map_err(error)?;
        }
    }

    let writers = ["rest", "rest", "dav", "dav", "quota"];
    let ready = Arc::new(std::sync::Barrier::new(writers.len()));
    let mut tasks = tokio::task::JoinSet::new();
    for writer in writers {
        let ready = ready.clone();
        let app = app.clone();
        tasks.spawn_blocking(move || {
            ready.wait();
            tokio::runtime::Handle::current().block_on(async move {
                let hash = match writer {
                    "rest" => {
                        let key = api_settings::cmd_regenerate_api_key(app).await?;
                        Some(api_settings::hash_key(&key))
                    }
                    "dav" => {
                        let link = webdav_settings::cmd_regenerate_webdav_token(app).await?;
                        Some(webdav_settings::hash_token(&link.token))
                    }
                    "quota" => {
                        app.state::<Arc<crate::bandwidth::BandwidthManager>>()
                            .set_limit(131072)?;
                        None
                    }
                    _ => unreachable!(),
                };
                Ok::<_, String>((writer, hash))
            })
        });
    }
    let mut result = json!({"data":data,"rest":[],"dav":[]});
    while let Some(done) = tasks.join_next().await {
        let (writer, hash) = done.map_err(error)??;
        if let Some(hash) = hash {
            result[writer].as_array_mut().unwrap().push(json!(hash));
        }
    }
    Ok(result)
}

// Only the Telegram challenge exchange is synthetic. The command consumes the
// real native token, checks the session generation and persists the verified peer.
fn fixture_password_challenge(marker: &str) -> grammers_client::types::PasswordToken {
    use grammers_tl_types::{enums, types};
    grammers_client::types::PasswordToken::new(types::account::Password {
        has_recovery: false,
        has_secure_values: false,
        has_password: true,
        current_algo: None,
        srp_b: None,
        srp_id: None,
        hint: Some(marker.to_owned()),
        email_unconfirmed_pattern: None,
        new_algo: enums::PasswordKdfAlgo::Unknown,
        new_secure_algo: enums::SecurePasswordKdfAlgo::Unknown,
        secure_random: Vec::new(),
        pending_reset_date: None,
        login_email_pattern: None,
    })
}

fn disconnected() -> Arc<TelegramState> {
    Arc::new(TelegramState {
        client: Arc::new(Mutex::new(None)),
        session: Arc::new(Mutex::new(None)),
        phone_login: Arc::new(Mutex::new(None)),
        qr_pending: Default::default(),
        password_token: Arc::new(Mutex::new(None)),
        api_id: Arc::new(Mutex::new(None)),
        auth_attempt_counter: Arc::new(AtomicU64::new(0)),
        flood_wait_until_ms: Default::default(),
        flood_notify: Default::default(),
        flood_owners: Default::default(),
        sync_readiness: Default::default(),
        runner_shutdown: Arc::new(std::sync::Mutex::new(None)),
        runner_done: Arc::new(tokio::sync::Mutex::new(None)),
        runner_count: Arc::new(AtomicU32::new(0)),
        #[cfg(desktop)]
        scheduled_receipts: Default::default(),
        peer_cache: Arc::new(RwLock::new(HashMap::new())),
        active_file_loads: Arc::new(RwLock::new(HashMap::new())),
        cancelled_transfers: Arc::new(RwLock::new(HashSet::new())),
    })
}

#[derive(Clone)]
struct MediaFixture {
    bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    network: Arc<crate::vpn_optimizer::NetworkConfig>,
    root: PathBuf,
    source: PathBuf,
    filename: String,
    resolutions: Arc<AtomicU64>,
    cache: Arc<crate::server::MediaResolutionCache<PathBuf>>,
    resolution_gate: Arc<tokio::sync::Notify>,
    body_checkpoint: Arc<tokio::sync::Barrier>,
}

fn fixture_download(
    source: PathBuf,
    start: u64,
    fail_after: Option<u64>,
    delay_ms: u64,
    mut after_first_chunk: Option<Arc<tokio::sync::Barrier>>,
) -> impl futures::Stream<Item = Result<actix_web::web::Bytes, actix_web::Error>> {
    async_stream::stream! {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut file = match tokio::fs::File::open(source).await {
            Ok(file) => file,
            Err(error) => { yield Err(actix_web::error::ErrorBadGateway(error)); return; }
        };
        if let Err(error) = file.seek(std::io::SeekFrom::Start(start / 524_288 * 524_288)).await {
            yield Err(actix_web::error::ErrorBadGateway(error)); return;
        }
        let mut delivered = 0;
        loop {
            if fail_after.is_some_and(|limit| delivered >= limit) {
                yield Err(actix_web::error::ErrorBadGateway("Fixture download interrupted")); return;
            }
            let mut bytes = vec![0; 65_536];
            let count = match file.read(&mut bytes).await {
                Ok(0) => return,
                Ok(count) => count,
                Err(error) => { yield Err(actix_web::error::ErrorBadGateway(error)); return; }
            };
            bytes.truncate(count);
            if delay_ms > 0 { tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await; }
            delivered += count as u64;
            yield Ok(actix_web::web::Bytes::from(bytes));
            if let Some(checkpoint) = after_first_chunk.take() {
                checkpoint.wait().await; // Acknowledge that the first block was sent.
                checkpoint.wait().await; // Wait for the test to release the next block.
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaFixtureQuery {
    owner: String,
    fail_after: Option<u64>,
    declared_size: Option<u64>,
    #[serde(default)]
    delay_ms: u64,
    #[serde(default)]
    protected: bool,
    credential: Option<u64>,
    #[serde(default)]
    resolve_failure: bool,
    #[serde(default)]
    message_id: i32,
    #[serde(default)]
    wait_for_resolution: bool,
    #[serde(default)]
    hold_after_first_chunk: bool,
}

async fn fixture_media(
    request: actix_web::HttpRequest,
    query: actix_web::web::Query<MediaFixtureQuery>,
    fixture: actix_web::web::Data<MediaFixture>,
    crypto: actix_web::web::Data<CryptoState>,
) -> actix_web::HttpResponse {
    let account = match AccountGuard::open(&fixture.root, Some(&query.owner)) {
        Ok(account) => account,
        Err(_) => return actix_web::HttpResponse::NotFound().finish(),
    };
    let source = match fixture
        .cache
        .resolve(&account, (None, query.message_id), || async {
            fixture
                .resolutions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if query.wait_for_resolution {
                fixture.resolution_gate.notified().await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            if query.resolve_failure {
                return Err("Fixture resolution interrupted".into());
            }
            Ok(fixture.source.clone())
        })
        .await
    {
        Ok(source) => source,
        Err(error) if error.starts_with("ACCOUNT_") => {
            return actix_web::HttpResponse::NotFound().finish()
        }
        Err(_) => return actix_web::HttpResponse::BadGateway().finish(),
    };
    let size = match tokio::fs::metadata(&source).await {
        Ok(metadata) => query.declared_size.unwrap_or(metadata.len()),
        Err(_) => return actix_web::HttpResponse::NotFound().finish(),
    };
    if query.protected {
        let Some(credential) = query.credential else {
            return actix_web::HttpResponse::Locked().finish();
        };
        let key = match crypto
            .operation_wrapping_key(credential, crypto::state::OperationClass::MediaStream)
        {
            Ok(key) => key,
            Err(_) => return actix_web::HttpResponse::Locked().finish(),
        };
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::open(&source).await.unwrap();
        let mut bytes = vec![0; crypto::policy::MAX_HEADER_LENGTH];
        let count = file.read(&mut bytes).await.unwrap();
        bytes.truncate(count);
        let header = match EnvelopeHeader::parse(&bytes) {
            Ok(header) => header,
            Err(error) => return actix_web::HttpResponse::BadRequest().body(error.to_string()),
        };
        let record = crate::server::EncryptedStreamRecord {
            header: bytes[..header.core.header_length as usize].to_vec(),
            plaintext_size: header.core.total_plaintext_length,
        };
        return crate::server::build_encrypted_media_response_from_source(
            &request,
            record,
            &key,
            &account,
            crate::server::ProtectedStreamAccess {
                bandwidth: fixture.bandwidth.clone(),
                network: fixture.network.clone(),
                account: account.clone(),
                state: crypto.get_ref().clone(),
                credential,
            },
            move |start| fixture_download(source, start, query.fail_after, query.delay_ms, None),
        )
        .await;
    }
    let checkpoint = query
        .hold_after_first_chunk
        .then(|| fixture.body_checkpoint.clone());
    crate::server::build_media_response_from_source(
        size,
        &request,
        "application/octet-stream",
        Some(&fixture.filename),
        crate::server::StreamingExtras {
            extra_headers: vec![],
            log_label: "Fixture media",
            bandwidth: fixture.bandwidth.clone(),
            network: fixture.network.clone(),
        },
        Some(account),
        move |start, _length, _trace| {
            fixture_download(source, start, query.fail_after, query.delay_ms, checkpoint)
        },
    )
}

// Scoped to the requesting child command. No real Telegram runner is
// started, so a cold-cache header probe cannot succeed unnoticed.
tokio::task_local! {
    pub(crate) static PREVIEW_SOURCE: PreviewSource;
}

pub(crate) struct PreviewSource {
    pub message: grammers_client::types::Message,
    pub downloaded: Arc<AtomicU64>,
    pub bytes: &'static [u8],
}

fn archive_fixture_chunks(
    source: PathBuf,
) -> impl futures::Stream<Item = Result<bytes::Bytes, String>> {
    async_stream::stream! {
        use tokio::io::AsyncReadExt;
        let mut file=match tokio::fs::File::open(source).await { Ok(file)=>file,Err(error)=>{yield Err(error.to_string());return;} };
        loop {
            let mut bytes=vec![0;8192];
            match file.read(&mut bytes).await {
                Ok(0)=>break,
                Ok(count)=>{bytes.truncate(count);yield Ok(bytes::Bytes::from(bytes));}
                Err(error)=>{yield Err(error.to_string());return;}
            }
        }
    }
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct InventoryRow {
    id: i32,
    name: String,
    #[serde(default)]
    protected: bool,
}

impl crate::file_inventory::Row for InventoryRow {
    fn id(&self) -> i32 {
        self.id
    }
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}
#[derive(Clone)]
struct RawInventoryRow(grammers_tl_types::enums::Message);
impl crate::file_inventory::Row for RawInventoryRow {
    fn id(&self) -> i32 {
        self.0.id()
    }
    fn same(&self, other: &Self) -> bool {
        crate::file_inventory::same_listing_message(&self.0, &other.0)
    }
}
fn raw_inventory_row(value: &Value) -> RawInventoryRow {
    let document = grammers_tl_types::types::Document {
        id: value["documentId"].as_i64().unwrap_or(1),
        access_hash: 1,
        file_reference: vec![value["reference"].as_u64().unwrap_or(1) as u8],
        date: 1,
        mime_type: value["mime"].as_str().unwrap_or("application/pdf").into(),
        size: value["size"].as_i64().unwrap_or(100),
        thumbs: None,
        video_thumbs: None,
        dc_id: 1,
        attributes: vec![grammers_tl_types::types::DocumentAttributeFilename {
            file_name: value["name"].as_str().unwrap_or("Report.pdf").into(),
        }
        .into()],
    };
    let media = grammers_tl_types::types::MessageMediaDocument {
        nopremium: false,
        spoiler: false,
        video: false,
        round: false,
        voice: false,
        document: Some(document.into()),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    };
    RawInventoryRow(
        grammers_tl_types::types::Message {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id: value["id"].as_i64().unwrap_or(1) as i32,
            from_id: None,
            from_boosts_applied: None,
            peer_id: grammers_tl_types::types::PeerUser { user_id: 101 }.into(),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            reply_to: None,
            date: value["date"].as_i64().unwrap_or(1) as i32,
            message: value["caption"].as_str().unwrap_or("").to_string(),
            media: Some(media.into()),
            reply_markup: None,
            entities: None,
            views: Some(value["views"].as_i64().unwrap_or(0) as i32),
            forwards: Some(value["forwards"].as_i64().unwrap_or(0) as i32),
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
        }
        .into(),
    )
}
#[derive(Clone)]
struct RawInventorySource(PathBuf);
impl crate::file_inventory::Source<RawInventoryRow> for RawInventorySource {
    fn history(
        &self,
        after: i32,
    ) -> futures::future::BoxFuture<'_, Result<(i32, Vec<RawInventoryRow>), String>> {
        Box::pin(async move {
            let value: Value =
                serde_json::from_slice(&tokio::fs::read(&self.0).await.map_err(error)?)
                    .map_err(error)?;
            Ok((
                value["highwater"].as_i64().unwrap_or(1) as i32,
                value["rows"]
                    .as_array()
                    .ok_or("Missing raw rows")?
                    .iter()
                    .map(raw_inventory_row)
                    .filter(|row| crate::file_inventory::Row::id(row) > after)
                    .collect(),
            ))
        })
    }
    fn lookup<'a>(
        &'a self,
        ids: &'a [i32],
    ) -> futures::future::BoxFuture<'a, Result<Vec<Option<RawInventoryRow>>, String>> {
        Box::pin(async move {
            let value: Value =
                serde_json::from_slice(&tokio::fs::read(&self.0).await.map_err(error)?)
                    .map_err(error)?;
            let rows = value["rows"].as_array().ok_or("Missing raw rows")?;
            Ok(ids
                .iter()
                .map(|id| {
                    rows.iter()
                        .find(|row| row["id"].as_i64() == Some(i64::from(*id)))
                        .map(raw_inventory_row)
                })
                .collect())
        })
    }
}

#[derive(Clone)]
struct InventorySource {
    path: PathBuf,
    history: Arc<AtomicU64>,
    calls: Arc<AtomicU64>,
    lookups: Arc<AtomicU64>,
    lookup_times: Arc<std::sync::Mutex<Vec<std::time::Instant>>>,
    cached: Arc<std::sync::Mutex<Option<Arc<InventoryRemote>>>>,
    started: Arc<tokio::sync::Notify>,
}

struct InventoryRemote {
    highwater: i32,
    rows: std::collections::BTreeMap<i32, InventoryRow>,
    history_error: bool,
    lookup_error: bool,
    race: Option<Value>,
    delay_ms: u64,
    history_gate: bool,
}

impl InventorySource {
    async fn data(&self) -> Result<Arc<InventoryRemote>, String> {
        let cached = self.cached.lock().map_err(error)?.clone();
        if let Some(data) = cached {
            return Ok(data);
        }
        let data: Value =
            serde_json::from_slice(&tokio::fs::read(&self.path).await.map_err(error)?)
                .map_err(error)?;
        let rows: Vec<InventoryRow> =
            serde_json::from_value(data["rows"].clone()).map_err(error)?;
        let data = Arc::new(InventoryRemote {
            highwater: data["highwater"].as_i64().unwrap_or(0) as i32,
            rows: rows.into_iter().map(|row| (row.id, row)).collect(),
            history_error: data["historyError"] == true,
            lookup_error: data["lookupError"] == true,
            race: data.get("bootstrapRace").cloned(),
            delay_ms: data["historyDelayMs"].as_u64().unwrap_or(0),
            history_gate: data["historyGate"] == true,
        });
        *self.cached.lock().map_err(error)? = Some(data.clone());
        Ok(data)
    }
}

impl crate::file_inventory::Source<InventoryRow> for InventorySource {
    fn history(
        &self,
        after: i32,
    ) -> futures::future::BoxFuture<'_, Result<(i32, Vec<InventoryRow>), String>> {
        Box::pin(async move {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let data = self.data().await?;
            if data.history_error {
                return Err("history fixture unavailable".into());
            }
            if after == 0 {
                self.history
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            self.started.notify_one();
            if data.history_gate {
                let release = self.path.with_extension("release");
                let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
                while !release.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("Inventory fixture gate deadline".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            if data.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(data.delay_ms)).await;
            }
            if after == 0 {
                if let Some(race) = &data.race {
                    tokio::fs::write(&self.path, serde_json::to_vec(race).map_err(error)?)
                        .await
                        .map_err(error)?;
                    self.cached.lock().map_err(error)?.take();
                }
            }
            Ok((
                data.highwater.max(after),
                data.rows
                    .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
                    .map(|(_, row)| row.clone())
                    .collect(),
            ))
        })
    }
    fn lookup<'a>(
        &'a self,
        ids: &'a [i32],
    ) -> futures::future::BoxFuture<'a, Result<Vec<Option<InventoryRow>>, String>> {
        Box::pin(async move {
            if ids.len() > 100 {
                return Err("oversized verification batch".into());
            }
            self.lookup_times
                .lock()
                .map_err(error)?
                .push(std::time::Instant::now());
            self.lookups
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let data = self.data().await?;
            if data.lookup_error {
                return Err("verification fixture unavailable".into());
            }
            Ok(ids.iter().map(|id| data.rows.get(id).cloned()).collect())
        })
    }
}

struct StoreSearchSource {
    folders: Vec<i64>,
    credential: Option<crate::crypto::state::UnlockSessionId>,
    names: std::collections::HashMap<String, String>,
}

impl crate::local_search::Source for StoreSearchSource {
    fn snapshot<'a>(
        &'a self,
        account: &'a AccountGuard,
        folder: Option<&'a str>,
    ) -> futures::future::BoxFuture<'a, Result<crate::local_search::Snapshot, String>> {
        Box::pin(async move {
            let owner = account.clone();
            let folders = self.folders.clone();
            let folder = folder.map(str::to_string);
            let credential = self.credential;
            let names = self.names.clone();
            tokio::task::spawn_blocking(move || {
                owner.validate()?;
                let (mut rows, _) = Store::open(&owner.root, owner.owner)?
                    .search_rows(&folders, folder.as_deref())?;
                for row in &mut rows {
                    if let Some(name) = names.get(&row.key) {
                        row.file.name = name.clone();
                        row.file.encryption_state = "encrypted_unlocked".into();
                    }
                }
                Ok(crate::local_search::Snapshot {
                    rows,
                    folders: folders.clone(),
                    credential,
                    complete: false,
                    offline: true,
                    inventory: folders
                        .iter()
                        .copied()
                        .map(Some)
                        .chain(std::iter::once(None))
                        .map(|folder| {
                            crate::local_search::InventoryStamp::capture(
                                &crate::local_search::inventory_generation(&owner, folder),
                            )
                        })
                        .collect(),
                })
            })
            .await
            .map_err(error)?
        })
    }
}

struct InventorySearchSource {
    folders: Vec<i64>,
    cache: Arc<crate::file_inventory::InventoryCache<InventoryRow>>,
    source: InventorySource,
}

impl crate::local_search::Source for InventorySearchSource {
    fn snapshot<'a>(
        &'a self,
        account: &'a AccountGuard,
        folder: Option<&'a str>,
    ) -> futures::future::BoxFuture<'a, Result<crate::local_search::Snapshot, String>> {
        Box::pin(async move {
            let mut rows = Vec::new();
            let mut inventory = vec![crate::local_search::InventoryStamp::capture(
                &crate::local_search::inventory_generation(account, Some(i64::MIN)),
            )];
            let mut complete = true;
            let mut text_bytes = 0usize;
            let store = Store::open(&account.root, account.owner)?;
            for id in &self.folders {
                if rows.len() >= 100_000 {
                    complete = false;
                    break;
                }
                if folder.is_some_and(|value| value != id.to_string()) {
                    continue;
                }
                let listing = match self
                    .cache
                    .read_with_ticket(account, Some(*id), &self.source, false, false)
                    .await
                {
                    Ok(listing) => listing,
                    Err(error) if error.starts_with("INVENTORY_BUSY:") => {
                        complete = false;
                        break;
                    }
                    Err(error) => return Err(error),
                };
                if !listing.cached {
                    complete = false;
                    break;
                }
                complete &= listing.complete;
                let mut candidates = Vec::new();
                for remote in listing.rows.iter() {
                    if rows.len() + candidates.len() >= 100_000 {
                        complete = false;
                        break;
                    }
                    let key = crate::workspace::store::file_key(Some(*id), i64::from(remote.id));
                    let overlays = store.search_overlays(std::slice::from_ref(&key))?;
                    let overlay = overlays.get(&key).ok_or("Missing overlay")?;
                    if overlay.hidden {
                        continue;
                    }
                    candidates.push(crate::workspace::store::WorkspaceFile {
                        key,
                        folder_name: id.to_string(),
                        tags: overlay.tags.clone(),
                        collection_ids: overlay.collections.clone(),
                        file: crate::models::FileMetadata {
                            is_multipart: false,
                            part_count: None,
                            split_media: None,
                            document_id: None,
                            id: i64::from(remote.id),
                            folder_id: Some(*id),
                            name: remote.name.clone(),
                            size: 1000,
                            mime_type: Some("application/pdf".into()),
                            file_ext: Some("pdf".into()),
                            created_at: crate::app_time::now_rfc3339(),
                            icon_type: "file".into(),
                            encryption_state: "plain".into(),
                            is_favorite: overlay.favorite,
                            is_pinned: overlay.pinned,
                        },
                    });
                }
                complete &= crate::commands::search::append_search_folder(
                    &mut rows,
                    candidates,
                    &store,
                    &mut text_bytes,
                )?;
                listing.ticket.validate(account)?;
                inventory.push(listing.generation);
            }
            Ok(crate::local_search::Snapshot {
                rows,
                folders: self.folders.clone(),
                credential: None,
                complete,
                offline: false,
                inventory,
            })
        })
    }
}

struct ReaderPartial(PathBuf);
impl Drop for ReaderPartial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct FixtureNotificationHost {
    summary: crate::desktop_tray::TraySummaryState,
    tray_sink: std::sync::Mutex<()>,
    language: crate::native_localization::NativeLanguageState,
    root: PathBuf,
    deliveries: std::sync::Mutex<Vec<Value>>,
    trace_enabled: bool,
    trace_sequence: std::sync::Mutex<u64>,
    flush_sequence: AtomicU64,
}

thread_local! {
    static NOTIFICATION_FLUSH_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl FixtureNotificationHost {
    fn trace(&self, event: &str, fields: Value) {
        if !self.trace_enabled {
            return;
        }
        let Ok(mut sequence) = self.trace_sequence.lock() else {
            return;
        };
        *sequence += 1;
        let record = json!({
            "sequence": *sequence,
            "processId": std::process::id(),
            "flushId": NOTIFICATION_FLUSH_ID.with(std::cell::Cell::get),
            "event": event,
            "state": fields,
        });
        let Ok(mut bytes) = serde_json::to_vec(&record) else {
            return;
        };
        bytes.push(b'\n');
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("notification-trace.jsonl"))
        {
            let _ = file.write_all(&bytes);
        }
    }
}

impl crate::desktop_notifications::NotificationHost for FixtureNotificationHost {
    fn language(&self) -> &'static str {
        self.language.get()
    }
    fn preferences(&self) -> crate::desktop_preferences::DesktopPreferences {
        std::fs::read(self.root.join("notification-preferences.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }
    fn visible_and_focused(&self) -> bool {
        self.root.join("notification-visible").exists()
    }
    fn update_tray(&self, summary: crate::desktop_tray::TransferSummary, revision: u64) {
        let held = summary.active == 1
            && summary.paused == 1
            && self.root.join("notification-tray-hold").exists();
        if held {
            let _ = std::fs::write(self.root.join("notification-tray-entered"), b"entered");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while self.root.join("notification-tray-hold").exists()
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        // This serial sink stands in for the desktop's GUI thread.
        let _sink = self.tray_sink.lock().unwrap();
        if self.summary.update(summary, revision) {
            let _ = crate::desktop_preferences::persist_json_atomically(
                &self.root.join("notification-tray.json"),
                &crate::desktop_tray::project(self.summary.snapshot(), self.language.get()),
            );
        }
        if held {
            let _ = std::fs::write(self.root.join("notification-tray-returned"), b"returned");
        }
    }
    fn deliver(&self, title: String, body: String) -> Result<(), String> {
        let mut delivered = self.deliveries.lock().map_err(error)?;
        delivered.push(json!({"title":title,"body":body}));
        self.trace("delivery_memory", json!({"count": delivered.len()}));
        let persisted = crate::desktop_preferences::persist_json_atomically(
            &self.root.join("notification-deliveries.json"),
            &*delivered,
        );
        self.trace(
            "delivery_persist",
            json!({"count": delivered.len(), "persistResult": if persisted.is_ok() { "ok" } else { "error" },
                "errorKind": persisted.as_ref().err().map(|_| "atomic_write")}),
        );
        persisted
    }
    fn before_receipt_write(&self, count: usize) {
        self.trace("before_receipt_write", json!({"count": count}));
        if count != 1 || !self.root.join("notification-receipt-hold").exists() {
            return;
        }
        let _ = std::fs::write(self.root.join("notification-receipt-entered"), b"entered");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.root.join("notification-receipt-hold").exists()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.trace(
            "receipt_gate_released",
            json!({"count": count, "gateExpired": self.root.join("notification-receipt-hold").exists()}),
        );
    }
    fn flush_observed(&self, stage: &str, count: usize) {
        self.trace(stage, json!({"count": count}));
    }
    fn flush_complete(&self) {
        self.trace("flush_complete", json!({}));
        let _ = std::fs::write(self.root.join("notification-flush-complete"), b"complete");
    }
    fn after_receipt_write(&self, count: usize) {
        self.trace("after_receipt_write", json!({"count": count}));
        if count == 2 {
            let _ = std::fs::write(
                self.root.join("notification-receipt-second-written"),
                b"written",
            );
        }
    }
    fn pending_drained(&self, ids: &[&str]) {
        let flush_id = self
            .flush_sequence
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        NOTIFICATION_FLUSH_ID.with(|current| current.set(flush_id));
        self.trace("pending_drained", json!({"count": ids.len(), "ids": ids}));
        if self.trace_enabled && ids == ["newer"] {
            let _ = std::fs::write(
                self.root.join("notification-second-drained"),
                serde_json::to_vec(&json!({"flushId": flush_id, "count": ids.len(), "ids": ids}))
                    .unwrap_or_default(),
            );
        }
        if !self.root.join("notification-drain-hold").exists() {
            return;
        }
        let _ = std::fs::write(self.root.join("notification-drain-entered"), b"entered");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.root.join("notification-drain-hold").exists()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

struct FixtureNotifications {
    host: Arc<FixtureNotificationHost>,
    coordinator: Arc<crate::desktop_notifications::DesktopNotificationCoordinator>,
    store: crate::transfer_engine::TransferStore,
    jobs: HashMap<String, crate::transfer_engine::TransferJob>,
}

/// The controlled Telegram boundary records bytes it actually receives and the
/// actual production publication. It never fabricates a prepared thumbnail.
struct FixtureVideoUploadTransport {
    root: PathBuf,
    block_thumbnail: bool,
    block_main_upload: bool,
    fail_thumbnail: bool,
    fail_publish: bool,
    release: tokio::sync::Notify,
    thumbnail_requests: AtomicU64,
    preparation_completed: std::sync::atomic::AtomicBool,
    main_upload_requests: AtomicU64,
    send_attempts: AtomicU64,
    capture: std::sync::Mutex<Value>,
}
impl crate::desktop_video_upload::Transport for FixtureVideoUploadTransport {
    type Receipt = String;
    async fn upload_thumbnail(
        &self,
        mut reader: crate::desktop_video_upload::ThumbnailReader,
        len: usize,
    ) -> Result<grammers_client::types::media::Uploaded, String> {
        use tokio::io::AsyncReadExt;
        self.thumbnail_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.block_thumbnail {
            self.release.notified().await;
        }
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.map_err(error)?;
        if bytes.len() != len {
            return Err("Thumbnail transport received incomplete bytes".into());
        }
        std::fs::write(self.root.join("video-upload-thumbnail.jpg"), &bytes).map_err(error)?;
        if self.fail_thumbnail {
            return Err("Controlled Telegram thumbnail upload failure".into());
        }
        Ok(grammers_client::types::media::Uploaded::from_raw(
            grammers_tl_types::types::InputFile {
                id: 202,
                parts: 1,
                name: "video-upload-thumbnail.jpg".into(),
                md5_checksum: "controlled-telegram-thumbnail".into(),
            }
            .into(),
        ))
    }
    async fn publish(
        &self,
        payload: crate::desktop_video_upload::Publication,
    ) -> Result<Self::Receipt, String> {
        use grammers_tl_types::Serializable;
        self.send_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let raw: grammers_tl_types::enums::InputMedia = payload.media.into();
        let encoded = raw
            .to_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        *self.capture.lock().map_err(error)? =
            json!({"serializedTl":encoded,"caption":payload.caption});
        if self.fail_publish {
            return Err("Controlled Telegram publication failure".into());
        }
        Ok("controlled-telegram-message-303".into())
    }
}
struct FixtureVideoUploadJourney {
    transport: Arc<FixtureVideoUploadTransport>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<Value, String>>,
}

struct TransferRetryDriver {
    active: HashMap<String, TransferDirection>,
    limits: TransferLimits,
    store: TransferStore,
    jobs: HashMap<String, TransferJob>,
    pending: HashMap<String, TransferJob>,
    prompt_tokens: HashMap<String, u64>,
}

struct Driver {
    sync_app: Option<tauri::App>,
    transfer_retry: Option<TransferRetryDriver>,
    split_uploads: HashMap<String, media_split_lifecycle::Journey>,
    split_upload_history: HashMap<String, Value>,
    video_upload: Option<FixtureVideoUploadJourney>,
    notifications: Option<FixtureNotifications>,
    proxy_update_task: Option<tokio::task::JoinHandle<Result<(), String>>>,
    reader_tasks: Vec<tokio::task::JoinHandle<Result<u64, String>>>,
    network: Arc<crate::vpn_optimizer::NetworkConfig>,
    bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    bandwidth_hold: Option<crate::bandwidth::BandwidthReservation>,
    search_task: Option<tokio::task::JoinHandle<Result<crate::local_search::Reply, String>>>,
    search_index: Option<crate::local_search::Index>,
    native_preview: Option<crate::workspace::device_cache::Reservation>,
    legacy_pin_task: Option<tokio::task::JoinHandle<Result<(), String>>>,
    asset_downloads: Arc<AtomicU64>,
    asset_task: Option<tokio::task::JoinHandle<Result<String, String>>>,
    inventory_task: Option<tokio::task::JoinHandle<Result<Vec<InventoryRow>, String>>>,
    publication_task:
        Option<tokio::task::JoinHandle<Result<Vec<crate::models::FileMetadata>, String>>>,
    publication_continue: Option<tokio::sync::oneshot::Sender<()>>,
    inventories: Arc<crate::file_inventory::InventoryCache<InventoryRow>>,
    raw_inventory: crate::file_inventory::InventoryCache<RawInventoryRow>,
    inventory_history: Arc<AtomicU64>,
    inventory_calls: Arc<AtomicU64>,
    inventory_lookups: Arc<AtomicU64>,
    inventory_lookup_times: Arc<std::sync::Mutex<Vec<std::time::Instant>>>,
    root: PathBuf,
    crypto: CryptoState,
    vault_tasks: HashMap<String, tokio::task::JoinHandle<Result<Value, String>>>,
    guard: Option<AccountGuard>,
    /// The cycle planned by `sync_cycle`, kept for the following `sync_record`.
    planned_sync: Option<(i64, sync_engine::PreparedReconciliation)>,
    archive_resources: tauri::ResourceTable,
    archive_batch: Option<u32>,
    pending_archive: Option<(u32, crate::commands::archive::ArchiveBatch)>,
    archive_task:
        Option<tokio::task::JoinHandle<Result<crate::commands::archive::ArchiveStaging, String>>>,
    archive_continue: Option<tokio::sync::oneshot::Sender<()>>,
    store_task: Option<tokio::task::JoinHandle<Result<(), String>>>,
    store_continue: Option<std::sync::mpsc::Sender<()>>,
    scan_peers: Arc<RwLock<HashMap<i64, String>>>,
    scan_task: Option<tokio::task::JoinHandle<Result<usize, String>>>,
    scan_continue: Option<tokio::sync::oneshot::Sender<()>>,
    servers: Vec<(
        actix_web::dev::ServerHandle,
        tokio::task::JoinHandle<std::io::Result<()>>,
    )>,
    retained_sessions: Vec<Arc<TelegramState>>,
    webdav_filesystems: Vec<crate::webdav::TelegramDavFs>,
}

impl Driver {
    fn profile_root(&mut self, request: &Value) -> Result<PathBuf, String> {
        if request["integrationProfile"] != true {
            return Ok(self.root.clone());
        }
        if !self.root.join(".integration-home").is_file() {
            return Err("Expected an integration profile".into());
        }
        let data = self.sync_app()?.path().app_data_dir().map_err(error)?;
        if !data.starts_with(&self.root) {
            return Err("Profile must resolve inside fixture".into());
        }
        Ok(data)
    }

    fn sync_app(&mut self) -> Result<&tauri::App, String> {
        if self.sync_app.is_none() {
            let mut context = crate::application_context();
            if self.root.join(".integration-home").is_file() {
                // Recovery journeys opt in to the same isolated profile after
                // restarting the child. Other fixtures keep unique identities.
                let id = match std::fs::read_to_string(self.root.join(".fixture-profile-id")) {
                    Ok(id) => uuid::Uuid::parse_str(&id).map_err(error)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => uuid::Uuid::new_v4(),
                    Err(e) => return Err(error(e)),
                };
                context.config_mut().identifier = format!("org.telegramdrive.fixture.{id}");
            }
            context.config_mut().app.windows.clear();
            context.config_mut().app.tray_icon = None;
            let app = tauri::Builder::default()
                .enable_macos_default_menu(false)
                .plugin(tauri_plugin_store::Builder::default().build())
                .build(context)
                .map_err(error)?;
            let db = if self.root.join(".profiles-fixture").is_file() {
                profiles::boot(self, &app)?
            } else {
                crate::db::init_db_at(&self.root)?
            };
            app.manage(disconnected().as_ref().clone());
            app.manage(db.clone());
            app.manage(self.crypto.clone());
            app.manage(Arc::new(NativeSyncFixture::new(self.root.clone())));
            app.manage(SyncEngine::new(db, app.handle().clone()));
            NativeSyncFixture::install_listener(app.handle());
            self.sync_app = Some(app);
        }
        Ok(self.sync_app.as_ref().unwrap())
    }

    fn transfer_retry(&mut self) -> Result<&mut TransferRetryDriver, String> {
        if self.transfer_retry.is_none() {
            let (store, jobs) = TransferStore::open(&self.root.join("transfers.db"))?;
            self.transfer_retry = Some(TransferRetryDriver {
                limits: TransferLimits::load(&self.root),
                active: HashMap::new(),
                store,
                jobs: jobs.into_iter().map(|job| (job.id.clone(), job)).collect(),
                pending: HashMap::new(),
                prompt_tokens: HashMap::new(),
            });
        }
        Ok(self.transfer_retry.as_mut().unwrap())
    }

    async fn dispatch(&mut self, request: Value) -> Result<Value, String> {
        let command = text(&request, "command")?.to_owned();
        #[cfg(windows)]
        if command == "windows_update" {
            return crate::windows_update::fixture(&self.root, &request).await;
        }
        if command == "split_upload_start" {
            return on_heap(|| self.split_upload_start(request)).await;
        }
        if command == "split_upload_status" {
            return on_heap(|| self.split_upload_status(request)).await;
        }
        if command == "split_upload_finish" {
            return on_heap(|| self.split_upload_finish(request)).await;
        }
        if command == "split_upload_cancel" {
            return on_heap(|| self.split_upload_cancel(request)).await;
        }
        if command == "split_lifecycle" {
            return on_heap(|| self.split_lifecycle(request)).await;
        }
        if command == "media_split_temp_fixture" {
            return on_heap(|| self.media_split_temp_fixture(request)).await;
        }
        if command == "offline_export_pack_fixture" {
            return crate::file_export::fixture::pack(&self.root, &request);
        }
        if command == "offline_export_selection" {
            return on_heap(|| crate::file_export::fixture::run(&self.root, &request)).await;
        }
        if command == "offline_resume_source" {
            return offline_resume::run(&self.root, &request).await;
        }
        if command == "offline_open_item" {
            return serde_json::to_value(crate::file_export::open_item(
                &child(&self.root, text(&request, "source")?)?,
                text(&request, "file")?,
            )?)
            .map_err(error);
        }
        if command == "offline_verify_manifest" {
            return serde_json::to_value(crate::file_export::verify_manifest(&child(
                &self.root,
                text(&request, "source")?,
            )?)?)
            .map_err(error);
        }
        if command == "offline_recover_file" {
            crate::file_export::recover_local(
                &child(&self.root, text(&request, "source")?)?,
                &child(&self.root, text(&request, "destination")?)?,
                request["bundle"]
                    .as_str()
                    .map(|name| child(&self.root, name))
                    .transpose()?
                    .as_deref(),
                text(&request, "passphrase")?.as_bytes(),
            )?;
            return Ok(json!(true));
        }
        if command.starts_with("organization_") {
            return organization::dispatch(&self.root, &request).await;
        }
        if command == "login_restore_probe" {
            let app = self.sync_app()?.handle().clone();
            let runtime = tokio::runtime::Handle::current();
            let thread = std::thread::Builder::new()
                .name("login-ipc-probe".into())
                .stack_size(512 * 1024)
                .spawn(move || {
                    let _entered = runtime.enter();
                    let task = tauri::async_runtime::spawn(async move {
                        crate::commands::auth::cmd_check_connection(app.clone(), app.state()).await
                    });
                    runtime.block_on(task).map_err(error)?
                })
                .map_err(error)?;
            return thread
                .join()
                .map_err(|_| "Login probe panicked".to_string())?
                .map(|ready| json!(ready));
        }
        if command == "proxy_health_fixture" {
            self.network.start_http_bridge()?;
            let proxy = self.network.active_proxy().ok_or("Missing fixture proxy")?;
            if !matches!(proxy.host.as_str(), "localhost" | "127.0.0.1" | "::1") {
                return Err("Nonlocal proxy fixture".into());
            }
            let config = self.network.clone();
            let app = self.sync_app()?.handle().clone();
            app.manage(config);
            let available = crate::commands::network::cmd_is_network_available(app.state()).await?;
            let latency = crate::commands::network::cmd_check_latency(app.state()).await?;
            return Ok(json!({"available":available,"latency":latency}));
        }
        if command == "split_remote_start" {
            let app = self.sync_app()?.handle().clone();
            if app
                .try_state::<Arc<crate::bandwidth::BandwidthManager>>()
                .is_none()
            {
                app.manage(self.bandwidth.clone());
            }
            if app
                .try_state::<Arc<crate::vpn_optimizer::NetworkConfig>>()
                .is_none()
            {
                app.manage(self.network.clone());
            }
            return split_remote::start(&self.root, &app, &request).await;
        }
        if command == "split_upload" {
            let app = self.sync_app()?.handle().clone();
            if request["productionEntry"] == true {
                return split_remote::upload_entry(&self.root, &app, &request).await;
            }
            let account = AccountGuard::open(&self.root, Some("101"))?;
            let source = child(&self.root, text(&request, "source")?)?;
            let upload = crate::commands::fs::LocalUpload {
                path: source.to_string_lossy().into(),
                transfer_id: Some("synthetic-split-upload".into()),
                sync_path: None,
                options: crate::commands::fs::UploadOptions {
                    folder_id: Some(9),
                    dedup_mode: None,
                    protection_mode: Some("standard".into()),
                    prompt_token: None,
                    protect_metadata: Some(false),
                    video_upload_mode: Some("file".into()),
                    video_filename_caption: request["filenameCaption"].as_bool(),
                },
            };
            return crate::media_split::upload(&upload, &app, &account)
                .await
                .map(|id| json!(id));
        }
        if command == "split_remote_change_metadata" {
            split_remote::change_metadata(&request)?;
            let account = AccountGuard::open(&self.root, Some("101"))?;
            let id = request["id"]
                .as_i64()
                .and_then(|id| i32::try_from(id).ok())
                .ok_or("Missing message id")?;
            crate::file_inventory::changed(&account, Some(9), &[id])?;
            return Ok(json!(true));
        }
        if command == "split_remote_rename" {
            let app = self.sync_app()?.handle().clone();
            let account = AccountGuard::open(&self.root, Some("101"))?;
            return crate::workspace::with_operation_account(
                &account,
                crate::commands::cmd_rename_file(
                    request["id"]
                        .as_i64()
                        .and_then(|id| i32::try_from(id).ok())
                        .ok_or("Missing message id")?,
                    Some(9),
                    text(&request, "name")?.into(),
                    app.state(),
                    Some(false),
                    app.clone(),
                    Some("101".into()),
                ),
            )
            .await
            .map(|done| json!(done));
        }
        if command == "split_remote_report" {
            return split_remote::report();
        }
        if command == "split_remote_external_delete" {
            let ids = request["ids"]
                .as_array()
                .ok_or("Missing synthetic message IDs")?
                .iter()
                .map(|value| {
                    value
                        .as_i64()
                        .and_then(|id| i32::try_from(id).ok())
                        .ok_or("Invalid synthetic message ID")
                })
                .collect::<Result<Vec<_>, _>>()?;
            split_remote::delete(&ids).ok_or("Synthetic Telegram peer is unavailable")??;
            let account = AccountGuard::open(&self.root, Some("101"))?;
            crate::file_inventory::changed(&account, Some(9), &ids)?;
            return Ok(json!(true));
        }
        if command == "start_media_hls_fixture" {
            return on_heap(|| self.start_media_hls_fixture(request)).await;
        }
        if command == "start_media_identity_fixture" {
            return on_heap(|| self.start_media_identity_fixture(request)).await;
        }
        if command == "start_media_direct_fixture" {
            return on_heap(|| self.start_media_direct_fixture(request)).await;
        }
        if command == "external_player_split_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            let program = request["program"].as_str().unwrap_or("mpv");
            if !["mpv", "vlc", "potplayermini64"].contains(&program) {
                return Err("Unknown fixture player".into());
            }
            let player_name = if cfg!(windows) {
                format!("{program}.exe")
            } else {
                program.to_string()
            };
            let executable = child(&self.root, &player_name)?;
            let app = self.sync_app()?.handle().clone();
            let position = request["positionSecs"].as_f64().unwrap_or(0.0);
            let stream_mode = request["mode"].as_str().map(str::to_string);
            let request_id = request["requestId"].as_str().map(str::to_string);
            let part_count = request["partCount"].as_u64().unwrap_or(3).clamp(2, 64) as i32;
            let first_message = request["messageStart"].as_i64().unwrap_or(70) as i32;
            let messages: Vec<i32> = (first_message..first_message + part_count).collect();
            let durations = if request["noDurations"] == true {
                None
            } else {
                Some(vec![8.0; messages.len()])
            };
            let current_part = request["currentPart"].as_u64().map(|value| value as usize);
            let part_position = request["partPositionSecs"].as_f64();
            let _ = std::fs::remove_file(self.root.join("media-player-target"));
            return crate::workspace::with_operation_account(&account, async {
                crate::media_external::cmd_media_external_open(
                    app,
                    account.owner.to_string(),
                    Some(9),
                    messages,
                    Some(executable.to_string_lossy().into_owned()),
                    None,
                    Some("online".into()),
                    Some(position),
                    request_id,
                    stream_mode,
                    durations,
                    current_part,
                    part_position,
                )
                .await
                .map_err(|error| serde_json::to_string(&error).unwrap_or_default())
                .map(|outcome| serde_json::to_value(outcome).unwrap_or(json!(true)))
            })
            .await;
        }
        if command == "external_player_split_begin_fixture" {
            let id = text(&request, "id")?.to_string();
            if self.vault_tasks.contains_key(&id) {
                return Err("Duplicate external preparation".into());
            }
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            let program = request["program"].as_str().unwrap_or("mpv");
            if !["mpv", "vlc", "potplayermini64"].contains(&program) {
                return Err("Unknown fixture player".into());
            }
            let player_name = if cfg!(windows) {
                format!("{program}.exe")
            } else {
                program.to_string()
            };
            let executable = child(&self.root, &player_name)?;
            let app = self.sync_app()?.handle().clone();
            let position = request["positionSecs"].as_f64().unwrap_or(0.0);
            let stream_mode = request["mode"].as_str().map(str::to_string);
            let request_id = request["requestId"].as_str().map(str::to_string);
            let part_count = request["partCount"].as_u64().unwrap_or(3).clamp(2, 64) as i32;
            let first_message = request["messageStart"].as_i64().unwrap_or(70) as i32;
            let messages: Vec<i32> = (first_message..first_message + part_count).collect();
            let durations = if request["noDurations"] == true {
                None
            } else {
                Some(vec![8.0; messages.len()])
            };
            let current_part = request["currentPart"].as_u64().map(|value| value as usize);
            let part_position = request["partPositionSecs"].as_f64();
            let _ = std::fs::remove_file(self.root.join("media-player-target"));
            let job = async move {
                crate::workspace::with_operation_account(&account, async {
                    crate::media_external::cmd_media_external_open(
                        app,
                        account.owner.to_string(),
                        Some(9),
                        messages,
                        Some(executable.to_string_lossy().into_owned()),
                        None,
                        Some("online".into()),
                        Some(position),
                        request_id,
                        stream_mode,
                        durations,
                        current_part,
                        part_position,
                    )
                    .await
                    .map_err(|error| serde_json::to_string(&error).unwrap_or_default())
                    .map(|outcome| serde_json::to_value(outcome).unwrap_or(json!(true)))
                })
                .await
            };
            self.vault_tasks.insert(id, tokio::spawn(job));
            return Ok(json!(true));
        }
        if command == "external_player_task_finish" {
            let task = self
                .vault_tasks
                .remove(text(&request, "id")?)
                .ok_or("Unknown external preparation")?;
            return task.await.map_err(error)?;
        }
        if command == "release_media_direct_fixture" {
            return Ok(json!(crate::native_e2e::media_hls::release_direct_reads()));
        }
        if command == "replace_direct_document_fixture" {
            crate::native_e2e::media_hls::replace_direct_documents()?;
            return Ok(json!(true));
        }
        if command == "fail_direct_resolution_fixture" {
            crate::native_e2e::media_hls::fail_direct_resolution(request["fail"] == true)?;
            return Ok(json!(true));
        }
        if command == "expire_direct_resolution_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            crate::commands::video_metadata::expire_plain_sources(&account, Some(9));
            return Ok(json!(true));
        }
        if command == "invalidate_direct_connection_fixture" {
            self.sync_app()?
                .state::<crate::TelegramState>()
                .sync_readiness
                .invalidate();
            return Ok(json!(true));
        }
        if command == "media_virtual_report" {
            return Ok(crate::media_virtual::cache_report());
        }
        if command == "media_virtual_clear_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            crate::media_virtual::clear_account(&account, request["fileKey"].as_str()).await?;
            return Ok(json!(true));
        }
        if command == "media_virtual_timeout_fixture" {
            crate::media_virtual::set_test_build_timeout_ms(request["ms"].as_u64());
            return Ok(json!(true));
        }
        if command == "replace_media_identity_fixture" {
            return self.replace_media_identity();
        }
        if command == "media_hls_close_fixture" {
            crate::media_hls::close_wait(text(&request, "sessionId")?).await;
            return Ok(json!(true));
        }
        if command == "media_hls_open_finish" {
            let task = self
                .vault_tasks
                .remove(text(&request, "id")?)
                .ok_or("Unknown pending HLS")?;
            return task.await.map_err(error)?;
        }
        if command == "media_hls_clear_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            crate::media_hls::clear_account(&account, request["fileKey"].as_str()).await?;
            return Ok(json!(true));
        }
        if command == "external_player_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            let program = request["program"].as_str().unwrap_or("mpv");
            if !["mpv", "vlc", "potplayermini64"].contains(&program) {
                return Err("Unknown fixture player".into());
            }
            let player_name = if cfg!(windows) {
                format!("{program}.exe")
            } else {
                program.to_string()
            };
            let executable = child(&self.root, &player_name)?;
            let app = self.sync_app()?.handle().clone();
            let mode = request["mode"].as_str().map(str::to_string);
            let position = request["positionSecs"].as_f64();
            let request_id = request["requestId"].as_str().map(str::to_string);
            let stream_mode = request["streamMode"].as_str().map(str::to_string);
            if request["cancelBeforeOpen"].as_bool().unwrap_or(false) {
                let cancel_id = request["cancelRequestId"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| request_id.clone())
                    .ok_or("Missing cancellation fixture id")?;
                let cancel_owner = request["cancelOwner"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| account.owner.to_string());
                crate::workspace::with_operation_account(&account, async {
                    crate::media_external::cmd_media_external_cancel(
                        app.clone(),
                        cancel_owner,
                        cancel_id,
                    )
                    .map_err(|error| serde_json::to_string(&error).unwrap_or_default())
                })
                .await?;
            }
            let local_path = request["localPath"]
                .as_str()
                .map(|path| produced_fixture_path(&self.root, path))
                .transpose()?
                .map(|path| path.to_string_lossy().into_owned());
            let hold = request["hold"].as_bool().unwrap_or(false);
            let id = hold
                .then(|| text(&request, "id").map(str::to_owned))
                .transpose()?;
            let started = if let Some(id) = &id {
                if self.vault_tasks.contains_key(id) {
                    return Err("Duplicate external preparation".into());
                }
                let started = child(&self.root, &format!("external-{id}.started"))?;
                let release = child(&self.root, &format!("external-{id}.release"))?;
                crate::media_external::test_hold_dispatch(started.clone(), release);
                Some(started)
            } else {
                None
            };
            let job = async move {
                crate::workspace::with_operation_account(&account, async {
                    crate::media_external::cmd_media_external_open(
                        app,
                        account.owner.to_string(),
                        Some(9),
                        vec![70, 71],
                        Some(executable.to_string_lossy().into()),
                        local_path,
                        mode,
                        position,
                        request_id,
                        stream_mode,
                        None,
                        None,
                        None,
                    )
                    .await
                    .map_err(|error| serde_json::to_string(&error).unwrap_or_default())
                })
                .await
                .map(|outcome| serde_json::to_value(outcome).unwrap_or(json!(true)))
            };
            if let (Some(id), Some(started)) = (id, started) {
                self.vault_tasks.insert(id, tokio::spawn(job));
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while !started.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("External preparation did not start".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                return Ok(json!(true));
            }
            return job.await;
        }
        if command == "external_player_cancel_fixture" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            let app = self.sync_app()?.handle().clone();
            return crate::workspace::with_operation_account(&account, async {
                crate::media_external::cmd_media_external_cancel(
                    app,
                    account.owner.to_string(),
                    text(&request, "requestId")?.to_string(),
                )
                .map_err(|error| serde_json::to_string(&error).unwrap_or_default())
                .map(|()| json!(true))
            })
            .await;
        }
        if command == "external_player_fixture_invalidate" {
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            crate::external_files::invalidate_account(&account.root, account.owner)?;
            return Ok(json!(true));
        }
        if command == "split_remote_list" {
            let app = self.sync_app()?.handle().clone();
            let account = AccountGuard::open(&self.root, Some("101"))?;
            return crate::workspace::with_operation_account(
                &account,
                crate::commands::cmd_get_files(
                    Some(9),
                    Some(uuid::Uuid::new_v4().to_string()),
                    Some(true),
                    Some("101".into()),
                    app.clone(),
                    app.state(),
                    app.state(),
                ),
            )
            .await
            .and_then(|reply| serde_json::to_value(reply).map_err(error));
        }
        if command == "split_remote_merge" {
            let app = self.sync_app()?.handle().clone();
            let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
            return crate::workspace::with_operation_account(
                &account,
                crate::commands::cmd_merge_legacy_split_video(
                    199,
                    Some(9),
                    app.state(),
                    app.clone(),
                    Some(account.owner.to_string()),
                    None,
                    request["remove"].as_bool(),
                ),
            )
            .await
            .map(|id| json!(id));
        }
        if command == "media_split_fixture" {
            let source = child(&self.root, text(&request, "source")?)?;
            let ffmpeg = std::path::PathBuf::from(text(&request, "ffmpeg")?);
            let limit = request["limit"].as_u64().unwrap_or(1_900_000_000);
            let account = AccountGuard::open(&self.root, Some("101"))?;
            let (cancel, mut receiver) = tokio::sync::oneshot::channel();
            let _cancel = if request["cancel"] == true {
                let _ = cancel.send(());
                None
            } else {
                Some(cancel)
            };
            let parts =
                crate::media_split::prepare(&ffmpeg, &source, limit, &mut receiver, &account)
                    .await?;
            let mut paths = Vec::new();
            for part in &parts.paths {
                let destination = self
                    .root
                    .join(part.file_name().ok_or("Invalid split name")?);
                std::fs::copy(part, &destination).map_err(error)?;
                paths.push(destination);
            }
            return Ok(json!({"paths":paths}));
        }
        if command == "media_merge_fixture" {
            let sources = request["sources"]
                .as_array()
                .ok_or("Missing sources")?
                .iter()
                .map(|value| child(&self.root, value.as_str().ok_or("Invalid source")?))
                .collect::<Result<Vec<_>, String>>()?;
            let target = child(&self.root, text(&request, "destination")?)?;
            let ffmpeg = std::path::PathBuf::from(text(&request, "ffmpeg")?);
            let account = AccountGuard::open(&self.root, Some("101"))?;
            let (_sender, mut receiver) = tokio::sync::oneshot::channel();
            crate::media_split::merge_parts_with_ffmpeg(
                &ffmpeg,
                &sources,
                &target,
                "mp4",
                &mut receiver,
                &account,
            )
            .await?;
            return Ok(json!({"path":target}));
        }
        if command.starts_with("tag_values_") {
            let app = self.sync_app()?.handle().clone();
            return file_tags::dispatch(&self.root, &app, &request).await;
        }
        if matches!(command.as_str(), "tag_edit" | "tag_refresh") {
            let app = self.sync_app()?.handle().clone();
            let root = self.root.clone();
            if app.try_state::<crate::file_tags::FixtureTags>().is_none() {
                app.manage(crate::file_tags::FixtureTags { root: root.clone() });
            }
            let account = AccountGuard::open(&root, request["owner"].as_str())?;
            if command == "tag_refresh" {
                crate::file_tags::refresh(&app, &account, &[text(&request, "key")?.into()]).await?;
                return Ok(json!(true));
            }
            let edit = serde_json::from_value(request["edit"].clone()).map_err(error)?;
            return serde_json::to_value(crate::file_tags::edit(&app, &account, edit).await?)
                .map_err(error);
        }
        if command == "settings_backup_restore" {
            use crate::commands::settings_sync::{
                cmd_download_settings_sync, NativeSettingsBackup,
            };
            use tauri_plugin_store::StoreExt;
            let root = self.root.clone();
            let source = child(&root, text(&request, "source")?)?;
            let app = self.sync_app()?.handle().clone();
            if let Some(transport) = app.try_state::<NativeSettingsBackup>() {
                *transport.message.lock().map_err(error)? = source;
            } else {
                app.manage(NativeSettingsBackup {
                    root: root.clone(),
                    message: std::sync::Mutex::new(source),
                });
            }
            let restored = cmd_download_settings_sync(
                app.clone(),
                app.state(),
                text(&request, "passphrase")?.into(),
            )
            .await?;
            let store = app.store(root.join("settings.json")).map_err(error)?;
            let mut settings = store.get("settings").unwrap_or_else(|| json!({}));
            let values = settings.as_object_mut().ok_or("Invalid stored settings")?;
            values.extend(
                restored
                    .settings
                    .as_object()
                    .ok_or("Invalid restored settings")?
                    .clone(),
            );
            store.set("settings", settings.clone());
            store.save().map_err(error)?;
            return Ok(settings);
        }
        match command.as_str() {
            "fixture_settings_store" => {
                use tauri_plugin_store::StoreExt;
                let path = self.root.join("settings.json");
                let app = self.sync_app()?.handle();
                let operation = text(&request, "operation")?;
                if operation == "registered" {
                    return Ok(json!(app.get_store(&path).is_some()));
                }
                let store = app
                    .store_builder(&path)
                    .disable_auto_save()
                    .build()
                    .map_err(error)?;
                match operation {
                    "get" => Ok(store.get(text(&request, "key")?).unwrap_or(Value::Null)),
                    "set" => {
                        store.set(text(&request, "key")?, request["value"].clone());
                        Ok(Value::Null)
                    }
                    "reload" => Ok(crate::commands::settings::reload_missing_settings_at(
                        app, &path,
                    )?
                    .unwrap_or(Value::Null)),
                    _ => Err("Unknown settings fixture operation".into()),
                }
            }
            "sync_seed"
            | "sync_start"
            | "sync_status"
            | "sync_telegram"
            | "sync_ready_reply"
            | "sync_wake"
            | "sync_seed_cleanup"
            | "sync_pending_cleanup"
            | "sync_stop" => self.dispatch_sync_lifecycle(request).await,
            "notifications_start"
            | "notification_language"
            | "notification_tray"
            | "notification_transition"
            | "notification_replay"
            | "notification_deliveries" => self.dispatch_notifications(request).await,
            "multipart_fixture" => on_heap(|| self.multipart_fixture(request)).await,
            "encrypted_move_fixture" => on_heap(|| self.encrypted_move_fixture(request)).await,
            "remote_upload_fixture" => on_heap(|| self.remote_upload_fixture(request)).await,
            "flood_fixture" => on_heap(|| self.flood_fixture(request)).await,
            "profile_fixture" => on_heap(|| self.profile_fixture(request)).await,
            "workspace_suspend"
            | "workspace_resume"
            | "workspace_seed_files"
            | "workspace_page"
            | "workspace_marker"
            | "workspace_tx_start"
            | "workspace_tx_read"
            | "workspace_tx_finish"
            | "database_mode"
            | "database"
            | "qr_sign_in"
            | "password_challenge_start"
            | "password_challenge_submit"
            | "seed_account"
            | "account_validation_status"
            | "capture_account"
            | "validate_account"
            | "save_collection"
            | "workspace" => on_heap(|| self.dispatch_workspace(request)).await,
            "archive_document_reload"
            | "archive_resume_open"
            | "archive_batch_open"
            | "archive_batch_entry"
            | "archive_batch_close"
            | "archive_zip_fixture"
            | "archive_stage_start"
            | "archive_stage_cancel"
            | "archive_stage_finish"
            | "archive_delete_fixture"
            | "archive_stage_fixture" => self.dispatch_archives(request).await,
            "publication_start"
            | "publication_finish"
            | "listing_rename"
            | "inventory_upload_published"
            | "storage_insight_inventory"
            | "external_file_start"
            | "external_file_forget"
            | "external_file_identity_mode"
            | "external_file_old_registration"
            | "external_file_identity_status"
            | "external_file_status"
            | "external_file_open"
            | "proxy_transport_fixture"
            | "grammers_proxy_connect"
            | "inventory_refresh_overlap"
            | "inventory_detection_bound"
            | "inventory_audit_rounds"
            | "inventory_raw_list"
            | "inventory_list"
            | "inventory_parallel"
            | "inventory_waiter"
            | "inventory_touch"
            | "inventory_invalidate"
            | "inventory_watch_start"
            | "inventory_watch_finish"
            | "inventory_timer_lifecycle"
            | "inventory_deadline"
            | "legacy_inventory_write" => self.dispatch_inventory(request).await,
            "heic_pin_gate"
            | "heic_pin_start"
            | "heic_expected_pixels"
            | "asset_display_local"
            | "heic_status"
            | "asset_read"
            | "asset_display_read"
            | "asset_start"
            | "workspace_asset_read"
            | "native_preview_prepare"
            | "native_preview_finish"
            | "native_preview_clear"
            | "asset_pin"
            | "asset_cached"
            | "asset_delete"
            | "api_thumbnail_seed"
            | "asset_clear_all"
            | "asset_status"
            | "asset_offline_seed"
            | "legacy_external_seed"
            | "legacy_external_resolve"
            | "legacy_external_resolve_start"
            | "legacy_external_clear_start"
            | "legacy_external_status"
            | "asset_offline_read"
            | "asset_metadata_finished"
            | "asset_metadata_started"
            | "asset_core_busy"
            | "legacy_pin_start"
            | "legacy_pin_finish"
            | "reader_copy_start"
            | "reader_copy_cancel"
            | "reader_copy_finish"
            | "asset_limits"
            | "asset_abort"
            | "asset_finish"
            | "asset_cancel"
            | "asset_clear"
            | "thumbnail_batch" => on_heap(|| self.dispatch_assets(request)).await,
            "traffic_clock"
            | "traffic_clock_instant"
            | "traffic_windows_clock"
            | "traffic_proxy_start_slow"
            | "traffic_proxy_finish_slow"
            | "traffic_proxy_migrate"
            | "traffic_proxy_patch"
            | "traffic_http_bridge_port"
            | "traffic_proxy_matches"
            | "traffic_pending"
            | "traffic_snapshot"
            | "traffic_configure"
            | "bandwidth_read"
            | "bandwidth_set_limit"
            | "bandwidth_set_date"
            | "bandwidth_resize"
            | "bandwidth_commit_other"
            | "bandwidth_hold"
            | "bandwidth_commit"
            | "bandwidth_cancel" => self.dispatch_traffic(request).await,
            "search_inventory"
            | "search_runtime"
            | "search_start"
            | "search_abort"
            | "search_available"
            | "search_tag"
            | "search_assign"
            | "search_inventory_changed"
            | "search_record"
            | "search_index_build"
            | "search_index_query"
            | "search_index_saved" => self.dispatch_search(request).await,
            "webdav_upload_fixture"
            | "start_media_reader_fixture"
            | "start_media_fixture"
            | "start_stream_server"
            | "api_seed_catalog"
            | "start_webdav"
            | "webdav_expire_root_index"
            | "release_retained_sessions"
            | "integration_prepare"
            | "integration_persist_settings"
            | "integration_archive_list"
            | "integration_video_metadata"
            | "integration_multipart_surface"
            | "integration_content_upload"
            | "integration_remote_url"
            | "integration_enqueue_url"
            | "integration_rotate"
            | "integration_enable"
            | "integration_webdav_read"
            | "integration_file_mutation"
            | "integration_revoke"
            | "start_api"
            | "start_http" => on_heap(|| self.dispatch_servers(request)).await,
            "peer_queued_clear" | "peer_scan_seed" | "peer_scan_start" | "peer_scan_read"
            | "peer_scan_finish" => self.dispatch_peers(request).await,
            "vault_cleanup_fault"
            | "vault_prepare_start"
            | "vault_prepare_abort"
            | "vault_prepare_finish"
            | "vault_status_responsive"
            | "vault_create"
            | "vault_unlock"
            | "vault_auto_timeout"
            | "vault_auto_due"
            | "vault_lock"
            | "vault_change_passphrase"
            | "vault_export"
            | "vault_import_command"
            | "vault_stage_and_lock"
            | "vault_recover"
            | "vault_verify_recovery"
            | "vault_identity"
            | "vault_save_profile"
            | "envelope_known_answer"
            | "fixture_encrypt"
            | "read_envelope" => self.dispatch_crypto(request).await,
            "folder_create" | "folder_delete" | "folder_rename" | "folder_layout"
            | "folder_scan" | "group_create" | "folder_assign" | "folder_sign_out"
            | "folder_rows" | "seed_folder_row" => self.dispatch_folders(request).await,
            "staging_root" | "log_start" | "log_emit" | "startup_failure_message" => {
                self.dispatch_diagnostics(request).await
            }
            "convert_video_cache" => {
                crate::transcode::encoding_fixture::convert(&self.root, request["real"] == true)
                    .await
            }
            "evict_video_cache" => crate::transcode::encoding_fixture::evict(&self.root).await,
            "renamed_video_preview" => on_heap(|| self.renamed_video()).await,
            "sync_seed_pair"
            | "sync_set_preferences"
            | "sync_cycle"
            | "sync_execute"
            | "sync_record"
            | "sync_cleanup_seed"
            | "sync_cleanup_run"
            | "sync_state" => on_heap(|| self.dispatch_sync(request)).await,
            "video_upload_prepare"
            | "video_upload_start"
            | "video_upload_observe"
            | "video_upload_release"
            | "video_upload_cancel"
            | "video_upload_finish"
            | "upload_resumable"
            | "upload_session"
            | "upload_assemble"
            | "publish_download"
            | "save_transfer"
            | "transfers"
            | "retry_failed_upload"
            | "transfer_retry_snapshot"
            | "transfer_activity"
            | "claim_transfer_jobs"
            | "fixture_transfer_limits"
            | "fixture_publish_upload"
            | "fixture_recover_scheduled"
            | "fixture_finish_upload"
            | "record_transfer_result"
            | "fail_transfer"
            | "remove_transfer" => self.dispatch_transfers(request).await,
            _ => Err("Unknown native E2E command".into()),
        }
    }

    async fn dispatch_notifications(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "notifications_start" => {
                let owner = crate::workspace::current_owner(&self.root)?.to_string();
                let (store, jobs) =
                    crate::transfer_engine::TransferStore::open(&self.root.join("transfers.db"))?;
                let jobs: Vec<_> = jobs
                    .into_iter()
                    .filter(|job| job.owner_id.as_deref() == Some(owner.as_str()))
                    .collect();
                let delivered = std::fs::read(self.root.join("notification-deliveries.json"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or_default();
                let host = Arc::new(FixtureNotificationHost {
                    summary: Default::default(),
                    tray_sink: std::sync::Mutex::new(()),
                    language: crate::native_localization::NativeLanguageState::load(
                        &self.root,
                        request["systemLanguage"].as_str(),
                    ),
                    root: self.root.clone(),
                    deliveries: std::sync::Mutex::new(delivered),
                    trace_enabled: std::fs::read(self.root.join("notification-trace-enabled"))
                        .is_ok_and(|bytes| bytes == b"true"),
                    trace_sequence: std::sync::Mutex::new(0),
                    flush_sequence: AtomicU64::new(0),
                });
                let coordinator =
                    crate::desktop_notifications::DesktopNotificationCoordinator::with_host(
                        host.clone(),
                        self.root.join("desktop-notification-receipts.v1.json"),
                    );
                coordinator.seed(jobs.clone());
                self.notifications = Some(FixtureNotifications {
                    host,
                    coordinator,
                    store,
                    jobs: jobs.into_iter().map(|job| (job.id.clone(), job)).collect(),
                });
                Ok(json!(true))
            }
            "notification_language" => {
                let notifications = self
                    .notifications
                    .as_ref()
                    .ok_or("Notifications are not started")?;
                notifications
                    .host
                    .language
                    .set(text(&request, "language")?)?;
                notifications.coordinator.refresh_tray();
                Ok(json!(true))
            }
            "notification_tray" => serde_json::from_slice(
                &std::fs::read(self.root.join("notification-tray.json")).map_err(error)?,
            )
            .map_err(error),
            "notification_transition" => {
                let notifications = self
                    .notifications
                    .as_mut()
                    .ok_or("Notifications are not started")?;
                let mut job = notifications
                    .jobs
                    .get(text(&request, "id")?)
                    .cloned()
                    .ok_or("Unknown notification transfer")?;
                AccountGuard::open(&self.root, job.owner_id.as_deref())?.validate()?;
                if let Some(reason) = request["error"].as_str() {
                    crate::transfer_engine::apply_failure(
                        &mut job,
                        reason.to_owned(),
                        crate::app_time::unix_millis(),
                    );
                } else {
                    job.status =
                        serde_json::from_value(request["status"].clone()).map_err(error)?;
                    if job.status == crate::transfer_engine::TransferStatus::Completed {
                        job.progress = 100;
                        job.transferred_bytes = job.total_bytes;
                        job.speed_bytes_per_sec = 0;
                    }
                }
                if let Some(origin) = request["origin"].as_str() {
                    job.origin = Some(origin.to_owned());
                }
                job.revision = job.revision.saturating_add(1);
                notifications.store.upsert(&job).await?;
                notifications.jobs.insert(job.id.clone(), job.clone());
                if request["background"].as_bool().unwrap_or(false) {
                    let coordinator = notifications.coordinator.clone();
                    let event = job.clone();
                    tauri::async_runtime::spawn_blocking(move || coordinator.record(event));
                } else {
                    notifications.coordinator.record(job.clone());
                }
                serde_json::to_value(job).map_err(error)
            }
            "notification_replay" => {
                let notifications = self
                    .notifications
                    .as_ref()
                    .ok_or("Notifications are not started")?;
                let job = notifications
                    .jobs
                    .get(text(&request, "id")?)
                    .cloned()
                    .ok_or("Unknown notification transfer")?;
                let mut previous = job.clone();
                previous.status = crate::transfer_engine::TransferStatus::Paused;
                notifications.coordinator.seed(vec![previous]);
                notifications.coordinator.record(job);
                Ok(json!(true))
            }
            "notification_deliveries" => Ok(std::fs::read(
                self.root.join("notification-deliveries.json"),
            )
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(json!([]))),
            _ => Err("Unknown notifications E2E command".into()),
        }
    }

    async fn dispatch_archives(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "archive_document_reload" => {
                crate::commands::archive::release_document_archives(&mut self.archive_resources);
                Ok(Value::Null)
            }
            "archive_resume_open" => {
                let (id, batch) = self.pending_archive.take().ok_or("No pending archive")?;
                self.archive_batch = Some(crate::commands::archive::finish_archive_batch(
                    &mut self.archive_resources,
                    id,
                    Ok(batch),
                )?);
                Ok(Value::Null)
            }
            "archive_batch_entry" => {
                let id = self.archive_batch.ok_or("Open archive batch first")?;
                let batch = self
                    .archive_resources
                    .get::<crate::commands::archive::ArchiveBatch>(id)
                    .map_err(error)?;
                let index = request["entry"].as_u64().ok_or("Expected entry index")? as usize;
                serde_json::to_value(batch.extract(index).await?).map_err(error)
            }
            "archive_batch_close" => {
                if let Some(id) = self.archive_batch.take() {
                    self.archive_resources.close(id).map_err(error)?;
                }
                Ok(Value::Null)
            }
            "archive_batch_open" | "archive_zip_fixture" => {
                let source = child(&self.root, text(&request, "source")?)?;
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let setup = crate::commands::archive::ArchiveDownload {
                    root: crate::temp_artifacts::staging_root_in(&self.root).map_err(error)?,
                    max_bytes: 10_000_000,
                    expected_bytes: Some(std::fs::metadata(&source).map_err(error)?.len()),
                    account: Some(account),
                };
                let filename = text(&request, "source")?;
                let batch = crate::commands::archive::ArchiveBatch::stage(
                    archive_fixture_chunks(source),
                    setup,
                    filename.to_owned(),
                    crate::commands::archive::detect_archive_type(filename)?,
                )
                .await?;
                if request["command"] == "archive_batch_open" {
                    let id = self
                        .archive_resources
                        .add(crate::commands::archive::OpeningArchive);
                    if request["holdPublication"] == true {
                        self.pending_archive = Some((id, batch));
                    } else {
                        self.archive_batch = Some(crate::commands::archive::finish_archive_batch(
                            &mut self.archive_resources,
                            id,
                            Ok(batch),
                        )?);
                    }
                    Ok(Value::Null)
                } else {
                    serde_json::to_value(
                        crate::commands::archive::archive_operation(
                            Arc::new(batch),
                            request["entry"].as_u64().map(|index| index as usize),
                        )
                        .await?,
                    )
                    .map_err(error)
                }
            }
            "archive_stage_start" => {
                if self.archive_task.is_some() {
                    return Err("Archive staging already running".into());
                }
                let account = AccountGuard::open(&self.root, None)?;
                let setup = crate::commands::archive::ArchiveDownload {
                    root: crate::temp_artifacts::staging_root_in(&self.root).map_err(error)?,
                    max_bytes: 1_000_000,
                    expected_bytes: None,
                    account: Some(account),
                };
                let (ready_send, ready) = tokio::sync::oneshot::channel();
                let (resume, continued) = tokio::sync::oneshot::channel();
                self.archive_continue = Some(resume);
                self.archive_task = Some(tokio::spawn(async move {
                    let chunks = async_stream::stream! { yield Ok(bytes::Bytes::from(vec![5;8192])); let _=ready_send.send(()); let _=continued.await; yield Ok(bytes::Bytes::from(vec![6;8192])); };
                    crate::commands::archive::stage_archive_chunks(chunks, &setup, "zip").await
                }));
                ready.await.map_err(error)?;
                Ok(json!(true))
            }
            "archive_stage_cancel" => {
                let task = self.archive_task.take().ok_or("No archive staging")?;
                task.abort();
                match task.await {
                    Err(error) if error.is_cancelled() => {}
                    _ => return Err("Archive task did not cancel".into()),
                };
                self.archive_continue = None;
                Ok(json!(true))
            }
            "archive_stage_finish" => {
                self.archive_continue
                    .take()
                    .ok_or("No archive staging")?
                    .send(())
                    .map_err(|_| "Archive stopped")?;
                let staged = self
                    .archive_task
                    .take()
                    .ok_or("No archive staging")?
                    .await
                    .map_err(error)??;
                drop(staged);
                Ok(json!(true))
            }
            "archive_delete_fixture" => {
                let path = PathBuf::from(text(&request, "path")?);
                if path.parent()
                    != Some(
                        crate::temp_artifacts::staging_root_in(&self.root)
                            .map_err(error)?
                            .as_path(),
                    )
                {
                    return Err("Outside fixture staging".into());
                }
                crate::temp_artifacts::delete_registered(&path)?;
                Ok(json!(true))
            }
            "archive_stage_fixture" => {
                let source = child(&self.root, text(&request, "source")?)?;
                let fail = request["fail"].as_bool().unwrap_or(false);
                let staging = crate::temp_artifacts::staging_root_in(&self.root).map_err(error)?;
                let chunks = async_stream::stream! {
                    use tokio::io::AsyncReadExt;
                    let mut file = match tokio::fs::File::open(source).await {
                        Ok(file) => file,
                        Err(error) => { yield Err(error.to_string()); return; }
                    };
                    loop {
                        let mut bytes = vec![0;8192];
                        match file.read(&mut bytes).await {
                            Ok(0) => break,
                            Ok(count) => { bytes.truncate(count); yield Ok(bytes::Bytes::from(bytes)); }
                            Err(error) => { yield Err(error.to_string()); return; }
                        }
                    }
                    if fail { yield Err("Archive transport interrupted".to_string()); }
                };
                let setup = crate::commands::archive::ArchiveDownload {
                    root: staging,
                    max_bytes: request["maxBytes"].as_u64().unwrap_or(1_000_000),
                    expected_bytes: None,
                    account: None,
                };
                let staged =
                    crate::commands::archive::stage_archive_chunks(chunks, &setup, "zip").await?;
                let length = std::fs::metadata(&staged.archive_path)
                    .map_err(error)?
                    .len();
                Ok(json!(length))
            }
            _ => Err("Unknown archives E2E command".into()),
        }
    }

    async fn dispatch_inventory(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "publication_start" => {
                if self.publication_task.is_some() {
                    return Err("Publication already running".into());
                }
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let file: crate::models::FileMetadata =
                    serde_json::from_value(request["file"].clone()).map_err(error)?;
                let publication = crate::file_inventory::Publication {
                    ticket: crate::file_inventory::RevisionTicket::capture(&account),
                    credential: self.crypto.current_session(),
                    account,
                };
                let crypto = self.crypto.clone();
                let (proceed, gate) = tokio::sync::oneshot::channel();
                let (ready_send, ready) = tokio::sync::oneshot::channel();
                self.publication_continue = Some(proceed);
                self.publication_task =
                    Some(tokio::spawn(async move {
                        let _ = ready_send.send(());
                        let _ = gate.await;
                        let files = vec![file];
                        let saved = files.clone();
                        let scope = publication.clone();
                        tokio::task::spawn_blocking(move || {
                            scope.persist(|| {
                                Store::open(&scope.account.root, scope.account.owner)?
                                    .remember_files(&saved, "Saved Messages", "publication-fixture")
                            })
                        })
                        .await
                        .map_err(error)??;
                        publication.output(&crypto, &files, || Ok(files.clone()))
                    }));
                ready.await.map_err(error)?;
                Ok(json!(true))
            }
            "publication_finish" => {
                self.publication_continue
                    .take()
                    .ok_or("No publication")?
                    .send(())
                    .map_err(|_| "Publication canceled")?;
                serde_json::to_value(
                    self.publication_task
                        .take()
                        .ok_or("No publication")?
                        .await
                        .map_err(error)??,
                )
                .map_err(error)
            }
            "listing_rename" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                crate::workspace::remote_changes::record_and_invalidate(
                    &account,
                    vec![crate::workspace::remote_changes::Change::Rename {
                        folder: request["folder"].as_i64(),
                        message: 1,
                        name: text(&request, "name")?.into(),
                    }],
                )
                .await?;
                Ok(json!(true))
            }
            "inventory_upload_published" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                crate::file_inventory::changed(&account, request["folder"].as_i64(), &[])?;
                Ok(json!(true))
            }
            "external_file_forget" => {
                let account = AccountGuard::open(&self.root, None)?;
                let path = produced_fixture_path(&self.root, text(&request, "path")?)?;
                use sha2::{Digest, Sha256};
                let key = format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes()));
                Store::open(&account.root, account.owner)?
                    .remove_record("external-produced-v1", &key)?;
                Ok(json!(true))
            }
            "external_file_old_registration" => {
                let account = AccountGuard::open(&self.root, None)?;
                let path = produced_fixture_path(&self.root, text(&request, "path")?)?;
                let key = format!(
                    "{:x}",
                    sha2::Sha256::digest(path.to_string_lossy().as_bytes())
                );
                let store = Store::open(&self.root, account.owner)?;
                let mut record = store
                    .record::<Value>("external-produced-v1", &key)?
                    .ok_or("No registration")?;
                for name in ["reuse", "access"] {
                    record
                        .as_object_mut()
                        .ok_or("Bad registration")?
                        .remove(name);
                }
                for name in ["stable", "changed_nanos"] {
                    record["identity"]
                        .as_object_mut()
                        .ok_or("Bad identity")?
                        .remove(name);
                }
                store.put_record("external-produced-v1", &key, &record)?;
                Ok(json!(true))
            }
            "external_file_identity_status" => {
                let path = produced_fixture_path(&self.root, text(&request, "path")?)?;
                Ok(
                    json!({"eligible":crate::external_files::test_reuse_supported(&path)?,"bytes":std::fs::metadata(&path).map_err(error)?.len()}),
                )
            }
            "external_file_identity_mode" => {
                let path = produced_fixture_path(&self.root, text(&request, "path")?)?;
                crate::external_files::test_unstable_identity(path, request["unstable"] == true);
                Ok(json!(true))
            }
            "external_file_status" => Ok(json!(crate::external_files::test_status())),
            "external_file_start" => {
                let id = text(&request, "id")?.to_string();
                let account = AccountGuard::open(&self.root, None)?;
                let path = produced_fixture_path(&self.root, text(&request, "path")?)?;
                let started = child(&self.root, &format!("file-{id}.started"))?;
                let release = child(&self.root, &format!("file-{id}.release"))?;
                let post_hash = request["postHash"].as_bool().unwrap_or(false);
                let reuse_cache = request["reuseCache"].as_bool().unwrap_or(false);
                let hold = request["hold"].as_bool().unwrap_or(true);
                let legacy = request["legacy"].as_bool().unwrap_or(false);
                let cache = self.root.join("asset-cache");
                if !hold {
                    // Start a second real worker without installing another global gate.
                } else if post_hash {
                    crate::external_files::test_hold_validated(started.clone(), release);
                } else {
                    crate::external_files::test_hold(started.clone(), release);
                }
                self.vault_tasks.insert(
                    id,
                    tokio::spawn(async move {
                        if reuse_cache {
                            return crate::external_files::reuse_cached(account, path)
                                .await
                                .map(|value| json!(value));
                        }
                        let file = if legacy {
                            crate::external_files::open_async(account.clone(), cache, path).await?
                        } else {
                            crate::external_files::validate_async(account.clone(), path).await?
                        };
                        if post_hash {
                            file.checked(&account)?;
                        }
                        Ok(json!(true))
                    }),
                );
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while hold && !started.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("File worker did not start".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(json!(true))
            }
            "external_file_open" => {
                let account = AccountGuard::open(&self.root, None)?;
                let authenticated = crate::external_files::open_async(
                    account.clone(),
                    request["cacheRoot"]
                        .as_str()
                        .map(|path| child(&self.root, path).map(|root| root.join("asset-cache")))
                        .transpose()?
                        .unwrap_or_else(|| self.root.join("asset-cache")),
                    produced_fixture_path(&self.root, text(&request, "path")?)?,
                )
                .await?;
                let path = authenticated.checked(&account)?;
                std::fs::write(
                    self.root.join("opened-path"),
                    path.to_string_lossy().as_bytes(),
                )
                .map_err(error)?;
                Ok(json!(true))
            }
            "grammers_proxy_connect" => {
                let address: std::net::SocketAddr = text(&request, "address")?
                    .parse()
                    .map_err(|_| "Invalid proxy fixture target address")?;
                if !address.ip().is_loopback() {
                    return Err("Proxy fixture targets must be loopback addresses".into());
                }
                let proxy = if request["system"].as_bool().unwrap_or(false) {
                    self.network.start_http_bridge()?;
                    self.network
                        .effective_proxy_url()
                        .ok_or("No system proxy route")?
                } else {
                    text(&request, "proxy")?.to_string()
                };
                let parsed =
                    reqwest::Url::parse(&proxy).map_err(|_| "Invalid proxy fixture URL")?;
                let local_proxy = parsed.host_str().is_some_and(|host| {
                    host == "localhost"
                        || host.ends_with(".localhost")
                        || host
                            .trim_start_matches('[')
                            .trim_end_matches(']')
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|address| address.is_loopback())
                });
                if !local_proxy {
                    return Err("Proxy fixture endpoints must be loopback addresses".into());
                }
                // Exercise the same Grammers transport as production without
                // contacting Telegram or starting an authorization handshake.
                let connected = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    grammers_mtsender::Sender::connect(
                        grammers_mtproto::transport::Full::new(),
                        grammers_mtproto::mtp::Plain::new(),
                        grammers_mtsender::ServerAddr::Proxied { address, proxy },
                    ),
                )
                .await;
                Ok(match connected {
                    Ok(Ok(sender)) => {
                        drop(sender);
                        json!({"connected":true})
                    }
                    Ok(Err(error)) => json!({
                        "connected":false,
                        "error":error.to_string(),
                        "kind":format!("{:?}", error.kind()),
                    }),
                    Err(_) => json!({"connected":false,"error":"Proxy connection timed out"}),
                })
            }
            "proxy_transport_fixture" => {
                let url = text(&request, "url")?.to_string();
                let works = crate::commands::network::proxy_transport_works(async move {
                    let response = reqwest::get(url).await.map_err(|error| {
                        grammers_mtsender::InvocationError::Io(std::io::Error::other(error))
                    })?;
                    let body: Value = response.json().await.map_err(|error| {
                        grammers_mtsender::InvocationError::Io(std::io::Error::other(error))
                    })?;
                    if let Some(rpc) = body["rpc"].as_str() {
                        Err::<(), _>(grammers_mtsender::InvocationError::Rpc(
                            grammers_mtsender::RpcError {
                                code: 400,
                                name: rpc.into(),
                                value: None,
                                caused_by: None,
                            },
                        ))
                    } else {
                        Err(grammers_mtsender::InvocationError::Io(
                            std::io::Error::other("Malformed fixture transport"),
                        ))
                    }
                })
                .await;
                Ok(json!({"transportWorks":works}))
            }
            "storage_insight_inventory" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let folders: Vec<i64> =
                    serde_json::from_value(request["folders"].clone()).map_err(error)?;
                crate::commands::search::verified_folders(&account, &folders)?;
                let source = InventorySearchSource {
                    folders,
                    cache: self.inventories.clone(),
                    source: InventorySource {
                        path: child(&self.root, text(&request, "source")?)?,
                        history: self.inventory_history.clone(),
                        calls: self.inventory_calls.clone(),
                        lookups: self.inventory_lookups.clone(),
                        lookup_times: self.inventory_lookup_times.clone(),
                        cached: Arc::new(std::sync::Mutex::new(None)),
                        started: Arc::new(tokio::sync::Notify::new()),
                    },
                };
                let mut reply = serde_json::to_value(
                    crate::commands::storage_insights::from_source(
                        account,
                        self.crypto.clone(),
                        &source,
                        text(&request, "view")?.into(),
                        Some(1),
                        Some(1),
                    )
                    .await?,
                )
                .map_err(error)?;
                reply["historyCalls"] = json!(self
                    .inventory_calls
                    .load(std::sync::atomic::Ordering::SeqCst));
                reply["lookupBatches"] = json!(self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst));
                Ok(reply)
            }
            "inventory_refresh_overlap" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = InventorySource {
                    path: child(&self.root, text(&request, "source")?)?,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let cache = self.inventories.clone();
                let owner = account.clone();
                let first_source = source.clone();
                let first = tokio::spawn(async move {
                    cache.read(&owner, None, &first_source, false, false).await
                });
                source.started.notified().await;
                let refreshed = self
                    .inventories
                    .read(&account, None, &source, false, true)
                    .await?;
                let first = first.await.map_err(error)??;
                Ok(json!(
                    {
                        "first":first,
                        "refreshed":refreshed,
                        "historyCalls":self.inventory_calls.load(std::sync::atomic::Ordering::SeqCst),
                        "lookupBatches":self.inventory_lookups.load(std::sync::atomic::Ordering::SeqCst)
                    }
                ))
            }
            "inventory_detection_bound" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let cache = crate::file_inventory::InventoryCache::default();
                cache.advance_test_clock(Duration::ZERO);
                let mut sources = HashMap::new();
                let large_folders = request["largeFolders"].as_i64().unwrap_or(2);
                let small_folders = request["smallFolders"].as_i64().unwrap_or(5);
                let ticks = request["ticks"].as_u64().unwrap_or(184);
                let initial_folders = large_folders + small_folders;
                for id in 1..=initial_folders {
                    let path = if id <= large_folders {
                        text(&request, "large")?
                    } else {
                        text(&request, "small")?
                    };
                    let source = InventorySource {
                        path: child(&self.root, path)?,
                        history: self.inventory_history.clone(),
                        calls: self.inventory_calls.clone(),
                        lookups: self.inventory_lookups.clone(),
                        lookup_times: self.inventory_lookup_times.clone(),
                        cached: Arc::new(std::sync::Mutex::new(None)),
                        started: Arc::new(tokio::sync::Notify::new()),
                    };
                    cache
                        .read_with_ticket(&account, Some(id), &source, false, false)
                        .await?;
                    sources.insert(Some(id), source);
                }
                let cold_history = self
                    .inventory_calls
                    .load(std::sync::atomic::Ordering::SeqCst);
                let cold_lookups = self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst);
                let db =
                    sqlite::open(self.root.join("workspace/101/workspace.db")).map_err(error)?;
                let version = || -> Result<i64, String> {
                    let mut query = db.prepare("PRAGMA data_version").map_err(error)?;
                    query.next().map_err(error)?;
                    query.read::<i64, _>(0).map_err(error)
                };
                let before = version()?;
                let mut max_window = 0;
                let mut lookup_window = std::collections::VecDeque::new();
                let mut prior = self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst);
                for tick in 1..=ticks {
                    cache.advance_test_clock(Duration::from_secs(30));
                    if tick == 90 && request["grow"] != false {
                        for id in (initial_folders + 1)..=(large_folders + 20) {
                            let source = sources
                                .get(&Some(large_folders + 1))
                                .ok_or("Missing small source")?
                                .clone();
                            cache
                                .read_with_ticket(&account, Some(id), &source, false, false)
                                .await?;
                            sources.insert(Some(id), source);
                        }
                    }
                    for folder in sources.keys() {
                        cache.touch(&account, *folder)?;
                    }
                    cache
                        .poll_recent(|_, folder| {
                            let source = sources
                                .get(&folder)
                                .cloned()
                                .ok_or_else(|| "Missing source".to_string());
                            async move { source }
                        })
                        .await;
                    let total = self
                        .inventory_lookups
                        .load(std::sync::atomic::Ordering::SeqCst);
                    lookup_window.push_back(total - prior);
                    prior = total;
                    if lookup_window.len() > 2 {
                        lookup_window.pop_front();
                    }
                    max_window = max_window.max(lookup_window.iter().sum::<u64>());
                }
                let (seen, repeated, max_gap, minimum_checks, original_checks) =
                    cache.test_detection_stats(initial_folders);
                Ok(json!(
                    {
                        "coldHistoryCalls":cold_history,
                        "coldLookupBatches":cold_lookups,
                        "historyCalls":self.inventory_calls.load(std::sync::atomic::Ordering::SeqCst)-cold_history,
                        "lookupBatches":self.inventory_lookups.load(std::sync::atomic::Ordering::SeqCst)-cold_lookups,
                        "writesChanged":version()?!=before,
                        "seen":seen,
                        "repeated":repeated,
                        "maxGapSeconds":max_gap.as_secs(),
                        "maxBatchesPerMinute":max_window,
                        "minimumChecks":minimum_checks,
                        "minimumOriginalChecks":original_checks
                    }
                ))
            }
            "inventory_audit_rounds" => {
                use crate::file_inventory::{InventoryCache, Timing};
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let cache = InventoryCache::with_timing(Timing {
                    poll: Duration::from_millis(30),
                    audit: Duration::from_millis(240),
                    reconciliation: Duration::from_secs(5),
                    retention: Duration::from_secs(10),
                    audit_window: Duration::from_millis(60),
                });
                let mut sources = HashMap::new();
                for (id, file) in [(1, "large"), (2, "small"), (3, "failure")] {
                    let Some(path) = request[file].as_str() else {
                        continue;
                    };
                    let source = InventorySource {
                        path: child(&self.root, path)?,
                        history: self.inventory_history.clone(),
                        calls: self.inventory_calls.clone(),
                        lookups: self.inventory_lookups.clone(),
                        lookup_times: self.inventory_lookup_times.clone(),
                        cached: Arc::new(std::sync::Mutex::new(None)),
                        started: Arc::new(tokio::sync::Notify::new()),
                    };
                    cache
                        .read(&account, Some(id), &source, false, false)
                        .await?;
                    sources.insert(Some(id), source);
                }
                let cold_calls = self
                    .inventory_calls
                    .load(std::sync::atomic::Ordering::SeqCst);
                let cold_lookups = self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst);
                let db =
                    sqlite::open(self.root.join("workspace/101/workspace.db")).map_err(error)?;
                let version = |db: &sqlite::Connection| -> Result<i64, String> {
                    let mut query = db.prepare("PRAGMA data_version").map_err(error)?;
                    query.next().map_err(error)?;
                    query.read::<i64, _>(0).map_err(error)
                };
                let before = version(&db)?;
                let started = std::time::Instant::now();
                let duration = Duration::from_millis(request["durationMs"].as_u64().unwrap_or(600));
                let mut events = 0;
                let cold_times = self.inventory_lookup_times.lock().map_err(error)?.len();
                let mut edited = false;
                let mut recovered = false;
                while started.elapsed() < duration {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    if request["editTwice"] == true
                        && !edited
                        && started.elapsed() > Duration::from_millis(650)
                    {
                        let source = sources.get(&Some(2)).ok_or("Missing small source")?;
                        let mut data: Value = serde_json::from_slice(
                            &tokio::fs::read(&source.path).await.map_err(error)?,
                        )
                        .map_err(error)?;
                        data["rows"][0]["name"] = json!("Second outside rename");
                        tokio::fs::write(&source.path, data.to_string())
                            .await
                            .map_err(error)?;
                        source.cached.lock().map_err(error)?.take();
                        edited = true;
                    }
                    if request["recoverLarge"] == true
                        && !recovered
                        && started.elapsed() > Duration::from_millis(650)
                    {
                        let source = sources.get(&Some(1)).ok_or("Missing large source")?;
                        let mut data: Value = serde_json::from_slice(
                            &tokio::fs::read(&source.path).await.map_err(error)?,
                        )
                        .map_err(error)?;
                        data["lookupError"] = json!(false);
                        let last = data["rows"]
                            .as_array_mut()
                            .ok_or("Missing rows")?
                            .last_mut()
                            .ok_or("Empty rows")?;
                        last["name"] = json!("Recovered last row");
                        tokio::fs::write(&source.path, data.to_string())
                            .await
                            .map_err(error)?;
                        source.cached.lock().map_err(error)?.take();
                        recovered = true;
                    }
                    if let Some(source) = sources.get(&Some(2)) {
                        for _ in 0..5 {
                            cache.read(&account, Some(2), source, false, false).await?;
                        }
                    }
                    let changes = cache
                        .poll_recent(|_, folder| {
                            let source = sources
                                .get(&folder)
                                .cloned()
                                .ok_or_else(|| "Missing source".to_string());
                            async move { source }
                        })
                        .await;
                    events += changes.len();
                }
                let times = self.inventory_lookup_times.lock().map_err(error)?.clone();
                let mut max_batches = 0;
                let mut window = std::collections::VecDeque::new();
                for at in &times[cold_times..] {
                    while window.front().is_some_and(|previous| {
                        at.duration_since(*previous) >= Duration::from_millis(60)
                    }) {
                        window.pop_front();
                    }
                    window.push_back(*at);
                    max_batches = max_batches.max(window.len());
                }
                let small = if let Some(source) = sources.get(&Some(2)) {
                    cache
                        .read(&account, Some(2), source, false, false)
                        .await?
                        .first()
                        .map(|row| row.name.clone())
                } else {
                    None
                };
                let large = if let Some(source) = sources.get(&Some(1)) {
                    let listing = cache
                        .read_with_ticket(&account, Some(1), source, false, false)
                        .await?;
                    Some(
                        json!({"last":listing.rows.first().map(|row| row.name.clone()), "complete":listing.complete}),
                    )
                } else {
                    None
                };
                Ok(json!(
                    {
                        "coldHistoryCalls":cold_calls,
                        "coldLookupBatches":cold_lookups,
                        "historyCalls":self.inventory_calls.load(std::sync::atomic::Ordering::SeqCst)-cold_calls,
                        "lookupBatches":self.inventory_lookups.load(std::sync::atomic::Ordering::SeqCst)-cold_lookups,
                        "maxBatchesPerWindow":max_batches,
                        "writesChanged":version(&db)?!=before,
                        "events":events,
                        "smallName":small,
                        "large":large,
                        "elapsedMs":started.elapsed().as_millis()
                    }
                ))
            }
            "inventory_raw_list" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = RawInventorySource(child(&self.root, text(&request, "source")?)?);
                let listing = self
                    .raw_inventory
                    .read_with_ticket(&account, None, &source, request["audit"] == true, false)
                    .await?;
                let rows: Vec<_> = listing.rows.iter().map(|row| {
                    let grammers_tl_types::enums::Message::Message(message) = &row.0 else { unreachable!() };
                    let Some(grammers_tl_types::enums::MessageMedia::Document(media)) = &message.media else { unreachable!() };
                    let Some(grammers_tl_types::enums::Document::Document(document)) = &media.document else { unreachable!() };
                    json!({"id": message.id, "caption": message.message, "views": message.views, "reference": document.file_reference})
                }).collect();
                Ok(json!({"serial": listing.serial, "rows": rows}))
            }
            "inventory_list" | "inventory_parallel" | "inventory_waiter" => {
                let root = if let Some(root) = request["root"].as_str() {
                    child(&self.root, root)?
                } else {
                    self.root.clone()
                };
                let account = AccountGuard::open(&root, Some(text(&request, "owner")?))?;
                let folder = request["folder"].as_i64();
                let source = InventorySource {
                    path: child(&self.root, text(&request, "source")?)?,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let audit = request["audit"].as_bool().unwrap_or(false);
                let poll = request["poll"].as_bool().unwrap_or(false);
                if request["completeBeforeWait"].as_bool().unwrap_or(false) {
                    let timing = crate::file_inventory::Timing {
                        audit: std::time::Duration::from_millis(1),
                        poll: std::time::Duration::from_millis(1),
                        ..Default::default()
                    };
                    self.inventories =
                        Arc::new(crate::file_inventory::InventoryCache::with_timing(timing));
                }
                let listing = if request["command"] == "inventory_waiter" {
                    let mut first = Box::pin(
                        self.inventories
                            .read_with_ticket(&account, folder, &source, audit, poll),
                    );
                    tokio::select! {
                        _=source.started.notified()=>{},
                        result=&mut first=>{result?;return Err("Fixture source did not pause".into());}
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    drop(first); // abandoning one subscriber must not stop shared reconciliation
                    if !self.inventories.pending(&account, folder)? {
                        return Err("Abandoned job is not pending".into());
                    }
                    if request["completeBeforeWait"].as_bool().unwrap_or(false) {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    self.inventories
                        .read_with_ticket(&account, folder, &source, audit, poll)
                        .await?
                } else if request["command"] == "inventory_parallel" {
                    let (a, b) = tokio::join!(
                        self.inventories
                            .read_with_ticket(&account, folder, &source, audit, poll),
                        self.inventories
                            .read_with_ticket(&account, folder, &source, audit, poll)
                    );
                    let a = a?;
                    let b = b?;
                    if serde_json::to_value(
                        a.rows.iter().map(|row| row.as_ref()).collect::<Vec<_>>(),
                    )
                    .map_err(error)?
                        != serde_json::to_value(
                            b.rows.iter().map(|row| row.as_ref()).collect::<Vec<_>>(),
                        )
                        .map_err(error)?
                    {
                        return Err("Concurrent listings diverged".into());
                    }
                    a
                } else {
                    self.inventories
                        .read_with_ticket(&account, folder, &source, audit, poll)
                        .await?
                };
                let complete = listing.complete;
                let rows = listing
                    .rows
                    .iter()
                    .map(|row| row.as_ref())
                    .collect::<Vec<_>>();
                Ok(json!(
                    {
                        "complete":complete,
                        "rows":rows,
                        "historyWalks":self.inventory_history.load(std::sync::atomic::Ordering::SeqCst),
                        "historyCalls":self.inventory_calls.load(std::sync::atomic::Ordering::SeqCst),
                        "lookupBatches":self.inventory_lookups.load(std::sync::atomic::Ordering::SeqCst)
                    }
                ))
            }
            "inventory_touch" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                Ok(json!(self
                    .inventories
                    .touch(&account, request["folder"].as_i64())?))
            }
            "inventory_invalidate" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                crate::file_inventory::invalidate(account.owner);
                Ok(json!(true))
            }
            "inventory_watch_start" => {
                if self.inventory_task.is_some() {
                    return Err("Inventory watch already active".into());
                }
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = InventorySource {
                    path: child(&self.root, text(&request, "source")?)?,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let started = source.started.clone();
                let cache = self.inventories.clone();
                self.inventory_task = Some(tokio::spawn(async move {
                    cache.read(&account, None, &source, false, false).await
                }));
                started.notified().await;
                Ok(json!(true))
            }
            "inventory_watch_finish" => serde_json::to_value(
                self.inventory_task
                    .take()
                    .ok_or("No inventory watch")?
                    .await
                    .map_err(error)??,
            )
            .map_err(error),
            "inventory_timer_lifecycle" => {
                use crate::file_inventory::{InventoryCache, Timing};
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let live = child(&self.root, "inventory-timer-live.json")?;
                tokio::fs::copy(child(&self.root, text(&request, "initial")?)?, &live)
                    .await
                    .map_err(error)?;
                let source = |path: PathBuf| InventorySource {
                    path,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let timing = Timing {
                    poll: std::time::Duration::from_millis(30),
                    audit: std::time::Duration::from_millis(60),
                    reconciliation: INVENTORY_FIXTURE_RECONCILIATION,
                    retention: std::time::Duration::from_secs(2),
                    audit_window: std::time::Duration::from_secs(60),
                };
                let cache = InventoryCache::with_timing(timing);
                cache
                    .read(&account, None, &source(live.clone()), false, false)
                    .await?;
                let unchanged = cache
                    .poll_recent(|_, _| {
                        let source = source(live.clone());
                        async move { Ok(source) }
                    })
                    .await;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                tokio::fs::copy(child(&self.root, text(&request, "changed")?)?, &live)
                    .await
                    .map_err(error)?;
                // File I/O or a stalled host must not turn this active-consumer
                // phase into a cold cache before its notification is observed.
                if !cache.touch(&account, None)? {
                    return Err("Active inventory disappeared before the consumer read".into());
                }
                if request["consumerBeforePoll"].as_bool().unwrap_or(false) {
                    cache
                        .read(&account, None, &source(live.clone()), false, false)
                        .await?;
                }
                if !cache.touch(&account, None)? {
                    return Err("Active inventory disappeared before the desktop poll".into());
                }
                let last_consumer_touch = cache
                    .test_last_consumer_touch(&account, None)
                    .ok_or("Active inventory has no consumer touch")?;
                let changed = cache
                    .poll_recent(|_, _| {
                        let source = source(live.clone());
                        async move { Ok(source) }
                    })
                    .await;
                let background_touch_unchanged =
                    cache.test_last_consumer_touch(&account, None) == Some(last_consumer_touch);
                // Observe real idle expiry from the last consumer boundary,
                // separately from the completed desktop notification poll.
                tokio::time::sleep_until(tokio::time::Instant::from_std(
                    last_consumer_touch + timing.retention + Duration::from_millis(20),
                ))
                .await;
                tokio::fs::copy(child(&self.root, text(&request, "cold")?)?, &live)
                    .await
                    .map_err(error)?;
                let before = self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst);
                let history_before = self
                    .inventory_history
                    .load(std::sync::atomic::Ordering::SeqCst);
                let cold = cache
                    .read(&account, None, &source(live), false, false)
                    .await?;
                Ok(json!(
                    {
                        "unchangedEvents":unchanged.len(),
                        "changedEvents":changed.len(),
                        "changedName":changed.first().and_then(|(_,
                        _,
                        listing)|listing.rows.first()).map(|row|row.name.clone()),
                        "coldName":cold.first().map(|row|row.name.clone()),
                        "backgroundTouchUnchanged":background_touch_unchanged,
                        "coldHistoryWalks":self.inventory_history.load(std::sync::atomic::Ordering::SeqCst)-history_before,
                        "coldLookupBatches":self.inventory_lookups.load(std::sync::atomic::Ordering::SeqCst)-before
                    }
                ))
            }
            "inventory_deadline" => {
                use crate::file_inventory::{InventoryCache, Timing};
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                drop(Store::open(&self.root, account.owner)?);
                let source = InventorySource {
                    path: child(&self.root, text(&request, "source")?)?,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let cache = InventoryCache::with_timing(Timing {
                    poll: std::time::Duration::from_millis(1),
                    audit: std::time::Duration::from_millis(1),
                    reconciliation: std::time::Duration::from_millis(20),
                    retention: std::time::Duration::from_secs(1),
                    audit_window: std::time::Duration::from_secs(60),
                });
                let outcome = cache.read(&account, None, &source, false, false).await;
                let cursor = Store::open(&self.root, account.owner)?
                    .record::<Value>("file-inventory-v1", "saved")?;
                Ok(json!({"error":outcome.err(),"cursor":cursor}))
            }
            "legacy_inventory_write" => {
                let file: crate::models::FileMetadata =
                    serde_json::from_value(request["file"].clone()).map_err(error)?;
                crate::commands::file_inventory::upsert_inventory_chunk(
                    crate::db::init_db_at(&self.root)?,
                    "home".into(),
                    "fixture".into(),
                    vec![file],
                    None,
                )
                .await?;
                Ok(json!(true))
            }
            _ => Err("Unknown inventory E2E command".into()),
        }
    }

    async fn dispatch_traffic(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "traffic_windows_clock" => {
                #[cfg(windows)]
                {
                    use windows_sys::Win32::{
                        Foundation::SYSTEMTIME, System::Time::TIME_ZONE_INFORMATION,
                    };
                    let instant = crate::app_time::parse_rfc3339_seconds(text(&request, "time")?)
                        .ok_or("Invalid time")?;
                    // Substitute only the OS rule lookup in this native fixture.
                    // Both paths still use the real Windows UTC-to-local conversion;
                    // no machine timezone or registry setting is changed.
                    let zone = match text(&request, "rule")? {
                        "os" => None,
                        "disabled" => Some(TIME_ZONE_INFORMATION {
                            Bias: 300,
                            DaylightBias: -90,
                            ..Default::default()
                        }),
                        "custom" => Some(TIME_ZONE_INFORMATION {
                            Bias: 300,
                            DaylightBias: -90,
                            DaylightDate: SYSTEMTIME {
                                wMonth: 4,
                                wDay: 1,
                                wHour: 2,
                                ..Default::default()
                            },
                            StandardDate: SYSTEMTIME {
                                wMonth: 10,
                                wDay: 1,
                                wHour: 2,
                                ..Default::default()
                            },
                            ..Default::default()
                        }),
                        _ => return Err("Unknown Windows timezone fixture rule".into()),
                    };
                    crate::app_time::set_windows_timezone_for_e2e(zone);
                    let local = crate::app_time::local_datetime_at(instant).map_err(error)?;
                    self.bandwidth.set_date(local.date());
                    self.network.pacer.set_clock(local);
                    Ok(
                        json!({"local":local.to_string(),"stats":self.bandwidth.get_stats(),
                        "processTz":std::env::var("TZ").ok()}),
                    )
                }
                #[cfg(not(windows))]
                Err("Windows timezone fixture requires Windows".into())
            }
            "traffic_clock_instant" => {
                let instant = crate::app_time::parse_rfc3339_seconds(text(&request, "time")?)
                    .ok_or("Invalid time")?;
                self.network
                    .pacer
                    .set_clock(crate::app_time::local_datetime_at(instant).map_err(error)?);
                Ok(json!(true))
            }
            "traffic_clock" => {
                self.network.pacer.set_clock(
                    crate::app_time::parse_civil_minute(text(&request, "time")?).map_err(error)?,
                );
                Ok(json!(true))
            }
            "traffic_proxy_start_slow" => {
                if self.proxy_update_task.is_some() {
                    return Err("Proxy update already started".into());
                }
                let root = self.root.clone();
                let network = self.network.clone();
                self.proxy_update_task = Some(tokio::task::spawn_blocking(move || {
                    network.update_credentials_at(
                        &root.join("network_settings.json"),
                        |snapshot| {
                            snapshot.proxy.host = "new.fixture".into();
                            Ok(())
                        },
                        crate::vpn_optimizer::ProxyCredentialUpdate::Set(
                            "synthetic proxy credential".into(),
                        ),
                        &SlowFixtureProxySecret { root },
                    )
                }));
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                while !self.root.join("proxy-io-started").is_file() {
                    if tokio::time::Instant::now() > deadline {
                        return Err("Proxy IO did not start".into());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Ok(json!(true))
            }
            "traffic_proxy_finish_slow" => {
                self.proxy_update_task
                    .take()
                    .ok_or("No proxy update")?
                    .await
                    .map_err(error)??;
                Ok(json!(true))
            }
            "traffic_proxy_migrate" => {
                self.network.update_credentials_at(
                    &self.root.join("network_settings.json"),
                    |_| Ok(()),
                    crate::vpn_optimizer::ProxyCredentialUpdate::Import(
                        text(&request, "password")?.to_owned(),
                    ),
                    &FixtureProxySecret(self.root.join("proxy-credential")),
                )?;
                Ok(json!(true))
            }
            "traffic_proxy_patch" => {
                use crate::vpn_optimizer::ProxyCredentialUpdate;
                let change = if request["clear"].as_bool().unwrap_or(false) {
                    ProxyCredentialUpdate::Clear
                } else if let Some(password) = request["password"].as_str() {
                    ProxyCredentialUpdate::Set(password.to_owned())
                } else {
                    ProxyCredentialUpdate::Keep
                };
                self.network.update_credentials_at(
                    &self.root.join("network_settings.json"),
                    |snapshot| {
                        snapshot.proxy.host =
                            request["host"].as_str().unwrap_or("localhost").to_string();
                        if let Some(enabled) = request["http"].as_bool() {
                            snapshot.proxy.enabled = enabled;
                            snapshot.proxy.proxy_type = "http".into();
                        }
                        if request["invalidWindow"].as_bool().unwrap_or(false) {
                            snapshot.vpn.bandwidth_windows = vec![crate::traffic::Window {
                                days: vec![],
                                start_minute: 0,
                                end_minute: 1440,
                                up_kbs: 0,
                                down_kbs: 0,
                                pause: true,
                            }];
                        }
                        Ok(())
                    },
                    change,
                    &FixtureProxySecret(self.root.join("proxy-credential")),
                )?;
                Ok(json!(true))
            }
            "traffic_http_bridge_port" => {
                let port = self
                    .network
                    .effective_proxy_url()
                    .and_then(|url| reqwest::Url::parse(&url).ok())
                    .filter(|url| url.scheme() == "socks5" && url.host_str() == Some("127.0.0.1"))
                    .and_then(|url| url.port());
                Ok(json!(port))
            }
            "traffic_proxy_matches" => Ok(json!(
                self.network.proxy.read().map_err(error)?.password == text(&request, "password")?
            )),
            "traffic_pending" => Ok(json!(self.network.pacer.pending())),
            "traffic_snapshot" => Ok(json!(self.network.snapshot())),
            "traffic_configure" => {
                self.network
                    .update_at(&self.root.join("network_settings.json"), |snapshot| {
                        let vpn = &mut snapshot.vpn;
                        vpn.enabled = request["vpn"].as_bool().unwrap_or(false);
                        vpn.bandwidth_limit_down_kbs = request["downKbs"]
                            .as_u64()
                            .unwrap_or(0)
                            .try_into()
                            .map_err(error)?;
                        vpn.bandwidth_limit_up_kbs = request["upKbs"]
                            .as_u64()
                            .unwrap_or(0)
                            .try_into()
                            .map_err(error)?;
                        vpn.bandwidth_schedule =
                            request["bandwidth_schedule"].as_bool().unwrap_or(false);
                        vpn.bandwidth_windows = serde_json::from_value(
                            request["windows"]
                                .as_array()
                                .map(|windows| json!(windows))
                                .unwrap_or(json!([])),
                        )
                        .map_err(error)?;
                        Ok(())
                    })?;
                Ok(json!(true))
            }
            "bandwidth_read" => Ok(json!(self.bandwidth.get_stats())),
            "bandwidth_set_limit" => Ok(json!(self
                .bandwidth
                .set_limit(request["bytes"].as_u64().ok_or("Missing limit")?)?)),
            "bandwidth_set_date" => {
                self.bandwidth
                    .set_date(crate::app_time::parse_date(text(&request, "date")?).map_err(error)?);
                Ok(json!(self.bandwidth.get_stats()))
            }
            "bandwidth_resize" => {
                self.bandwidth_hold
                    .as_mut()
                    .ok_or("No quota hold")?
                    .resize(request["bytes"].as_u64().ok_or("Missing bytes")?)?;
                Ok(json!(self.bandwidth.get_stats()))
            }
            "bandwidth_commit_other" => {
                let mut held = crate::bandwidth::BandwidthReservation::download(
                    self.bandwidth.clone(),
                    request["bytes"].as_u64().ok_or("Missing bytes")?,
                )?;
                held.commit();
                Ok(json!(self.bandwidth.get_stats()))
            }
            "bandwidth_hold" => {
                if self.bandwidth_hold.is_some() {
                    return Err("Already holding quota".into());
                }
                let bytes = request["bytes"].as_u64().ok_or("Missing quota bytes")?;
                self.bandwidth_hold = Some(if request["upload"].as_bool().unwrap_or(false) {
                    crate::bandwidth::BandwidthReservation::upload(self.bandwidth.clone(), bytes)?
                } else {
                    crate::bandwidth::BandwidthReservation::download(self.bandwidth.clone(), bytes)?
                });
                Ok(json!(self.bandwidth.get_stats()))
            }
            "bandwidth_commit" => {
                self.bandwidth_hold.take().ok_or("No quota hold")?.commit();
                Ok(json!(self.bandwidth.get_stats()))
            }
            "bandwidth_cancel" => {
                self.bandwidth_hold.take().ok_or("No quota hold")?;
                Ok(json!(self.bandwidth.get_stats()))
            }
            _ => Err("Unknown traffic E2E command".into()),
        }
    }

    async fn dispatch_search(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "search_inventory" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = InventorySource {
                    path: child(&self.root, text(&request, "source")?)?,
                    history: self.inventory_history.clone(),
                    calls: self.inventory_calls.clone(),
                    lookups: self.inventory_lookups.clone(),
                    lookup_times: self.inventory_lookup_times.clone(),
                    cached: Arc::new(std::sync::Mutex::new(None)),
                    started: Arc::new(tokio::sync::Notify::new()),
                };
                let folders: Vec<i64> =
                    serde_json::from_value(request["folders"].clone()).map_err(error)?;
                crate::commands::search::verified_folders(&account, &folders)?;
                let source = InventorySearchSource {
                    folders,
                    cache: self.inventories.clone(),
                    source,
                };
                let query = serde_json::from_value(request["query"].clone()).map_err(error)?;
                let mut reply = serde_json::to_value(
                    crate::local_search::search(account, self.crypto.clone(), query, &source)
                        .await?,
                )
                .map_err(error)?;
                reply["historyCalls"] = json!(self
                    .inventory_calls
                    .load(std::sync::atomic::Ordering::SeqCst));
                reply["lookupBatches"] = json!(self
                    .inventory_lookups
                    .load(std::sync::atomic::Ordering::SeqCst));
                Ok(reply)
            }
            "search_runtime" | "search_start" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let folders: Vec<i64> =
                    serde_json::from_value(request["folders"].clone()).map_err(error)?;
                let query = if let Some(id) = request["saved"].as_str() {
                    crate::local_search::Query::saved(
                        &Store::open(&account.root, account.owner)?
                            .record("search", id)?
                            .ok_or("Search not found")?,
                    )?
                } else {
                    serde_json::from_value(request["query"].clone()).map_err(error)?
                };
                let source = StoreSearchSource {
                    folders,
                    credential: self.crypto.current_credential().ok().map(|(id, _)| id),
                    names: request
                        .get("names")
                        .map(|value| serde_json::from_value(value.clone()))
                        .transpose()
                        .map_err(error)?
                        .unwrap_or_default(),
                };
                if request["command"] == "search_start" {
                    crate::local_search::install_build_gate(
                        self.root.join("search-started"),
                        self.root.join("search-release"),
                    );
                    let crypto = self.crypto.clone();
                    self.search_task = Some(tokio::spawn(async move {
                        crate::local_search::search(account, crypto, query, &source).await
                    }));
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                    while !self.root.join("search-started").is_file() {
                        if tokio::time::Instant::now() > deadline {
                            return Err("Search did not start".into());
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                    Ok(json!(true))
                } else {
                    serde_json::to_value(
                        crate::local_search::search(account, self.crypto.clone(), query, &source)
                            .await?,
                    )
                    .map_err(error)
                }
            }
            "search_abort" => {
                let task = self.search_task.take().ok_or("No search task")?;
                task.abort();
                let _ = task.await;
                Ok(json!(crate::local_search::available_builds()))
            }
            "search_available" => Ok(json!(crate::local_search::available_builds())),
            "search_tag" => {
                Store::open(&self.root, 101)?.tag(
                    &[text(&request, "key")?.into()],
                    text(&request, "tag")?,
                    request["add"].as_bool().unwrap_or(true),
                )?;
                Ok(json!(true))
            }
            "search_assign" => {
                Store::open(&self.root, 101)?.assign(
                    &[text(&request, "key")?.into()],
                    text(&request, "collection")?,
                    true,
                )?;
                Ok(json!(true))
            }
            "search_inventory_changed" => {
                let account = AccountGuard::open(&self.root, Some("101"))?;
                let generation = crate::local_search::inventory_generation(&account, Some(42));
                crate::local_search::inventory_changed(&account, Some(42), &generation);
                Ok(json!(true))
            }
            "search_record" => {
                let store = Store::open(&self.root, 101)?;
                store.put_record(
                    text(&request, "kind")?,
                    text(&request, "id")?,
                    &request["value"],
                )?;
                Ok(json!(true))
            }
            "search_index_build" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let store = Store::open(&account.root, account.owner)?;
                let folders: Vec<i64> =
                    serde_json::from_value(request["folders"].clone()).map_err(error)?;
                self.search_index = Some(crate::local_search::Index::build(
                    account,
                    store.files()?,
                    &folders,
                    None,
                )?);
                Ok(json!(true))
            }
            "search_index_query" => {
                let query = serde_json::from_value(request["query"].clone()).map_err(error)?;
                serde_json::to_value(
                    self.search_index
                        .as_ref()
                        .ok_or("No search index")?
                        .search(&query, &self.crypto, true, true)?,
                )
                .map_err(error)
            }
            "search_index_saved" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let value: crate::workspace::store::SavedSearch =
                    Store::open(&account.root, account.owner)?
                        .record("search", text(&request, "id")?)?
                        .ok_or("Search not found")?;
                let query = crate::local_search::Query::saved(&value)?;
                serde_json::to_value(
                    self.search_index
                        .as_ref()
                        .ok_or("No search index")?
                        .search(&query, &self.crypto, true, true)?,
                )
                .map_err(error)
            }
            _ => Err("Unknown search E2E command".into()),
        }
    }

    async fn dispatch_peers(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "peer_queued_clear" => {
                let cache = Arc::new(RwLock::new(HashMap::<i64, String>::new()));
                let (started, ready) = tokio::sync::oneshot::channel();
                let (resume, continued) = tokio::sync::oneshot::channel();
                let first_cache = cache.clone();
                let first = tokio::spawn(async move {
                    crate::commands::utils::resolve_cached_peer(&first_cache, 1, || async {
                        let _ = started.send(());
                        let _ = continued.await;
                        Ok(HashMap::from([(1, "old first".to_string())]))
                    })
                    .await
                });
                ready.await.map_err(error)?;
                let second_cache = cache.clone();
                let second = tokio::spawn(async move {
                    crate::commands::utils::resolve_cached_peer(&second_cache, 2, || async {
                        Ok(HashMap::from([(2, "old queued".to_string())]))
                    })
                    .await
                });
                tokio::time::sleep(Duration::from_millis(20)).await;
                crate::commands::utils::clear_cached_peers(&cache).await;
                let _ = resume.send(());
                Ok(json!({"first":first.await.map_err(error)?.is_err(),
                    "second":second.await.map_err(error)?.is_err(), "cache":*cache.read().await}))
            }
            "peer_scan_seed" => {
                self.scan_peers.write().await.insert(1, "existing".into());
                Ok(json!(true))
            }
            "peer_scan_start" => {
                if self.scan_task.is_some() {
                    return Err("Scan already running".into());
                }
                let account = AccountGuard::open(&self.root, None)?;
                let cache = self.scan_peers.clone();
                let fail = request["fail"].as_bool().unwrap_or(false);
                let resolve = request["resolve"] == true;
                let target = request["target"].as_i64().unwrap_or(3);
                let (ready_send, ready) = tokio::sync::oneshot::channel();
                let (resume, continued) = tokio::sync::oneshot::channel();
                self.scan_continue = Some(resume);
                self.scan_task = Some(tokio::spawn(async move {
                    if resolve {
                        return crate::commands::utils::resolve_cached_peer(
                            &cache,
                            target,
                            || async {
                                let _ = ready_send.send(());
                                let _ = continued.await;
                                account.validate()?;
                                if fail {
                                    return Err("Dialog walk interrupted".into());
                                }
                                Ok(HashMap::from([
                                    (2, "discovered".into()),
                                    (3, "complete".into()),
                                ]))
                            },
                        )
                        .await
                        .map(|_| 1);
                    }
                    let dialogs = async_stream::stream! {
                        yield Ok((2, "discovered".to_string()));
                        let _ = ready_send.send(());
                        let _ = continued.await;
                        if fail { yield Err("Dialog walk interrupted".into()); }
                        else { yield Ok((3, "complete".to_string())); }
                    };
                    crate::commands::utils::scan_peer_snapshot(&cache, dialogs, Some, &account)
                        .await
                }));
                ready.await.map_err(error)?;
                Ok(json!(true))
            }
            "peer_scan_read" => {
                let peers = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    self.scan_peers.read(),
                )
                .await
                .map_err(|_| "Peer cache blocked by dialog walk".to_string())?;
                Ok(json!(*peers))
            }
            "peer_scan_finish" => {
                self.scan_continue
                    .take()
                    .ok_or("No scan")?
                    .send(())
                    .map_err(|_| "Scan stopped".to_string())?;
                let result = self
                    .scan_task
                    .take()
                    .ok_or("No scan")?
                    .await
                    .map_err(error)??;
                Ok(json!(result))
            }
            _ => Err("Unknown peers E2E command".into()),
        }
    }

    async fn dispatch_crypto(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "vault_cleanup_fault" => {
                self.crypto.test_cleanup_failure(request["fail"] == true);
                Ok(json!(true))
            }
            "vault_prepare_start" => {
                let id = text(&request, "id")?.to_string();
                if self.vault_tasks.contains_key(&id) {
                    return Err("Preparation already running".into());
                }
                let started = child(&self.root, &format!("prepare-{id}.started"))?;
                let release = child(&self.root, &format!("prepare-{id}.release"))?;
                if request["held"] == true {
                    self.crypto.install_prepare_gate(started.clone(), release);
                }
                let state = self.crypto.clone();
                let passphrase = crypto::secret::SecretBytes::from_slice(
                    text(&request, "passphrase")?.as_bytes(),
                );
                let current = crypto::secret::SecretBytes::from_slice(
                    request["currentPassphrase"]
                        .as_str()
                        .unwrap_or_default()
                        .as_bytes(),
                );
                let vault_passphrase = request["vaultPassphrase"]
                    .as_str()
                    .map(|value| crypto::secret::SecretBytes::from_slice(value.as_bytes()));
                let replace_existing = request["replaceExisting"].as_bool().unwrap_or(true);
                let operation = request["operation"]
                    .as_str()
                    .unwrap_or("unlock")
                    .to_string();
                let bundle = if matches!(operation.as_str(), "import" | "verify") {
                    std::fs::read(self.root.join("recovery.bundle")).map_err(error)?
                } else {
                    Vec::new()
                };
                let task = tokio::spawn(async move {
                    match operation.as_str() {
                        "unlock" => state.unlock(passphrase.expose()).await.map(|_| json!(true)),
                        "create" => state
                            .create_vault(passphrase.expose())
                            .await
                            .map(|_| json!(true)),
                        "change" => state
                            .change_vault_passphrase(current.expose(), passphrase.expose())
                            .await
                            .map(|_| json!(true)),
                        "import" => state
                            .import_recovery(
                                &bundle,
                                passphrase.expose(),
                                vault_passphrase
                                    .as_ref()
                                    .map(crypto::secret::SecretBytes::expose),
                                false,
                                replace_existing,
                            )
                            .await
                            .map(|_| json!(true)),
                        "export" => state
                            .export_recovery(passphrase.expose())
                            .await
                            .map(|bytes| json!({"bytes":bytes.len()})),
                        "verify" => state
                            .verify_recovery(&bundle, passphrase.expose())
                            .await
                            .map(|value| json!(value)),
                        _ => Err(crypto::error::CryptoError::internal(
                            "Unknown preparation operation",
                        )),
                    }
                    .map_err(error)
                });
                self.vault_tasks.insert(id, task);
                if request["held"] == true {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                    while !started.is_file() {
                        if tokio::time::Instant::now() >= deadline {
                            return Err("Preparation did not start".into());
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                Ok(json!(true))
            }
            "vault_prepare_abort" => {
                let task = self
                    .vault_tasks
                    .remove(text(&request, "id")?)
                    .ok_or("No preparation")?;
                task.abort();
                let _ = task.await;
                Ok(json!(true))
            }
            "vault_prepare_finish" => self
                .vault_tasks
                .remove(text(&request, "id")?)
                .ok_or("No preparation")?
                .await
                .map_err(error)?,
            "vault_status_responsive" => {
                let state = self.crypto.clone();
                let status = tokio::time::timeout(
                    Duration::from_millis(400),
                    tokio::task::spawn_blocking(move || state.is_locked()),
                )
                .await;
                Ok(json!({"responsive":status.is_ok()}))
            }
            "vault_create" => {
                self.crypto
                    .create_vault(text(&request, "passphrase")?.as_bytes())
                    .await
                    .map_err(error)?;
                Ok(json!(true))
            }
            "vault_unlock" => {
                self.crypto
                    .unlock(text(&request, "passphrase")?.as_bytes())
                    .await
                    .map_err(error)?;
                Ok(json!(true))
            }
            "vault_auto_timeout" => {
                self.crypto
                    .set_auto_lock_timeout(Some(std::time::Duration::from_millis(
                        request["milliseconds"].as_u64().ok_or("Missing timeout")?,
                    )));
                Ok(json!(true))
            }
            "vault_auto_due" => Ok(json!(self.crypto.lock_if_auto_lock_due())),
            "vault_lock" => {
                self.crypto.lock();
                Ok(json!(true))
            }
            "vault_change_passphrase" => {
                self.crypto
                    .change_vault_passphrase(
                        request["currentPassphrase"]
                            .as_str()
                            .unwrap_or_default()
                            .as_bytes(),
                        text(&request, "passphrase")?.as_bytes(),
                    )
                    .await
                    .map_err(error)?;
                Ok(json!(true))
            }
            "vault_export" => {
                let bundle = self
                    .crypto
                    .export_recovery(text(&request, "passphrase")?.as_bytes())
                    .await
                    .map_err(error)?;
                std::fs::write(self.root.join("recovery.bundle"), bundle).map_err(error)?;
                Ok(json!(true))
            }
            "vault_stage_and_lock" => {
                let app = self.sync_app()?.handle().clone();
                let token = crate::crypto_commands::cmd_stage_file_passphrase(
                    "private file fixture passphrase".into(),
                    app.state(),
                )
                .await?;
                crate::crypto_commands::cmd_lock_vault(app.state(), app.clone()).await?;
                Ok(json!(token))
            }
            "vault_import_command" => {
                use base64::{engine::general_purpose::STANDARD, Engine};
                use tauri::Listener;
                let app = self.sync_app()?.handle().clone();
                let bundle = STANDARD
                    .encode(std::fs::read(self.root.join("recovery.bundle")).map_err(error)?);
                let pass = text(&request, "passphrase")?.to_owned();
                let target = text(&request, "vaultPassphrase")?.to_owned();
                let events = Arc::new(std::sync::Mutex::new(Vec::new()));
                let observed = events.clone();
                let listener = app.listen("vault-unlocked", move |event| {
                    observed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(event.payload().to_owned());
                });
                let import = crate::crypto_commands::cmd_import_vault_recovery(
                    bundle,
                    pass,
                    Some(target),
                    Some(true),
                    Some(false),
                    app.state(),
                    app.clone(),
                );
                let result = if request["revoke"] == true {
                    let started = self.root.join("recovery-import.started");
                    let release = self.root.join("recovery-import.release");
                    self.crypto
                        .install_prepare_gate(started.clone(), release.clone());
                    let revoke = async {
                        tokio::time::timeout(Duration::from_secs(10), async {
                            while !started.is_file() {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        })
                        .await
                        .map_err(error)?;
                        crate::crypto_commands::cmd_lock_vault(app.state(), app.clone()).await?;
                        std::fs::write(release, b"continue").map_err(error)
                    };
                    let (result, revoked) = tokio::join!(import, revoke);
                    revoked?;
                    result
                } else {
                    import.await
                };
                app.unlisten(listener);
                let payloads = events
                    .lock()
                    .map_err(error)?
                    .iter()
                    .map(|s| serde_json::from_str::<Value>(s).map_err(error))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"error":result.err(),"locked":self.crypto.is_locked(),"events":payloads}))
            }
            "vault_recover" => {
                let bundle = std::fs::read(self.root.join("recovery.bundle")).map_err(error)?;
                self.crypto
                    .import_recovery(
                        &bundle,
                        text(&request, "passphrase")?.as_bytes(),
                        request["vaultPassphrase"].as_str().map(str::as_bytes),
                        request["allowKeyReplacement"].as_bool().unwrap_or(false),
                        request["replaceExisting"].as_bool().unwrap_or(true),
                    )
                    .await
                    .map_err(error)?;
                Ok(json!(true))
            }
            "vault_verify_recovery" => {
                let bundle = std::fs::read(self.root.join("recovery.bundle")).map_err(error)?;
                let verification = self
                    .crypto
                    .verify_recovery(&bundle, text(&request, "passphrase")?.as_bytes())
                    .await
                    .map_err(error)?;
                serde_json::to_value(verification).map_err(error)
            }
            "vault_identity" => Ok(json!(self.crypto.vault_identity())),
            "vault_save_profile" => {
                // Adds a profile wrapping key the way a protected upload does,
                // so a bundle exported earlier no longer covers every key.
                self.crypto
                    .save_profile(
                        text(&request, "profile")?,
                        SecretKey::new(crypto::random::random_key()),
                    )
                    .map_err(error)?;
                Ok(json!(true))
            }
            "envelope_known_answer" => self.known_answer(&request).await,
            "fixture_encrypt" => self.create_encrypted_fixture(&request).await,
            "read_envelope" => self.read_envelope(&request).await,
            _ => Err("Unknown crypto E2E command".into()),
        }
    }

    async fn dispatch_folders(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "folder_create" | "folder_delete" | "folder_rename" => {
                // Production folder commands against a state with no Telegram
                // client; they must fail without touching the local database.
                let state = disconnected();
                let db = crate::db::init_db_at(&self.root)?;
                let account = crate::workspace::AccountGuard::open(&self.root, None)?;
                let id = request["id"].as_i64().unwrap_or(0);
                match text(&request, "command")? {
                    "folder_create" => crate::commands::fs::create_folder(
                        text(&request, "name")?.to_string(),
                        &state,
                        db,
                        account,
                    )
                    .await
                    .map(|folder| json!({"id": folder.id})),
                    "folder_delete" => crate::commands::fs::delete_folder(id, &state, db, account)
                        .await
                        .map(|done| json!(done)),
                    _ => crate::commands::fs::rename_folder(
                        id,
                        text(&request, "name")?.to_string(),
                        &state,
                        db,
                        account,
                    )
                    .await
                    .map(|done| json!(done)),
                }
            }
            "folder_layout" => {
                // What the signed-in account sees: its own folders and groups.
                let owner = crate::workspace::current_owner(&self.root).ok();
                let scope = Some((self.root.clone(), owner));
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    let readable =
                        crate::commands::folder_groups::prepare_layout(connection, scope.as_ref())?;
                    if !readable {
                        return Ok(json!({"folders": [], "groups": []}));
                    }
                    let folders = crate::commands::folder_groups::enriched_folders(connection)?;
                    let groups = crate::commands::folder_groups::list_groups(connection)?;
                    Ok(json!({
                        "folders": folders.iter().map(|folder| json!({"id": folder.id, "name": folder.name, "group": folder.group_id})).collect::<Vec<_>>(),
                        "groups": groups.iter().map(|group| group.name.clone()).collect::<Vec<_>>(),
                    }))
                })
                .await
            }
            "folder_scan" => {
                // A Telegram folder scan for the signed-in account; the list of
                // channels is the controlled fixture.
                let owner = crate::workspace::current_owner(&self.root).ok();
                let scope = Some((self.root.clone(), owner));
                let folders: Vec<crate::models::FolderMetadata> = request["folders"]
                    .as_array()
                    .ok_or("Missing folders")?
                    .iter()
                    .map(|folder| crate::models::FolderMetadata {
                        id: folder["id"].as_i64().unwrap_or_default(),
                        parent_id: None,
                        name: folder["name"].as_str().unwrap_or_default().to_string(),
                        username: None,
                        is_public: false,
                        group_id: None,
                        display_order: 0,
                    })
                    .collect();
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    crate::commands::folder_groups::prepare_layout(connection, scope.as_ref())?;
                    crate::commands::folder_groups::get_enriched_folders_internal(
                        connection, folders,
                    )
                    .map(|folders| json!(folders.len()))
                })
                .await
            }
            "group_create" => {
                let name = text(&request, "name")?.to_string();
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    crate::commands::folder_groups::create_group(connection, &name, "#3B82F6")
                        .map(|id| json!(id))
                })
                .await
            }
            "folder_assign" => {
                let channel = request["folder"].as_i64().ok_or("Missing folder")?;
                let group = request["group"].as_i64().map(|group| group as i32);
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    crate::commands::folder_groups::assign_folder_to_group(
                        connection, channel, group,
                    )
                    .map(|()| json!(true))
                })
                .await
            }
            "folder_sign_out" => {
                // The folder-layout part of sign-out.
                let owner = crate::workspace::current_owner(&self.root).ok();
                let root = self.root.clone();
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    crate::folder_layout::deactivate(connection, &root, owner).map(|()| json!(true))
                })
                .await
            }
            "folder_rows" => {
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, |connection| {
                    let mut query = connection
                        .prepare("SELECT channel_id, name FROM folder_metadata ORDER BY channel_id")
                        .map_err(error)?;
                    let mut rows = Vec::new();
                    while let sqlite::State::Row = query.next().map_err(error)? {
                        rows.push(json!({
                            "id": query.read::<i64, _>(0).map_err(error)?,
                            "name": query.read::<String, _>(1).map_err(error)?,
                        }));
                    }
                    Ok(json!(rows))
                })
                .await
            }
            "seed_folder_row" => {
                let db = crate::db::init_db_at(&self.root)?;
                let id = request["id"].as_i64().ok_or("Missing id")?;
                let name = text(&request, "name")?.to_string();
                crate::db::with_connection(db, move |connection| {
                    let mut insert = connection
                        .prepare("INSERT INTO folder_metadata (channel_id, name, username, is_public, display_order, group_id) VALUES (?, ?, NULL, 0, 0, NULL)")
                        .map_err(error)?;
                    insert.bind((1, id)).map_err(error)?;
                    insert.bind((2, name.as_str())).map_err(error)?;
                    insert.next().map_err(error)?;
                    Ok(json!(true))
                })
                .await
            }
            _ => Err("Unknown folders E2E command".into()),
        }
    }

    async fn dispatch_diagnostics(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "staging_root" => {
                // The production staging directory rules, rooted in the fixture.
                let parent = child(&self.root, text(&request, "parent")?)?;
                std::fs::create_dir_all(&parent).map_err(error)?;
                let root = crate::temp_artifacts::staging_root_in(&parent).map_err(error)?;
                if let Some(seconds) = request["sweepOlderThanSeconds"].as_u64() {
                    crate::temp_artifacts::sweep_stale_staging_in(
                        &root,
                        std::time::Duration::from_secs(seconds),
                    );
                }
                Ok(json!({"name": root.file_name().and_then(|name| name.to_str())}))
            }
            "log_start" => {
                // The production logger writing into the fixture directory.
                crate::app_log::init();
                let path = crate::app_log::attach_file(&self.root.join("logs"))?;
                Ok(json!({"path": path.file_name().and_then(|name| name.to_str())}))
            }
            "log_emit" => {
                let message = text(&request, "message")?;
                match text(&request, "level")? {
                    "error" => log::error!("{message}"),
                    "warn" => log::warn!("{message}"),
                    "info" => log::info!("{message}"),
                    _ => return Err("Unknown log level".into()),
                }
                for _ in 1..request["repeat"].as_u64().unwrap_or(1) {
                    log::warn!("{message}");
                }
                log::logger().flush();
                Ok(json!(true))
            }
            "startup_failure_message" => {
                // The text of the startup-failure report for a real setup error.
                let log_file = crate::app_log::file_path();
                Ok(json!(crate::startup_failure::describe(
                    text(&request, "error")?,
                    log_file.as_deref(),
                )))
            }
            _ => Err("Unknown diagnostics E2E command".into()),
        }
    }

    async fn finish_video_upload(&mut self) -> Result<Value, String> {
        let journey = self
            .video_upload
            .take()
            .ok_or("No video upload is running")?;
        // Keep the sender alive while the production operation is awaiting I/O.
        let _cancel = journey.cancel;
        journey.task.await.map_err(error)?
    }

    /// Public fixed inputs are isolated to this native fixture process.
    async fn known_answer(&self, request: &Value) -> Result<Value, String> {
        use crypto::envelope::key_slot::SlotParameters;
        use crypto::envelope::key_slot::{wrap_dek_with_nonce, KeySlotContext};
        let uuid = [17; 16];
        let salt = [11; 16];
        let nonce = [13; 24];
        let dek = SecretKey::new([23; 32]);
        let master = SecretKey::new([7; 32]);
        let wrapping =
            crypto::kdf::derive_file_wrapping_key(&master, &uuid, &salt, 1, 0).map_err(error)?;
        let context = KeySlotContext {
            file_uuid: &uuid,
            format_version: 2,
        };
        let slot = wrap_dek_with_nonce(
            &context,
            &dek,
            &wrapping,
            SlotParameters {
                kind: 1,
                slot_id: 0,
                kdf_algorithm: 2,
                argon2_memory_kib: 0,
                argon2_iterations: 0,
                argon2_parallelism: 0,
                salt,
            },
            nonce,
        )
        .map_err(error)?;
        let metadata = crate::commands::fs::protected_metadata_bytes(
            "fixed-answer.bin",
            true,
            (request["syncPath"] == true).then_some("docs/2026/fixed-answer.bin"),
        )?;
        let mut session =
            EncryptionSession::new_with_keys(1_048_593, vec![slot], metadata, dek, uuid, [19; 16])
                .map_err(error)?;
        if request["continue"] == true {
            session = EncryptionSession::from_header(session.header_bytes.clone(), session.dek)
                .map_err(error)?;
        }
        let input = tokio::fs::File::open(self.root.join("fixed-answer.bin"))
            .await
            .map_err(error)?;
        let mut reader = EncryptingReader::new(input, session);
        let destination = child(&self.root, text(request, "destination")?)?;
        let mut output = tokio::fs::File::create(destination).await.map_err(error)?;
        let bytes = tokio::io::copy(&mut reader, &mut output)
            .await
            .map_err(error)?;
        output.sync_all().await.map_err(error)?;
        Ok(json!({"ciphertextBytes":bytes}))
    }

    /// Generate fixture ciphertext with production slot construction and encoding.
    async fn create_encrypted_fixture(&self, request: &Value) -> Result<Value, String> {
        let source = child(&self.root, text(request, "source")?)?;
        let destination = child(&self.root, text(request, "destination")?)?;
        let input = tokio::fs::File::open(source).await.map_err(error)?;
        let size = input.metadata().await.map_err(error)?.len();
        let vault_key = self.crypto.get_current_wrapping_key().map_err(error)?;
        let dek = SecretKey::new(crypto::random::random_key());
        let uuid = crypto::random::random_uuid();
        let slot = crate::commands::fs::vault_encryption_slot(&vault_key, &uuid, &dek)?;
        let session = EncryptionSession::new_with_keys(
            size,
            vec![slot],
            br#"{"schema_version":1,"original_name":"private-e2e-document.bin","mime_type":"application/octet-stream"}"#.to_vec().into(),
            dek,
            uuid,
            crypto::random::random_nonce_prefix(),
        )
        .map_err(error)?;
        let mut reader = EncryptingReader::new(input, session);
        let mut output = tokio::fs::File::create(destination).await.map_err(error)?;
        let bytes = tokio::io::copy(&mut reader, &mut output)
            .await
            .map_err(error)?;
        output.sync_all().await.map_err(error)?;
        Ok(json!({"ciphertextBytes":bytes}))
    }
    /// Read a fixture envelope to prove persisted vault material still decrypts it.
    /// This does not exercise Telegram download staging or final publication.
    async fn resumable(
        &self,
        request: &Value,
    ) -> Result<crate::resumable_upload::ResumableUpload, String> {
        let source = child(&self.root, text(request, "source")?)?;
        let variant = if request["protected"].as_bool().unwrap_or(false) {
            "protected:vault:true"
        } else {
            "plain"
        };
        Ok(crate::resumable_upload::ResumableUpload::new(
            &AccountGuard::open(&self.root, None)?,
            crate::resumable_upload::session_key(Some(UPLOAD_FOLDER), &source, variant),
            crate::resumable_upload::SourceFingerprint::of(&source).await?,
        ))
    }

    /// One attempt of a large upload through the production uploader, with the
    /// production envelope for a protected file. Only where the parts go is a
    /// stand-in.
    async fn upload_resumable(&self, request: &Value) -> Result<Value, String> {
        use crate::resumable_upload::UploadError;
        let source = child(&self.root, text(request, "source")?)?;
        let directory = child(&self.root, text(request, "sink")?)?;
        tokio::fs::create_dir_all(&directory).await.map_err(error)?;
        let sink = FixtureSink {
            directory,
            fail_at: request["failAtPart"]
                .as_i64()
                .and_then(|part| i32::try_from(part).ok()),
            saved: std::sync::Mutex::new(Vec::new()),
        };
        let sink = crate::resumable_upload::PacedSink {
            sink,
            traffic: crate::traffic::Traffic {
                network: self.network.clone(),
                account: AccountGuard::open(&self.root, None)?,
                direction: crate::traffic::Direction::Upload,
            },
        };
        let resumable = self.resumable(request).await?;
        let size = tokio::fs::metadata(&source).await.map_err(error)?.len();
        let plaintext = tokio::fs::File::open(&source).await.map_err(error)?;
        let mut continued_envelope = false;
        let outcome = if request["protected"].as_bool().unwrap_or(false) {
            let mode = request["protectionMode"].as_str().unwrap_or("vault");
            let vault_key = if mode == "passphrase" {
                None
            } else {
                Some(self.crypto.get_current_wrapping_key().map_err(error)?)
            };
            let passphrase = request["filePassphrase"]
                .as_str()
                .map(|value| crypto::secret::SecretBytes::from_slice(value.as_bytes()));
            let proof = resumable.source_proof(&source).await?;
            let mut stream = crate::commands::fs::protected_upload_stream_off_worker(
                plaintext,
                size,
                mode,
                vault_key.as_ref(),
                passphrase.as_ref(),
                crate::commands::fs::protected_metadata_bytes(
                    &source.to_string_lossy(),
                    true,
                    request["syncPath"].as_str(),
                )?,
                Some(proof),
            )
            .await?;
            // Simulate an editor replacing part 2 after validation but
            // before the encryption reader consumes the source.
            if request["editAfterPreparation"] == true {
                use std::io::{Seek, SeekFrom, Write};
                let mut editor = std::fs::File::options()
                    .write(true)
                    .open(&source)
                    .map_err(error)?;
                let modified = editor
                    .metadata()
                    .map_err(error)?
                    .modified()
                    .map_err(error)?;
                editor.seek(SeekFrom::Start(1_100_000)).map_err(error)?;
                editor.write_all(b"modified").map_err(error)?;
                editor.set_modified(modified).map_err(error)?;
            }
            continued_envelope = stream.continued;
            resumable
                .upload(
                    &sink,
                    &mut stream.reader,
                    stream.ciphertext_size,
                    &stream.remote_name,
                    stream.checkpoint.as_ref(),
                )
                .await
        } else {
            let mut plaintext = plaintext;
            resumable
                .upload(&sink, &mut plaintext, size, "synthetic-upload.bin", None)
                .await
        };
        let mut saved = sink
            .sink
            .saved
            .lock()
            .map_err(|_| "Fixture sink lock poisoned".to_string())?
            .clone();
        saved.sort_unstable();
        match outcome {
            Ok(parts) => {
                // Published: the application forgets the finished upload.
                if request["publish"].as_bool().unwrap_or(false) {
                    resumable.discard().await?;
                }
                Ok(json!({
                    "fileId": parts.file_id,
                    "totalParts": parts.total_parts,
                    "resumedParts": parts.resumed_parts,
                    "savedParts": saved,
                    "remoteName": parts.name,
                    "continuedEnvelope": continued_envelope,
                }))
            }
            Err(UploadError::Stale(reason)) => Ok(json!({"startsOver": reason})),
            Err(UploadError::Cancelled) => Ok(json!({"cancelled": true})),
            Err(UploadError::Failed(reason)) => Err(reason),
        }
    }

    async fn read_envelope(&self, request: &Value) -> Result<Value, String> {
        let source = child(&self.root, text(request, "source")?)?;
        let destination = child(&self.root, text(request, "destination")?)?;
        let bytes = tokio::fs::read(source).await.map_err(error)?;
        let header = EnvelopeHeader::parse(&bytes).map_err(error)?;
        let passphrase = if let Some(token) = request["promptToken"].as_u64() {
            Some(self.crypto.consume_prompt_secret(token).map_err(error)?)
        } else {
            request["filePassphrase"]
                .as_str()
                .map(|value| crypto::secret::SecretBytes::from_slice(value.as_bytes()))
        };
        let key = if passphrase.is_some() {
            self.crypto.get_current_wrapping_key().ok()
        } else {
            Some(self.crypto.get_current_wrapping_key().map_err(error)?)
        };
        let (mut decoder, _) = crate::commands::fs::initialize_tdenc2_decryptor_off_worker(
            &bytes[..header.core.header_length as usize],
            key.as_ref(),
            passphrase.as_ref(),
        )
        .await?;
        let mut plaintext = Vec::new();
        for chunk in bytes[header.core.header_length as usize..].chunks(8191) {
            plaintext.extend_from_slice(&decoder.feed(chunk).map_err(error)?);
        }
        decoder.finish().map_err(error)?;
        tokio::fs::write(destination, &plaintext)
            .await
            .map_err(error)?;
        Ok(json!({"plaintextBytes":plaintext.len()}))
    }
}

pub async fn run() -> Result<(), String> {
    let root = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("Explicit private fixture directory required")?,
    )
    .canonicalize()
    .map_err(error)?;
    if std::fs::read_to_string(root.join(".native-e2e-fixture")).map_err(error)?
        != "telegram-drive-synthetic-e2e\n"
    {
        return Err("Refusing to access a non-fixture directory".into());
    }
    let initial_network = crate::vpn_optimizer::load_network_config_at(
        &root.join("network_settings.json"),
        &FixtureProxySecret(root.join("proxy-credential")),
    );
    let mut driver = Driver {
        sync_app: None,
        transfer_retry: None,
        split_uploads: HashMap::new(),
        split_upload_history: HashMap::new(),
        video_upload: None,
        notifications: None,
        proxy_update_task: None,
        reader_tasks: Vec::new(),
        network: Arc::new(crate::vpn_optimizer::NetworkConfig::new_with_config(
            initial_network,
        )),
        bandwidth: Arc::new(crate::bandwidth::BandwidthManager::at(&root)),
        bandwidth_hold: None,
        crypto: CryptoState::new(Box::new(FileVault::new(root.join("crypto.vault")))),
        vault_tasks: HashMap::new(),
        root,
        guard: None,
        planned_sync: None,
        servers: Vec::new(),
        retained_sessions: Vec::new(),
        webdav_filesystems: Vec::new(),
        archive_resources: Default::default(),
        archive_batch: None,
        pending_archive: None,
        archive_task: None,
        archive_continue: None,
        asset_downloads: Arc::new(AtomicU64::new(0)),
        asset_task: None,
        native_preview: None,
        search_task: None,
        search_index: None,
        legacy_pin_task: None,
        inventory_task: None,
        publication_task: None,
        publication_continue: None,
        inventories: Arc::new(crate::file_inventory::InventoryCache::default()),
        raw_inventory: Default::default(),
        inventory_history: Arc::new(AtomicU64::new(0)),
        inventory_calls: Arc::new(AtomicU64::new(0)),
        inventory_lookups: Arc::new(AtomicU64::new(0)),
        inventory_lookup_times: Arc::new(std::sync::Mutex::new(Vec::new())),
        store_task: None,
        store_continue: None,
        scan_peers: Arc::new(RwLock::new(HashMap::new())),
        scan_task: None,
        scan_continue: None,
    };
    println!("{}", json!({"ready":true}));
    std::io::stdout().flush().map_err(error)?;
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.map_err(error)?).map_err(error)?;
        if request["command"] == "shutdown" {
            break;
        }
        let response = match on_heap(|| driver.dispatch(request)).await {
            Ok(value) => json!({"ok":true,"value":value}),
            Err(message) => json!({"ok":false,"error":message}),
        };
        println!("{response}");
        std::io::stdout().flush().map_err(error)?;
    }
    driver.finish_split_uploads().await;
    if let Some(app) = &driver.sync_app {
        app.state::<SyncEngine>().shutdown_and_wait().await?;
    }
    for (handle, task) in driver.servers {
        handle.stop(true).await;
        task.await.map_err(error)?.map_err(error)?;
    }
    Ok(())
}

fn produced_fixture_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err("Produced fixture path must remain inside the private root".into());
    }
    let path = root.join(path);
    if !path.canonicalize().map_err(error)?.starts_with(root) {
        return Err("Produced fixture path escaped its root".into());
    }
    Ok(path)
}

fn heic_fixture_tools(root: &Path, request: &Value) -> Result<crate::heic::Tools, String> {
    match request["heicTools"].as_str() {
        Some("sips") => Ok(crate::heic::Tools {
            sips: Some(PathBuf::from("/usr/bin/sips")),
            ffmpeg: vec![],
            ..Default::default()
        }),
        Some("ffmpeg") => Ok(crate::heic::Tools {
            sips: None,
            ffmpeg: vec![PathBuf::from("/usr/local/bin/ffmpeg")],
            ..Default::default()
        }),
        Some("missing") => Ok(crate::heic::Tools::default()),
        _ => {
            let name = if cfg!(windows) {
                "heic-helper.exe"
            } else {
                "heic-helper"
            };
            let helper = root.join(name);
            if !helper.exists() {
                let executable =
                    std::env::current_exe()
                        .map_err(error)?
                        .with_file_name(if cfg!(windows) {
                            "native-e2e-heic-helper.exe"
                        } else {
                            "native-e2e-heic-helper"
                        });
                if std::fs::hard_link(&executable, &helper).is_err() {
                    std::fs::copy(executable, &helper).map_err(error)?;
                }
            }
            // Prepare synthetic JPEG payloads outside the conversion clock. The small
            // helper only copies them; real HEIF decoding remains a separate boundary.
            let frame = root.join("heic-frame.jpg");
            let bytes = if frame.is_file() {
                std::fs::read(frame).map_err(error)?
            } else {
                include_bytes!("../test-support/fixtures/heic/tiled-12mp-reference.jpg").to_vec()
            };
            let dimensions = image::ImageReader::new(std::io::Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(error)?
                .into_dimensions()
                .map_err(error)?;
            let maximum = if request["thumbnail"].as_bool().unwrap_or(false) {
                (480, 360)
            } else {
                (4096, 4096)
            };
            let scale = (f64::from(maximum.0) / f64::from(dimensions.0))
                .min(f64::from(maximum.1) / f64::from(dimensions.1))
                .min(1.0);
            let expected = (
                (f64::from(dimensions.0) * scale).round() as u32,
                (f64::from(dimensions.1) * scale).round() as u32,
            );
            let path = root.join(format!("heic-payload-{}x{}.jpg", expected.0, expected.1));
            let tile = std::fs::read_to_string(root.join("heic-mode"))
                .is_ok_and(|value| value.trim() == "tile");
            if tile {
                let image = image::load_from_memory(&bytes).map_err(error)?;
                image
                    .crop_imm(0, 0, 512.min(image.width()), 512.min(image.height()))
                    .save_with_format(root.join("heic-payload-tile.jpg"), image::ImageFormat::Jpeg)
                    .map_err(error)?;
            } else if expected == dimensions {
                std::fs::write(path, &bytes).map_err(error)?;
            } else {
                image::load_from_memory(&bytes)
                    .map_err(error)?
                    .thumbnail(expected.0, expected.1)
                    .save_with_format(path, image::ImageFormat::Jpeg)
                    .map_err(error)?;
            }
            Ok(crate::heic::Tools {
                sips: None,
                ffmpeg: vec![helper],
                fixture: Some(crate::process_budget::FixtureClock {
                    ready: root.join(format!("heic-conversion-{}.ready", uuid::Uuid::new_v4())),
                    delay_ms: request["fixtureReadyDelayMs"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(5000),
                    duration: Duration::from_millis(
                        request["fixtureDeadlineMs"]
                            .as_u64()
                            .unwrap_or(120_000)
                            .clamp(100, 120_000),
                    ),
                    monitor_loss: match request["fixtureMonitorLoss"].as_str() {
                        Some("before-completion") => {
                            Some(crate::process_budget::FixtureMonitorLoss::BeforeCompletion)
                        }
                        Some("after-completion") => {
                            Some(crate::process_budget::FixtureMonitorLoss::AfterCompletion)
                        }
                        _ => None,
                    },
                    exit_delay_ms: request["fixtureExitDelayMs"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(1000),
                    exit_failure: request["fixtureExitFailure"].as_bool().unwrap_or(false),
                    sample_gate: (request["fixtureSampleGate"] == true).then(|| {
                        (
                            root.join("heic-sample.started"),
                            root.join("heic-sample.release"),
                        )
                    }),
                }),
            })
        }
    }
}
