//! Controlled Telegram block boundary behind the real ordinary-media HTTP adapter.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone)]
struct ReaderFixture {
    root: PathBuf,
    source: PathBuf,
    size: u64,
    mime: String,
    network: Arc<crate::vpn_optimizer::NetworkConfig>,
    bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    reads: Arc<std::sync::Mutex<Vec<Value>>>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    release: Arc<tokio::sync::Notify>,
    delay: Duration,
    timeout: Duration,
    fail_after: Option<u64>,
    hold_after: Option<u64>,
}

struct ReadObservation {
    fixture: ReaderFixture,
    event: usize,
    finished: bool,
}
impl Drop for ReadObservation {
    fn drop(&mut self) {
        self.fixture.active.fetch_sub(1, Ordering::SeqCst);
        let mut reads = self.fixture.reads.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(event) = reads.get_mut(self.event) {
            event["finished"] = json!(self.finished);
            event["cancelled"] = json!(!self.finished);
        }
    }
}
impl ReaderFixture {
    async fn read(
        &self,
        request: u64,
        offset: u64,
        limit: i32,
    ) -> Result<actix_web::web::Bytes, actix_web::Error> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let event = {
            let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
            let index = reads.len();
            reads.push(json!({"request":request,"offset":offset,"limit":limit,"finished":false,"cancelled":false}));
            index
        };
        let mut observation = ReadObservation {
            fixture: self.clone(),
            event,
            finished: false,
        };
        let valid_limit = (4096..=1_048_576).contains(&limit)
            && 1_048_576 % limit == 0
            && offset.is_multiple_of(limit as u64)
            && (offset % 1_048_576) + (limit as u64) <= 1_048_576;
        if !valid_limit {
            observation.finished = true;
            return Err(actix_web::error::ErrorBadGateway(
                "rpc error 400: LIMIT_INVALID caused by upload.getFile",
            ));
        }
        if self.hold_after.is_some_and(|hold| offset >= hold) {
            self.release.notified().await;
        }
        tokio::time::sleep(self.delay).await;
        if self.fail_after.is_some_and(|after| offset >= after) {
            observation.finished = true;
            return Err(actix_web::error::ErrorBadGateway(
                "Controlled Telegram block failed",
            ));
        }
        let mut file = tokio::fs::File::open(&self.source)
            .await
            .map_err(actix_web::error::ErrorBadGateway)?;
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(actix_web::error::ErrorBadGateway)?;
        let mut bytes = vec![0; limit as usize];
        let count = file
            .read(&mut bytes)
            .await
            .map_err(actix_web::error::ErrorBadGateway)?;
        bytes.truncate(count);
        observation.finished = true;
        Ok(actix_web::web::Bytes::from(bytes))
    }
}

#[derive(serde::Deserialize)]
struct ReaderQuery {
    owner: String,
    #[serde(default)]
    request: u64,
}
async fn serve_reader(
    request: actix_web::HttpRequest,
    query: actix_web::web::Query<ReaderQuery>,
    fixture: actix_web::web::Data<ReaderFixture>,
) -> actix_web::HttpResponse {
    let account = match AccountGuard::open(&fixture.root, Some(&query.owner)) {
        Ok(account) => account,
        Err(_) => return actix_web::HttpResponse::NotFound().finish(),
    };
    let read_account = account.clone();
    let source = fixture.get_ref().clone();
    crate::server::build_media_response_from_source(
        fixture.size,
        &request,
        &fixture.mime,
        Some("synthetic-stream.bin"),
        crate::server::StreamingExtras {
            bandwidth: fixture.bandwidth.clone(),
            network: fixture.network.clone(),
            extra_headers: vec![],
            log_label: "Controlled media reader",
        },
        Some(account),
        move |start, length, trace| {
            let request = query.request;
            let timeout = source.timeout;
            crate::server::media_reader::ordered_chunks(
                start,
                length,
                Some(read_account),
                timeout,
                trace,
                move |offset, limit| {
                    let source = source.clone();
                    async move { source.read(request, offset, limit).await }
                },
            )
        },
    )
}
async fn reader_report(fixture: actix_web::web::Data<ReaderFixture>) -> actix_web::HttpResponse {
    let reads = fixture
        .reads
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    actix_web::HttpResponse::Ok().json(json!({
        "reads":reads,"active":fixture.active.load(Ordering::SeqCst),"peak":fixture.peak.load(Ordering::SeqCst)
    }))
}
impl Driver {
    pub(super) async fn start_media_reader_fixture(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        let owner = crate::workspace::current_owner(&self.root)?;
        let source = child(&self.root, text(&request, "source")?)?;
        let size = std::fs::metadata(&source).map_err(error)?.len();
        let fixture = ReaderFixture {
            root: self.root.clone(),
            source,
            size,
            mime: request["mime"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .into(),
            network: self.network.clone(),
            bandwidth: self.bandwidth.clone(),
            reads: Arc::new(std::sync::Mutex::new(Vec::new())),
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            release: Arc::new(tokio::sync::Notify::new()),
            delay: Duration::from_millis(request["delayMs"].as_u64().unwrap_or(25)),
            timeout: Duration::from_millis(request["timeoutMs"].as_u64().unwrap_or(15_000)),
            fail_after: request["failAfter"].as_u64(),
            hold_after: request["holdAfter"].as_u64(),
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(error)?;
        let address = listener.local_addr().map_err(error)?;
        let server = actix_web::HttpServer::new(move || {
            actix_web::App::new()
                .app_data(actix_web::web::Data::new(fixture.clone()))
                .route("/media", actix_web::web::get().to(serve_reader))
                .route("/media", actix_web::web::head().to(serve_reader))
                .route("/stream/9/70", actix_web::web::get().to(serve_reader))
                .route("/stream/9/70", actix_web::web::head().to(serve_reader))
                .route("/report", actix_web::web::get().to(reader_report))
                .route(
                    "/release",
                    actix_web::web::post().to(
                        |fixture: actix_web::web::Data<ReaderFixture>| async move {
                            fixture.release.notify_waiters();
                            actix_web::HttpResponse::NoContent().finish()
                        },
                    ),
                )
        })
        .workers(2)
        .listen(listener)
        .map_err(error)?
        .run();
        self.servers.push((server.handle(), tokio::spawn(server)));
        Ok(
            json!({"url":format!("http://{address}/media?owner={owner}"),"report":format!("http://{address}/report")}),
        )
    }
}
