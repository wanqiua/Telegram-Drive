//! One account-bound VOD HLS entry for independently playable source videos.
//! Source MP4 indexes and requested keyframe spans are read through HTTP Range;
//! neither a complete source part nor the complete movie is downloaded first.
use crate::workspace::AccountGuard;
use actix_web::{web, HttpRequest, HttpResponse};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::Manager;
use tokio::{
    io::AsyncReadExt,
    sync::{Notify, Semaphore},
};

mod source;
mod transport;

const SESSION_LIMIT: usize = 4;
// Four sessions together retain at most 128 MiB of finished transport data.
const CACHE_BYTES: u64 = 32 * 1024 * 1024;
const SEGMENT_BYTES: usize = 32 * 1024 * 1024;
const SESSION_IDLE: Duration = Duration::from_secs(300);
static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<Session>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static REMUX: Semaphore = Semaphore::const_new(2);
static PREFETCH: Semaphore = Semaphore::const_new(1);
#[derive(Clone, Hash, PartialEq, Eq)]
struct EpochKey {
    root: PathBuf,
    owner: i64,
    generation: u64,
    folder: Option<i64>,
    message: Option<i32>,
}
static EPOCHS: LazyLock<Mutex<HashMap<EpochKey, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
struct OpenFence {
    snapshot: Vec<(EpochKey, u64)>,
    deadline: tokio::time::Instant,
}
impl OpenFence {
    fn capture(
        account: &AccountGuard,
        folder: Option<i64>,
        messages: &[i32],
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut epochs = EPOCHS.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        epochs.retain(|key, _| {
            key.root != account.root
                || key.owner != account.owner
                || key.generation == account.generation()
        });
        let mut keys = vec![EpochKey {
            root: account.root.clone(),
            owner: account.owner,
            generation: account.generation(),
            folder: None,
            message: None,
        }];
        keys.extend(messages.iter().map(|message| EpochKey {
            root: account.root.clone(),
            owner: account.owner,
            generation: account.generation(),
            folder,
            message: Some(*message),
        }));
        let snapshot = keys
            .into_iter()
            .map(|key| {
                let epoch = *epochs.entry(key.clone()).or_default();
                (key, epoch)
            })
            .collect();
        Ok(Self {
            snapshot,
            deadline: tokio::time::Instant::now() + timeout,
        })
    }
    fn validate(&self, epochs: &HashMap<EpochKey, u64>) -> Result<(), String> {
        if self
            .snapshot
            .iter()
            .any(|(key, value)| epochs.get(key) != Some(value))
        {
            return Err("MEDIA_HLS_CACHE_CLEARED".into());
        }
        Ok(())
    }
}
struct SourceTicket(Option<String>);
impl Drop for SourceTicket {
    fn drop(&mut self) {
        if let Some(token) = &self.0 {
            crate::media_access::revoke(token);
        }
    }
}

#[derive(Clone, serde::Serialize)]
pub(crate) struct MediaHlsInfo {
    pub session_id: String,
    pub playlist_url: String,
    pub duration_secs: f64,
    pub part_offsets: Vec<f64>,
    pub part_durations: Vec<f64>,
}
#[derive(Clone)]
struct Segment {
    part: usize,
    start: f64,
    duration: f64,
}
#[derive(Default)]
struct Cache {
    entries: HashMap<usize, Arc<Vec<u8>>>,
    order: VecDeque<usize>,
    bytes: u64,
}
struct Session {
    id: String,
    token: String,
    account: AccountGuard,
    source_token: Option<String>,
    sources: Vec<String>,
    source_ends: Vec<u64>,
    source_sizes: Vec<u64>,
    base_url: String,
    message_ids: Vec<i32>,
    folder: Option<i64>,
    reader_token: String,
    http: reqwest::Client,
    segments: Vec<Segment>,
    ffmpeg: PathBuf,
    stopped: AtomicBool,
    cancel: Notify,
    last_used: Mutex<Instant>,
    cache: Mutex<Cache>,
    locks: Vec<tokio::sync::Mutex<()>>,
    remuxes: AtomicU64,
    next_generation: AtomicU64,
    #[cfg(feature = "native-e2e")]
    processes: Mutex<Vec<serde_json::Value>>,
}
impl Session {
    fn validate(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MEDIA_HLS_CLOSED".into());
        }
        self.account.validate()
    }
    async fn cancelled(&self) {
        let notified = self.cancel.notified();
        if !self.stopped.load(Ordering::Acquire) {
            notified.await;
        }
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel.notify_waiters();
        if let Some(token) = &self.source_token {
            crate::media_access::revoke(token);
        }
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Cache::default();
        }
    }
    fn cached(&self, index: usize) -> Option<Arc<Vec<u8>>> {
        let mut cache = self.cache.lock().ok()?;
        let bytes = cache.entries.get(&index)?.clone();
        cache.order.retain(|id| *id != index);
        cache.order.push_back(index);
        Some(bytes)
    }
    fn remember(&self, index: usize, bytes: Vec<u8>) -> Result<Arc<Vec<u8>>, String> {
        self.validate()?;
        let bytes = Arc::new(bytes);
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| "MEDIA_HLS_CACHE_UNAVAILABLE")?;
        // A close between validation and locking must not republish data.
        if self.stopped.load(Ordering::Acquire) {
            return Err("MEDIA_HLS_CLOSED".into());
        }
        while cache.bytes + bytes.len() as u64 > CACHE_BYTES {
            let Some(oldest) = cache.order.pop_front() else {
                break;
            };
            if let Some(old) = cache.entries.remove(&oldest) {
                cache.bytes -= old.len() as u64;
            }
        }
        cache.bytes += bytes.len() as u64;
        cache.entries.insert(index, bytes.clone());
        cache.order.push_back(index);
        Ok(bytes)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Shared by the native IPC, selected external players and native HTTP journeys.
#[cfg(feature = "native-e2e")]
pub(crate) async fn open_sources(
    account: AccountGuard,
    sources: Vec<String>,
    ffmpeg: PathBuf,
    base_url: String,
    source_token: Option<String>,
    message_ids: Vec<i32>,
    folder: Option<i64>,
) -> Result<MediaHlsInfo, String> {
    let mut ticket = SourceTicket(source_token);
    let fence = OpenFence::capture(&account, folder, &message_ids, Duration::from_secs(15))?;
    open_fenced(
        account,
        sources,
        ffmpeg,
        base_url,
        ticket.0.take(),
        (message_ids, folder),
        fence,
    )
    .await
}
async fn open_fenced(
    account: AccountGuard,
    sources: Vec<String>,
    ffmpeg: PathBuf,
    base_url: String,
    source_token: Option<String>,
    selection: (Vec<i32>, Option<i64>),
    fence: OpenFence,
) -> Result<MediaHlsInfo, String> {
    let mut ticket = SourceTicket(source_token);
    let deadline = fence.deadline;
    let result = tokio::time::timeout_at(
        deadline,
        open_sources_inner(
            account,
            sources,
            ffmpeg,
            base_url,
            ticket.0.clone(),
            selection,
            fence,
        ),
    )
    .await
    .map_err(|_| "MEDIA_HLS_OPEN_TIMEOUT")?;
    if result.is_ok() {
        ticket.0 = None;
    }
    result
}
async fn open_sources_inner(
    account: AccountGuard,
    sources: Vec<String>,
    ffmpeg: PathBuf,
    base_url: String,
    source_token: Option<String>,
    selection: (Vec<i32>, Option<i64>),
    fence: OpenFence,
) -> Result<MediaHlsInfo, String> {
    let (message_ids, folder) = selection;
    account.validate()?;
    if sources.is_empty() || sources.len() > 128 {
        return Err("MEDIA_HLS_INVALID_SELECTION".into());
    }
    {
        let sessions = SESSIONS.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        if sessions.len() >= SESSION_LIMIT {
            return Err("MEDIA_HLS_BUSY".into());
        }
    }
    let mut part_offsets = Vec::with_capacity(sources.len());
    let mut part_durations = Vec::with_capacity(sources.len());
    let mut source_ends = Vec::with_capacity(sources.len());
    let mut source_sizes = Vec::with_capacity(sources.len());
    let mut segments = Vec::new();
    let mut duration = 0.0;
    for (part, url) in sources.iter().enumerate() {
        let index = source::index(&account, url).await?;
        part_offsets.push(duration);
        part_durations.push(index.duration);
        source_ends.push(index.content_end);
        source_sizes.push(index.total_size);
        duration += index.duration;
        for pair in index.boundaries.windows(2) {
            segments.push(Segment {
                part,
                start: pair[0],
                duration: pair[1] - pair[0],
            });
        }
    }
    account.validate()?;
    if segments.len() > 32_000 {
        return Err("MEDIA_HLS_INDEX_TOO_LARGE".into());
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "MEDIA_HLS_SOURCE_UNAVAILABLE")?;
    let locks = (0..segments.len())
        .map(|_| tokio::sync::Mutex::new(()))
        .collect();
    let session = Arc::new(Session {
        id: id.clone(),
        token: token.clone(),
        account,
        source_token,
        sources,
        source_ends,
        source_sizes,
        base_url: base_url.clone(),
        message_ids,
        folder,
        reader_token: uuid::Uuid::new_v4().simple().to_string(),
        http,
        segments,
        ffmpeg,
        stopped: AtomicBool::new(false),
        cancel: Notify::new(),
        last_used: Mutex::new(Instant::now()),
        cache: Mutex::new(Cache::default()),
        locks,
        remuxes: AtomicU64::new(0),
        next_generation: AtomicU64::new(0),
        #[cfg(feature = "native-e2e")]
        processes: Mutex::new(Vec::new()),
    });
    {
        let epochs = EPOCHS.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        fence.validate(&epochs)?;
        let mut sessions = SESSIONS.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        if sessions.len() >= SESSION_LIMIT {
            return Err("MEDIA_HLS_BUSY".into());
        }
        sessions.insert(id.clone(), session.clone());
    }
    let watched = Arc::downgrade(&session);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(session) = watched.upgrade() else {
                break;
            };
            let expired = session
                .last_used
                .lock()
                .map_or(true, |last| last.elapsed() >= SESSION_IDLE);
            if session.validate().is_err() || expired {
                close(&session.id);
                break;
            }
        }
    });
    Ok(MediaHlsInfo {
        session_id: id.clone(),
        playlist_url: format!("{base_url}/media-hls/{id}/index.m3u8?token={token}"),
        duration_secs: duration,
        part_offsets,
        part_durations,
    })
}

pub(crate) async fn open_remote(
    app: &tauri::AppHandle,
    account: AccountGuard,
    folder: Option<i64>,
    messages: Vec<i32>,
) -> Result<MediaHlsInfo, String> {
    let extra_secs = (messages.len().saturating_sub(1) as u64)
        .saturating_mul(10)
        .min(45);
    let fence = OpenFence::capture(
        &account,
        folder,
        &messages,
        Duration::from_secs(15 + extra_secs),
    )?;
    let deadline = fence.deadline;
    tokio::time::timeout_at(
        deadline,
        open_remote_inner(app, account, folder, messages, fence),
    )
    .await
    .map_err(|_| "MEDIA_HLS_OPEN_TIMEOUT")?
}
async fn open_remote_inner(
    app: &tauri::AppHandle,
    account: AccountGuard,
    folder: Option<i64>,
    messages: Vec<i32>,
    fence: OpenFence,
) -> Result<MediaHlsInfo, String> {
    if messages.is_empty()
        || messages.len() > 128
        || messages.iter().any(|id| *id <= 0)
        || messages
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != messages.len()
    {
        return Err("MEDIA_HLS_INVALID_SELECTION".into());
    }
    #[cfg(feature = "native-e2e")]
    if let Some((sources, ffmpeg, base)) =
        crate::native_e2e::media_hls::remote(&account, folder, &messages)
    {
        return open_fenced(
            account,
            sources,
            ffmpeg,
            base,
            None,
            (messages, folder),
            fence,
        )
        .await;
    }
    // Exact source identities must pass the existing plaintext-media policy
    // before they can be inspected or handed to a helper process.
    let state = app.state::<crate::commands::TelegramState>();
    let mut documents = HashMap::new();
    for message in &messages {
        let (_, media) =
            crate::commands::video_metadata::plain_video(&state, &account, folder, *message)
                .await?
                .ok_or("MEDIA_HLS_SOURCE_UNAVAILABLE")?;
        let grammers_client::types::Media::Document(document) = media else {
            return Err("MEDIA_HLS_CODEC_UNSUPPORTED".into());
        };
        documents.insert(*message, document.id());
    }
    let ffmpeg = crate::transcode::detect_ffmpeg(app)
        .await
        .ok_or("MEDIA_HLS_FFMPEG_UNAVAILABLE")?;
    let token =
        crate::media_access::issue_internal(account.clone(), folder, &messages, Some(documents))?;
    let mut ticket = SourceTicket(Some(token.clone()));
    let base = crate::stream_base_url();
    let sources = messages
        .iter()
        .map(|message| {
            format!(
                "{base}/stream/{}/{message}?token={token}",
                folder.map_or_else(|| "home".into(), |folder| folder.to_string())
            )
        })
        .collect();
    let result = open_fenced(
        account,
        sources,
        ffmpeg,
        base,
        Some(token.clone()),
        (messages, folder),
        fence,
    )
    .await;
    if result.is_ok() {
        ticket.0 = None;
    }
    result
}

#[tauri::command]
pub(crate) async fn cmd_media_hls_open(
    app: tauri::AppHandle,
    owner_id: String,
    folder_id: Option<i64>,
    message_ids: Vec<i32>,
    durations: Option<Vec<f64>>,
) -> Result<MediaHlsInfo, String> {
    // Durations supplied by the frontend are hints only; the manifest uses
    // the checked source sample tables, never untrusted rounded display data.
    let _ = durations;
    let account = if let Some(account) = crate::workspace::operation_account()? {
        if account.owner.to_string() != owner_id {
            return Err("ACCOUNT_CHANGED".into());
        }
        account
    } else {
        AccountGuard::open(
            &app.path()
                .app_data_dir()
                .map_err(|error| error.to_string())?,
            Some(&owner_id),
        )?
    };
    open_remote(&app, account, folder_id, message_ids).await
}
pub(crate) fn close(id: &str) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        if let Some(session) = sessions.remove(id) {
            session.stop();
        }
    }
}
pub(crate) fn revoke_source(token: &str) {
    let ids: Vec<_> = SESSIONS
        .lock()
        .map(|sessions| {
            sessions
                .values()
                .filter(|session| session.source_token.as_deref() == Some(token))
                .map(|session| session.id.clone())
                .collect()
        })
        .unwrap_or_default();
    for id in ids {
        close(&id);
    }
}
#[tauri::command]
pub(crate) async fn cmd_media_hls_close(session_id: String) {
    close_wait(&session_id).await;
}
pub(crate) async fn close_wait(id: &str) {
    let selected = SESSIONS
        .lock()
        .ok()
        .and_then(|mut sessions| sessions.remove(id));
    if let Some(session) = selected {
        session.stop();
        for lock in &session.locks {
            let _guard = lock.lock().await;
        }
    }
}

/// Cache clearing fences selected sessions and reaps active remux helpers.
pub(crate) async fn clear_account(
    account: &AccountGuard,
    file_key: Option<&str>,
) -> Result<(), String> {
    account.validate()?;
    let selected = {
        let mut epochs = EPOCHS.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        for (key, epoch) in epochs.iter_mut() {
            if key.root == account.root
                && key.owner == account.owner
                && key.generation == account.generation()
                && match file_key {
                    None => key.message.is_none(),
                    Some(file_key) => key.message.is_some_and(|id| {
                        file_key == format!("{}_{}_{}", account.owner, key.folder.unwrap_or(0), id)
                    }),
                }
            {
                *epoch = epoch.wrapping_add(1);
            }
        }
        let selected: Vec<_> = SESSIONS
            .lock()
            .map_err(|_| "MEDIA_HLS_BUSY")?
            .values()
            .filter(|session| {
                session.account.same_session(account)
                    && file_key.is_none_or(|key| {
                        session.message_ids.iter().any(|id| {
                            key == format!(
                                "{}_{}_{}",
                                account.owner,
                                session.folder.unwrap_or(0),
                                id
                            )
                        })
                    })
            })
            .cloned()
            .collect();
        selected
    };
    for session in &selected {
        close(&session.id);
    }
    for session in selected {
        for lock in &session.locks {
            let _guard = lock.lock().await;
        }
    }
    account.validate()
}

#[derive(serde::Deserialize)]
struct Access {
    token: Option<String>,
}
fn authorized(id: &str, token: Option<&str>) -> Result<Arc<Session>, actix_web::http::StatusCode> {
    let session = SESSIONS
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(id).cloned())
        .ok_or(actix_web::http::StatusCode::NOT_FOUND)?;
    if session.validate().is_err() {
        close(id);
        return Err(actix_web::http::StatusCode::NOT_FOUND);
    }
    if !token.is_some_and(|token| {
        constant_time_eq::constant_time_eq(token.as_bytes(), session.token.as_bytes())
    }) {
        return Err(actix_web::http::StatusCode::FORBIDDEN);
    }
    if let Ok(mut last) = session.last_used.lock() {
        *last = Instant::now();
    }
    Ok(session)
}
fn playlist(session: &Session) -> String {
    let target = session
        .segments
        .iter()
        .map(|segment| segment.duration.ceil() as u64)
        .max()
        .unwrap_or(4);
    let mut body = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let mut part = 0;
    for (index, segment) in session.segments.iter().enumerate() {
        if segment.part != part {
            body.push_str("#EXT-X-DISCONTINUITY\n");
            part = segment.part;
        }
        body.push_str(&format!(
            "#EXTINF:{:.6},\nsegment-{index}.ts?token={}\n",
            segment.duration, session.token
        ));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    body
}
#[actix_web::route("/media-hls/{id}/index.m3u8", method = "GET", method = "HEAD")]
async fn serve_playlist(
    req: HttpRequest,
    id: web::Path<String>,
    access: web::Query<Access>,
) -> HttpResponse {
    let session = match authorized(&id, access.token.as_deref()) {
        Ok(session) => session,
        Err(status) => return HttpResponse::build(status).finish(),
    };
    let body = playlist(&session);
    let mut response = HttpResponse::Ok();
    response
        .insert_header(("Cache-Control", "private, no-store"))
        .insert_header(("X-Content-Type-Options", "nosniff"))
        .content_type("application/vnd.apple.mpegurl");
    if req.method() == actix_web::http::Method::HEAD {
        response.body(actix_web::body::SizedStream::new(
            body.len() as u64,
            futures::stream::empty::<Result<web::Bytes, actix_web::Error>>(),
        ))
    } else {
        response.body(body)
    }
}

async fn read_limited<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut block = [0u8; 16_384];
    loop {
        let count = reader
            .read(&mut block)
            .await
            .map_err(|_| "MEDIA_HLS_REMUX_FAILED")?;
        if count == 0 {
            break;
        }
        if bytes.len() + count > limit {
            return Err("MEDIA_HLS_SEGMENT_TOO_LARGE".into());
        }
        bytes.extend_from_slice(&block[..count]);
    }
    Ok(bytes)
}
async fn prepare(
    session: &Arc<Session>,
    index: usize,
    prefetch: bool,
) -> Result<Arc<Vec<u8>>, String> {
    session.validate()?;
    if let Some(bytes) = session.cached(index) {
        return Ok(bytes);
    }
    let lock = session
        .locks
        .get(index)
        .ok_or("MEDIA_HLS_SEGMENT_NOT_FOUND")?;
    let _lock = tokio::select! {
        biased; _ = session.cancelled() => return Err("MEDIA_HLS_CLOSED".into()),
        _ = session.account.replaced() => return Err("ACCOUNT_CHANGED".into()),
        lock = lock.lock() => lock,
    };
    if let Some(bytes) = session.cached(index) {
        return Ok(bytes);
    }
    let _prefetch = if prefetch {
        Some(PREFETCH.try_acquire().map_err(|_| "MEDIA_HLS_BUSY")?)
    } else {
        None
    };
    let _permit = if prefetch {
        if REMUX.available_permits() < 2 {
            return Err("MEDIA_HLS_BUSY".into());
        }
        REMUX.try_acquire().map_err(|_| "MEDIA_HLS_BUSY")?
    } else {
        tokio::select! {
            biased; _ = session.cancelled() => return Err("MEDIA_HLS_CLOSED".into()),
            _ = session.account.replaced() => return Err("ACCOUNT_CHANGED".into()),
            permit = REMUX.acquire() => permit.map_err(|_| "MEDIA_HLS_BUSY")?,
        }
    };
    session.validate()?;
    let segment = &session.segments[index];
    let mut command = tokio::process::Command::new(&session.ffmpeg);
    command
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-rw_timeout",
            "15000000",
            "-ss",
        ])
        .arg(format!("{:.6}", segment.start))
        .args([
            "-probesize",
            "1048576",
            "-analyzeduration",
            "1000000",
            "-end_offset",
        ])
        .arg(session.source_ends[segment.part].to_string())
        .args(["-i"])
        .arg(format!(
            "{}/media-hls/{}/source-{}.mp4?reader={}",
            session.base_url, session.id, segment.part, session.reader_token
        ))
        .args(["-to"])
        .arg(format!("{:.6}", segment.start + segment.duration))
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-sn",
            "-dn",
            "-c",
            "copy",
            "-copyts",
            "-start_at_zero",
            "-avoid_negative_ts",
            "disabled",
            "-mpegts_copyts",
            "1",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-pes_payload_size",
            "0",
        ])
        .args(["-f", "mpegts", "pipe:1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::process_util::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|_| "MEDIA_HLS_FFMPEG_UNAVAILABLE")?;
    #[cfg(feature = "native-e2e")]
    let observation = {
        let mut processes = session.processes.lock().map_err(|_| "MEDIA_HLS_BUSY")?;
        let event = processes.len();
        processes.push(
            serde_json::json!({"pid":child.id(),"index":index,"finished":false,"cancelled":false}),
        );
        event
    };
    session.remuxes.fetch_add(1, Ordering::Relaxed);
    let stdout = child.stdout.take().ok_or("MEDIA_HLS_REMUX_FAILED")?;
    let stderr = child.stderr.take().ok_or("MEDIA_HLS_REMUX_FAILED")?;
    let mut work = Box::pin(async {
        let (bytes, errors, status) = tokio::join!(
            read_limited(stdout, SEGMENT_BYTES),
            read_limited(stderr, 65_536),
            child.wait()
        );
        let bytes = bytes?;
        let _ = errors?;
        if !status.map_err(|_| "MEDIA_HLS_REMUX_FAILED")?.success()
            || bytes.is_empty()
            || bytes[0] != 0x47
        {
            return Err("MEDIA_HLS_REMUX_FAILED".into());
        }
        Ok(bytes)
    });
    let result: Result<Vec<u8>, String> = tokio::select! {
        biased; _ = session.cancelled() => Err("MEDIA_HLS_CLOSED".into()),
        _ = session.account.replaced() => Err("ACCOUNT_CHANGED".into()),
        _ = tokio::time::sleep(Duration::from_secs(30)) => Err("MEDIA_HLS_REMUX_TIMEOUT".into()),
        result = &mut work => result,
    };
    drop(work);
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    #[cfg(feature = "native-e2e")]
    if let Ok(mut processes) = session.processes.lock() {
        processes[observation]["finished"] = serde_json::json!(true);
        processes[observation]["cancelled"] = serde_json::json!(result.is_err());
    }
    session.remember(
        index,
        transport::trim(result?, segment.start, segment.start + segment.duration)?,
    )
}
#[actix_web::route("/media-hls/{id}/segment-{index}.ts", method = "GET", method = "HEAD")]
async fn serve_segment(
    req: HttpRequest,
    path: web::Path<(String, usize)>,
    access: web::Query<Access>,
) -> HttpResponse {
    let (id, index) = path.into_inner();
    let session = match authorized(&id, access.token.as_deref()) {
        Ok(session) => session,
        Err(status) => return HttpResponse::build(status).finish(),
    };
    if index >= session.segments.len() {
        return HttpResponse::NotFound().finish();
    }
    let bytes = match prepare(&session, index, false).await {
        Ok(bytes) => bytes,
        Err(error) if error.starts_with("ACCOUNT_") || error == "MEDIA_HLS_CLOSED" => {
            return HttpResponse::NotFound().finish()
        }
        Err(error) => {
            log::warn!("Logical media HLS preparation failed: {error}");
            return HttpResponse::ServiceUnavailable().body(error);
        }
    };
    if session.validate().is_err() {
        return HttpResponse::NotFound().finish();
    }
    let generation = session.next_generation.fetch_add(1, Ordering::AcqRel) + 1;
    if req.method() != actix_web::http::Method::HEAD && index + 1 < session.segments.len() {
        let next = session.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if next.next_generation.load(Ordering::Acquire) == generation {
                let _ = prepare(&next, index + 1, true).await;
            }
        });
    }
    let mut response = HttpResponse::Ok();
    response
        .insert_header(("Cache-Control", "private, no-store"))
        .insert_header(("X-Content-Type-Options", "nosniff"))
        .content_type("video/mp2t");
    if req.method() == actix_web::http::Method::HEAD {
        response.body(actix_web::body::SizedStream::new(
            bytes.len() as u64,
            futures::stream::empty::<Result<web::Bytes, actix_web::Error>>(),
        ))
    } else {
        response.body(web::Bytes::copy_from_slice(&bytes))
    }
}
#[derive(serde::Deserialize)]
struct ReaderAccess {
    reader: Option<String>,
}
/// FFmpeg receives bounded HTTP windows. An open-ended helper GET cannot
/// drain a multi-gigabyte Telegram source while probing a four-second span.
#[actix_web::route("/media-hls/{id}/source-{part}.mp4", method = "GET", method = "HEAD")]
async fn serve_source(
    req: HttpRequest,
    path: web::Path<(String, usize)>,
    access: web::Query<ReaderAccess>,
) -> HttpResponse {
    let (id, part) = path.into_inner();
    let Some(session) = SESSIONS
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(&id).cloned())
    else {
        return HttpResponse::NotFound().finish();
    };
    if session.validate().is_err() {
        return HttpResponse::NotFound().finish();
    }
    if !access.reader.as_deref().is_some_and(|token| {
        constant_time_eq::constant_time_eq(token.as_bytes(), session.reader_token.as_bytes())
    }) {
        return HttpResponse::Forbidden().finish();
    }
    let Some(size) = session.source_sizes.get(part).copied() else {
        return HttpResponse::NotFound().finish();
    };
    if req.method() == actix_web::http::Method::HEAD {
        return HttpResponse::Ok()
            .insert_header(("Accept-Ranges", "bytes"))
            .body(actix_web::body::SizedStream::new(
                size,
                futures::stream::empty::<Result<web::Bytes, actix_web::Error>>(),
            ));
    }
    let range = req
        .headers()
        .get(actix_web::http::header::RANGE)
        .and_then(|range| range.to_str().ok())
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'));
    let selected = match range {
        None => Some((0, size - 1)),
        Some(("", suffix)) => suffix
            .parse::<u64>()
            .ok()
            .filter(|suffix| *suffix > 0)
            .map(|suffix| (size.saturating_sub(suffix), size - 1)),
        Some((start, end)) => start
            .parse::<u64>()
            .ok()
            .filter(|start| *start < size)
            .and_then(|start| {
                if end.is_empty() {
                    Some((start, size - 1))
                } else {
                    end.parse::<u64>()
                        .ok()
                        .filter(|end| *end >= start)
                        .map(|end| (start, end.min(size - 1)))
                }
            }),
    };
    let Some((start, end)) = selected else {
        return HttpResponse::RangeNotSatisfiable()
            .insert_header(("Content-Range", format!("bytes */{size}")))
            .finish();
    };
    let end = end.min(start + 524_287);
    if end < start {
        return HttpResponse::RangeNotSatisfiable().finish();
    }
    let read = source::range(
        &session.http,
        &session.account,
        &session.sources[part],
        start,
        end - start + 1,
        session.source_sizes[part],
    );
    let bytes = tokio::select! {
        biased; _ = session.cancelled() => return HttpResponse::NotFound().finish(),
        result = read => match result { Ok(bytes) => bytes, Err(_) => return HttpResponse::BadGateway().finish() },
    };
    if session.validate().is_err() {
        return HttpResponse::NotFound().finish();
    }
    HttpResponse::PartialContent()
        .insert_header(("Content-Range", format!("bytes {start}-{end}/{size}")))
        .insert_header(("Accept-Ranges", "bytes"))
        .insert_header(("Cache-Control", "private, no-store"))
        .content_type("video/mp4")
        .body(bytes)
}
pub(crate) fn configure_routes(config: &mut web::ServiceConfig) {
    config
        .service(serve_playlist)
        .service(serve_segment)
        .service(serve_source);
}
#[cfg(feature = "native-e2e")]
pub(crate) fn report(id: &str) -> serde_json::Value {
    let Some(session) = SESSIONS
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(id).cloned())
    else {
        return serde_json::json!({});
    };
    let bytes = session.cache.lock().map_or(0, |cache| cache.bytes);
    serde_json::json!({"cache_bytes":bytes,"remuxes":session.remuxes.load(Ordering::Relaxed),
        "processes":session.processes.lock().map(|processes|processes.clone()).unwrap_or_default()})
}
#[cfg(feature = "native-e2e")]
pub(crate) fn reader_url(id: &str, part: usize) -> Option<String> {
    let sessions = SESSIONS.lock().ok()?;
    let session = sessions.get(id)?;
    Some(format!(
        "{}/media-hls/{}/source-{part}.mp4?reader={}",
        session.base_url, id, session.reader_token
    ))
}
