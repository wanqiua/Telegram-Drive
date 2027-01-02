//! Local files replace Telegram transport; production HLS and FFmpeg remain real.
use super::*;
use actix_web::{web, HttpRequest, HttpResponse};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
struct HlsFixture {
    account: AccountGuard,
    paths: Vec<PathBuf>,
    bytes: Arc<AtomicU64>,
    network: Arc<crate::vpn_optimizer::NetworkConfig>,
    bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    session_id: Arc<std::sync::Mutex<String>>,
    wrong_range: bool,
    hold_media: bool,
    hold_index: bool,
    held: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<tokio::sync::Notify>,
}
async fn source(
    req: HttpRequest,
    part: web::Path<usize>,
    fixture: web::Data<HlsFixture>,
) -> HttpResponse {
    let Some(path) = fixture.paths.get(*part).cloned() else {
        return HttpResponse::NotFound().finish();
    };
    if fixture.account.validate().is_err() {
        return HttpResponse::NotFound().finish();
    }
    let large_range = req
        .headers()
        .get(actix_web::http::header::RANGE)
        .and_then(|range| range.to_str().ok())
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'))
        .and_then(|(start, end)| Some((start.parse::<u64>().ok()?, end.parse::<u64>().ok()?)))
        .is_some_and(|(start, end)| end.saturating_sub(start) >= 65_536);
    if (fixture.hold_media && large_range)
        || (fixture.hold_index
            && !large_range
            && req.method() != actix_web::http::Method::HEAD
            && !fixture.held.load(Ordering::Acquire))
    {
        fixture.held.store(true, Ordering::Release);
        tokio::select! { _ = fixture.release.notified() => {}, _ = fixture.account.replaced() => return HttpResponse::NotFound().finish() };
    }
    let size = match std::fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(_) => return HttpResponse::NotFound().finish(),
    };
    let account = fixture.account.clone();
    let read_account = account.clone();
    let bytes = fixture.bytes.clone();
    let mut response = crate::server::build_media_response_from_source(
        size,
        &req,
        "video/mp4",
        None,
        crate::server::StreamingExtras {
            bandwidth: fixture.bandwidth.clone(),
            network: fixture.network.clone(),
            extra_headers: vec![],
            log_label: "Logical HLS source fixture",
        },
        Some(account),
        move |start, length, trace| {
            crate::server::media_reader::ordered_chunks(
                start,
                length,
                Some(read_account),
                Duration::from_secs(15),
                trace,
                move |offset, limit| {
                    let path = path.clone();
                    let bytes = bytes.clone();
                    async move {
                        use tokio::io::{AsyncReadExt, AsyncSeekExt};
                        let mut file = tokio::fs::File::open(path)
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        file.seek(std::io::SeekFrom::Start(offset))
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        let mut block = vec![0; limit as usize];
                        let count = file
                            .read(&mut block)
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        block.truncate(count);
                        bytes.fetch_add(count as u64, Ordering::Relaxed);
                        Ok(web::Bytes::from(block))
                    }
                },
            )
        },
    );
    if fixture.wrong_range && req.method() != actix_web::http::Method::HEAD {
        response.headers_mut().insert(
            actix_web::http::header::CONTENT_RANGE,
            actix_web::http::header::HeaderValue::from_static("bytes 1-16/999"),
        );
    }
    response
}
async fn report(fixture: web::Data<HlsFixture>) -> HttpResponse {
    let id = fixture
        .session_id
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut report = crate::media_hls::report(&id);
    report["source_bytes"] = json!(fixture.bytes.load(Ordering::Relaxed));
    report["held"] = json!(fixture.held.load(Ordering::Acquire));
    report["source_tickets"] = json!(crate::media_access::ticket_count());
    HttpResponse::Ok().json(report)
}
struct RemoteFixture {
    account: AccountGuard,
    urls: Vec<String>,
    base: String,
    ffmpeg: PathBuf,
}
static REMOTE: std::sync::Mutex<Option<RemoteFixture>> = std::sync::Mutex::new(None);
struct IdentityFixture {
    account: AccountGuard,
    source: PathBuf,
    document: i64,
    bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    network: Arc<crate::vpn_optimizer::NetworkConfig>,
}
static IDENTITY: std::sync::Mutex<Option<IdentityFixture>> = std::sync::Mutex::new(None);

/// Direct multi-part handoff fixture: the same production `/stream` route,
/// with a disk-backed document for each synthetic message.
pub(crate) struct DirectFixture {
    pub(crate) account: AccountGuard,
    pub(crate) sources: Vec<(i32, i64, PathBuf)>,
    pub(crate) bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    pub(crate) network: Arc<crate::vpn_optimizer::NetworkConfig>,
    pub(crate) index_reads: Arc<AtomicU64>,
    pub(crate) hold_reads: Arc<AtomicBool>,
    pub(crate) release_reads: Arc<AtomicBool>,
    pub(crate) reads_entered: Arc<AtomicU64>,
    pub(crate) reads_notify: Arc<tokio::sync::Notify>,
    resolutions: Arc<AtomicU64>,
    fail_resolution: bool,
}
static DIRECT: std::sync::Mutex<Option<DirectFixture>> = std::sync::Mutex::new(None);

pub(crate) fn release_direct_reads() -> bool {
    let Ok(fixture) = DIRECT.lock() else {
        return false;
    };
    let Some(fixture) = fixture.as_ref() else {
        return false;
    };
    fixture.release_reads.store(true, Ordering::SeqCst);
    fixture.reads_notify.notify_waiters();
    true
}

pub(crate) fn replace_direct_documents() -> Result<(), String> {
    let mut fixture = DIRECT.lock().map_err(|_| "Direct fixture lock poisoned")?;
    let fixture = fixture.as_mut().ok_or("No direct fixture")?;
    for (_, document, _) in &mut fixture.sources {
        *document += 10_000;
    }
    crate::commands::video_metadata::invalidate_plain_video(&fixture.account, Some(9), &[]);
    Ok(())
}

pub(crate) fn fail_direct_resolution(fail: bool) -> Result<(), String> {
    let mut fixture = DIRECT.lock().map_err(error)?;
    let fixture = fixture.as_mut().ok_or("No direct fixture")?;
    fixture.fail_resolution = fail;
    crate::commands::video_metadata::invalidate_plain_video(&fixture.account, Some(9), &[]);
    Ok(())
}

pub(crate) fn resolve_direct_media(
    account: &AccountGuard,
    folder: Option<i64>,
    message: i32,
) -> Result<Option<grammers_client::types::Media>, String> {
    {
        let fixture = DIRECT.lock().map_err(error)?;
        if let Some(fixture) = fixture
            .as_ref()
            .filter(|fixture| fixture.account.same_session(account) && folder == Some(9))
        {
            fixture.resolutions.fetch_add(1, Ordering::SeqCst);
            if fixture.fail_resolution {
                return Err("Failed to fetch message: temporary fixture network failure".into());
            }
        }
    }
    Ok(direct_media_fixture(account, folder, message))
}

/// Resolve a synthetic message to its fixture document for `plain_video`.
pub(crate) fn direct_media_fixture(
    account: &AccountGuard,
    folder: Option<i64>,
    message: i32,
) -> Option<grammers_client::types::Media> {
    let fixture = DIRECT.lock().ok()?;
    let fixture = fixture.as_ref()?;
    if !fixture.account.same_session(account) || folder != Some(9) {
        return None;
    }
    let (_, document, path) = fixture.sources.iter().find(|(id, _, _)| *id == message)?;
    let size = std::fs::metadata(path).ok()?.len();
    let raw = grammers_tl_types::types::Document {
        id: *document,
        access_hash: 1,
        file_reference: vec![1],
        date: 1,
        mime_type: "video/mp4".into(),
        size: i64::try_from(size).ok()?,
        thumbs: None,
        video_thumbs: None,
        dc_id: 1,
        attributes: vec![grammers_tl_types::types::DocumentAttributeFilename {
            file_name: format!("part-{message}.mp4"),
        }
        .into()],
    };
    let media = grammers_tl_types::types::MessageMediaDocument {
        nopremium: false,
        spoiler: false,
        video: false,
        round: false,
        voice: false,
        document: Some(raw.into()),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    };
    Some(grammers_client::types::Media::Document(
        grammers_client::types::media::Document::from_raw_media(media),
    ))
}

/// Return the on-disk path for one pinned fixture document. The virtual
/// source reader uses this only in `native-e2e` builds; production reads go
/// through the Telegram document handle resolved by `plain_video`.
#[cfg(all(feature = "native-e2e", desktop))]
pub(crate) fn direct_fixture_path(
    account: &AccountGuard,
    folder: Option<i64>,
    message: i32,
    document: i64,
) -> Option<PathBuf> {
    let fixture = DIRECT.lock().ok()?;
    let fixture = fixture.as_ref()?;
    if !fixture.account.same_session(account) || folder != Some(9) {
        return None;
    }
    let (_, fixture_document, path) = fixture.sources.iter().find(|(id, _, _)| *id == message)?;
    (*fixture_document == document).then(|| path.clone())
}

/// Serve fixture bytes through the production `/stream` route. The real
/// document identity check still runs before any byte is read.
pub(crate) async fn direct_response(
    req: &HttpRequest,
    account: &AccountGuard,
    token: &str,
    folder: Option<i64>,
    message: i32,
) -> Option<HttpResponse> {
    let (
        source,
        document,
        bandwidth,
        network,
        reads,
        hold_reads,
        release_reads,
        reads_entered,
        reads_notify,
    ) = {
        let fixture = DIRECT.lock().ok()?;
        let fixture = fixture.as_ref()?;
        if !fixture.account.same_session(account) || folder != Some(9) {
            return None;
        }
        let (_, document, path) = fixture.sources.iter().find(|(id, _, _)| *id == message)?;
        (
            path.clone(),
            *document,
            fixture.bandwidth.clone(),
            fixture.network.clone(),
            fixture.index_reads.clone(),
            fixture.hold_reads.clone(),
            fixture.release_reads.clone(),
            fixture.reads_entered.clone(),
            fixture.reads_notify.clone(),
        )
    };
    if !crate::media_access::matches_document(token, folder, message, Some(document)) {
        return Some(HttpResponse::Conflict().body("MEDIA_SOURCE_CHANGED"));
    }
    let range = req
        .headers()
        .get(actix_web::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, _)| start.parse::<u64>().ok());
    let index_read = req.method() == actix_web::http::Method::HEAD
        || range.is_some_and(|start| start < 1_048_576);
    if index_read {
        reads.fetch_add(1, Ordering::Relaxed);
        if hold_reads.load(Ordering::Acquire) && !release_reads.load(Ordering::Acquire) {
            reads_entered.fetch_add(1, Ordering::SeqCst);
            loop {
                let notified = reads_notify.notified();
                if release_reads.load(Ordering::Acquire) {
                    break;
                }
                notified.await;
            }
        }
    }
    let size = std::fs::metadata(&source).ok()?.len();
    let read_account = account.clone();
    Some(crate::server::build_media_response_from_source(
        size,
        req,
        "video/mp4",
        None,
        crate::server::StreamingExtras {
            bandwidth,
            network,
            extra_headers: vec![],
            log_label: "Direct part fixture",
        },
        Some(account.clone()),
        move |start, length, trace| {
            crate::server::media_reader::ordered_chunks(
                start,
                length,
                Some(read_account),
                Duration::from_secs(15),
                trace,
                move |offset, limit| {
                    let path = source.clone();
                    async move {
                        use tokio::io::{AsyncReadExt, AsyncSeekExt};
                        let mut file = tokio::fs::File::open(path)
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        file.seek(std::io::SeekFrom::Start(offset))
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        let mut block = vec![0; limit as usize];
                        let count = file
                            .read(&mut block)
                            .await
                            .map_err(actix_web::error::ErrorBadGateway)?;
                        block.truncate(count);
                        Ok(web::Bytes::from(block))
                    }
                },
            )
        },
    ))
}
pub(crate) async fn identity_response(
    req: &HttpRequest,
    account: &AccountGuard,
    token: &str,
    folder: Option<i64>,
    message: i32,
) -> Option<HttpResponse> {
    let (source, bandwidth, network) = {
        let fixture = IDENTITY.lock().ok()?;
        let fixture = fixture.as_ref()?;
        if !fixture.account.same_session(account) || folder != Some(9) || message != 70 {
            return None;
        }
        if !crate::media_access::matches_document(token, folder, message, Some(fixture.document)) {
            return Some(HttpResponse::Conflict().body("MEDIA_SOURCE_CHANGED"));
        }
        (
            fixture.source.clone(),
            fixture.bandwidth.clone(),
            fixture.network.clone(),
        )
    };
    let bytes = tokio::fs::read(source).await.ok()?;
    let size = bytes.len() as u64;
    Some(crate::server::build_media_response_from_source(
        size,
        req,
        "video/mp4",
        None,
        crate::server::StreamingExtras {
            bandwidth,
            network,
            extra_headers: vec![],
            log_label: "Pinned document fixture",
        },
        Some(account.clone()),
        move |_, _, _| {
            futures::stream::once(async move { Ok::<_, actix_web::Error>(web::Bytes::from(bytes)) })
        },
    ))
}
pub(crate) fn remote(
    account: &AccountGuard,
    folder: Option<i64>,
    messages: &[i32],
) -> Option<(Vec<String>, PathBuf, String)> {
    let fixture = REMOTE.lock().ok()?;
    let fixture = fixture.as_ref()?;
    if fixture.account.same_session(account) && folder == Some(9) && messages == [70, 71] {
        Some((
            fixture.urls[..2].to_vec(),
            fixture.ffmpeg.clone(),
            fixture.base.clone(),
        ))
    } else {
        None
    }
}
impl Driver {
    pub(super) async fn start_media_identity_fixture(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
        *IDENTITY.lock().map_err(error)? = Some(IdentityFixture {
            account: account.clone(),
            source: child(&self.root, text(&request, "source")?)?,
            document: 700,
            bandwidth: self.bandwidth.clone(),
            network: self.network.clone(),
        });
        let started = self
            .dispatch_servers(json!({"command":"start_stream_server","preferredPort":request["preferredPort"].as_u64().unwrap_or(0),"ipv6":request["ipv6"] == true,"useAppClient":true}))
            .await?;
        let token = crate::media_access::issue_internal(
            account,
            Some(9),
            &[70],
            Some(HashMap::from([(70, 700)])),
        )?;
        Ok(json!({"url":format!("{}/stream/9/70?token={token}",started["url"].as_str().unwrap())}))
    }
    pub(super) fn replace_media_identity(&mut self) -> Result<Value, String> {
        IDENTITY
            .lock()
            .map_err(error)?
            .as_mut()
            .ok_or("No media identity fixture")?
            .document = 701;
        Ok(json!(true))
    }
    pub(super) async fn start_media_direct_fixture(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
        crate::commands::video_metadata::invalidate_plain_video(&account, Some(9), &[]);
        let sources = request["sources"]
            .as_array()
            .ok_or("Missing sources")?
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let path = child(&self.root, source.as_str().ok_or("Invalid source")?)?;
                Ok::<_, String>((70 + index as i32, 700 + index as i64, path))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if sources.len() < 2 {
            return Err("Expected independent media parts".into());
        }
        *DIRECT.lock().map_err(error)? = Some(DirectFixture {
            account: account.clone(),
            sources,
            bandwidth: self.bandwidth.clone(),
            network: self.network.clone(),
            index_reads: Arc::new(AtomicU64::new(0)),
            hold_reads: Arc::new(AtomicBool::new(request["holdIndex"] == true)),
            release_reads: Arc::new(AtomicBool::new(false)),
            reads_entered: Arc::new(AtomicU64::new(0)),
            reads_notify: Arc::new(tokio::sync::Notify::new()),
            resolutions: Arc::new(AtomicU64::new(0)),
            fail_resolution: false,
        });
        // A real client object over an in-memory session; it holds no file
        // handle so account replacement in the same process stays possible.
        // Telegram transport is never reached because document resolution is
        // fixture-bound.
        let session = std::sync::Arc::new(grammers_session::storages::MemorySession::default());
        let pool = grammers_mtsender::SenderPool::new(session, 1);
        let client = grammers_client::Client::new(&pool);
        drop(pool);
        let state = self.sync_app()?.state::<crate::TelegramState>();
        *state.client.lock().await = Some(client);
        let started = self
            .dispatch_servers(json!({"command":"start_stream_server","preferredPort":request["preferredPort"].as_u64().unwrap_or(0),"ipv6":request["ipv6"] == true,"useAppClient":true}))
            .await?;
        let port = started["port"].as_u64().ok_or("Missing stream port")?;
        let (reads, reads_entered, resolutions) = DIRECT
            .lock()
            .map_err(error)?
            .as_ref()
            .map(|fixture| {
                (
                    fixture.index_reads.clone(),
                    fixture.reads_entered.clone(),
                    fixture.resolutions.clone(),
                )
            })
            .ok_or("No direct fixture")?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(error)?;
        let address = listener.local_addr().map_err(error)?;
        let server = actix_web::HttpServer::new(move || {
            actix_web::App::new().route(
                "/report",
                web::get().to({
                    let reads = reads.clone();
                    let reads_entered = reads_entered.clone();
                    let resolutions = resolutions.clone();
                    move |_: actix_web::HttpRequest| {
                        let reads = reads.clone();
                        let reads_entered = reads_entered.clone();
                        let resolutions = resolutions.clone();
                        async move {
                            HttpResponse::Ok().json(json!({
                                "index_reads": reads.load(Ordering::Relaxed),
                                "reads_entered": reads_entered.load(Ordering::SeqCst),
                                "resolutions": resolutions.load(Ordering::SeqCst),
                                "source_tickets": crate::media_access::ticket_count(),
                            }))
                        }
                    }
                }),
            )
        })
        .workers(1)
        .listen(listener)
        .map_err(error)?
        .run();
        self.servers.push((server.handle(), tokio::spawn(server)));
        Ok(json!({
            "port": port,
            "report": format!("http://{address}/report"),
        }))
    }
    pub(super) async fn start_media_hls_fixture(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        let account = AccountGuard::open(&self.root, request["owner"].as_str())?;
        let paths = request["sources"]
            .as_array()
            .ok_or("Missing sources")?
            .iter()
            .map(|source| child(&self.root, source.as_str().ok_or("Invalid source")?))
            .collect::<Result<Vec<_>, _>>()?;
        if paths.len() < 2 {
            return Err("Expected independent media sources".into());
        }
        let ffmpeg = PathBuf::from(text(&request, "ffmpeg")?);
        let fixture = HlsFixture {
            account: account.clone(),
            paths,
            bytes: Arc::new(AtomicU64::new(0)),
            network: self.network.clone(),
            bandwidth: self.bandwidth.clone(),
            session_id: Arc::new(std::sync::Mutex::new(String::new())),
            wrong_range: request["wrongRange"].as_bool().unwrap_or(false),
            hold_media: request["holdMedia"].as_bool().unwrap_or(false),
            hold_index: request["holdIndex"].as_bool().unwrap_or(false),
            held: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            release: Arc::new(tokio::sync::Notify::new()),
        };
        let retained = fixture.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(error)?;
        let address = listener.local_addr().map_err(error)?;
        let server = actix_web::HttpServer::new(move || {
            actix_web::App::new()
                .app_data(web::Data::new(fixture.clone()))
                .route("/source/{part}", web::get().to(source))
                .route("/source/{part}", web::head().to(source))
                .route("/report", web::get().to(report))
                .route(
                    "/release",
                    web::post().to(|fixture: web::Data<HlsFixture>| async move {
                        fixture.release.notify_waiters();
                        HttpResponse::NoContent().finish()
                    }),
                )
                .configure(crate::media_hls::configure_routes)
        })
        .workers(2)
        .listen(listener)
        .map_err(error)?
        .run();
        self.servers.push((server.handle(), tokio::spawn(server)));
        let base = format!("http://localhost:{}", address.port());
        let urls: Vec<_> = (0..retained.paths.len())
            .map(|part| format!("{base}/source/{part}"))
            .collect();
        *REMOTE.lock().map_err(error)? = Some(RemoteFixture {
            account: account.clone(),
            urls: urls.clone(),
            base: base.clone(),
            ffmpeg: ffmpeg.clone(),
        });
        let token = if request["pending"] == true {
            Some(crate::media_access::issue_internal(
                account.clone(),
                Some(9),
                &[70, 71, 72],
                None,
            )?)
        } else {
            None
        };
        let opening = crate::media_hls::open_sources(
            account,
            urls,
            ffmpeg,
            base.clone(),
            token,
            vec![70, 71, 72],
            Some(9),
        );
        if request["pending"] == true {
            let id = text(&request, "id")?.to_string();
            self.vault_tasks.insert(
                id,
                tokio::spawn(async move {
                    opening
                        .await
                        .and_then(|info| serde_json::to_value(info).map_err(error))
                }),
            );
            return Ok(
                json!({"report_url":format!("{base}/report"),"release_url":format!("{base}/release")}),
            );
        }
        let info = opening.await?;
        *retained.session_id.lock().map_err(error)? = info.session_id.clone();
        let mut info = serde_json::to_value(info).map_err(error)?;
        info["report_url"] = json!(format!("{base}/report"));
        info["reader_url"] = json!(crate::media_hls::reader_url(
            info["session_id"].as_str().unwrap(),
            0
        ));
        Ok(info)
    }
}
