//! Sanitized per-response media trace. Correlation identifiers only: no URLs,
//! capability tokens, credentials or upstream error text are recorded here.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

static SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(crate) struct MediaTrace {
    id: String,
    label: &'static str,
    started: Instant,
    first_byte_ms: AtomicU64,
    sent_bytes: AtomicU64,
    queue_wait_ms: AtomicU64,
    upstream_ms: AtomicU64,
    reads: AtomicU64,
    stage: Mutex<Option<&'static str>>,
    logged: AtomicBool,
}

impl MediaTrace {
    pub(crate) fn new(label: &'static str) -> Arc<Self> {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        Arc::new(Self {
            id: format!("{:x}-{}", sequence, &nonce[..8]),
            label,
            started: Instant::now(),
            first_byte_ms: AtomicU64::new(u64::MAX),
            sent_bytes: AtomicU64::new(0),
            queue_wait_ms: AtomicU64::new(0),
            upstream_ms: AtomicU64::new(0),
            reads: AtomicU64::new(0),
            stage: Mutex::new(None),
            logged: AtomicBool::new(false),
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn label(&self) -> &'static str {
        self.label
    }

    /// Record a stage name that the final outcome line will carry.
    pub(crate) fn note_stage(&self, stage: &'static str) {
        if let Ok(mut current) = self.stage.lock() {
            *current = Some(stage);
        }
    }

    pub(crate) fn record_read(
        &self,
        queue_wait: std::time::Duration,
        upstream: std::time::Duration,
    ) {
        self.queue_wait_ms
            .fetch_add(queue_wait.as_millis() as u64, Ordering::Relaxed);
        self.upstream_ms
            .fetch_add(upstream.as_millis() as u64, Ordering::Relaxed);
        self.reads.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn note_sent(&self, bytes: usize) {
        let elapsed = self.started.elapsed().as_millis() as u64;
        let _ = self.first_byte_ms.compare_exchange(
            u64::MAX,
            elapsed,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        self.sent_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Log the single terminal outcome exactly once.
    pub(crate) fn finish(&self, outcome: &'static str, status: u16, range: &str, length: u64) {
        if self.logged.swap(true, Ordering::AcqRel) {
            return;
        }
        let first = self.first_byte_ms.load(Ordering::Relaxed);
        let first = if first == u64::MAX {
            "none".to_string()
        } else {
            first.to_string()
        };
        let stage = self
            .stage
            .lock()
            .ok()
            .and_then(|stage| *stage)
            .unwrap_or("none");
        log::info!(
            "Media trace id={} label={} status={} range={} length={} outcome={} stage={} queue_ms={} upstream_ms={} reads={} first_byte_ms={} sent_bytes={} total_ms={}",
            self.id,
            self.label,
            status,
            range,
            length,
            outcome,
            stage,
            self.queue_wait_ms.load(Ordering::Relaxed),
            self.upstream_ms.load(Ordering::Relaxed),
            self.reads.load(Ordering::Relaxed),
            first,
            self.sent_bytes.load(Ordering::Relaxed),
            self.started.elapsed().as_millis() as u64,
        );
    }
}

/// A dropped response body means the client went away or the server stopped
/// polling it; distinct from a source failure.
pub(crate) struct TraceGuard {
    pub(crate) trace: Arc<MediaTrace>,
    pub(crate) status: u16,
    pub(crate) range: &'static str,
    pub(crate) length: u64,
}
impl Drop for TraceGuard {
    fn drop(&mut self) {
        self.trace
            .finish("cancelled", self.status, self.range, self.length);
    }
}
