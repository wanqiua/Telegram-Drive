//! Wire types, quality presets, job state and worker leases.
use super::*;

// ── Quality presets ─────────────────────────────────────────────────────

#[derive(Clone)]
pub struct QualityPreset {
    pub label: &'static str,
    pub height: u32,
    pub scale_filter: &'static str,
    pub video_bitrate_k: u32,
    pub audio_bitrate_k: u32,
}

pub const QUALITY_PRESETS: &[QualityPreset] = &[
    QualityPreset {
        label: "360p",
        height: 360,
        scale_filter: "scale=-2:360",
        video_bitrate_k: 800,
        audio_bitrate_k: 96,
    },
    QualityPreset {
        label: "480p",
        height: 480,
        scale_filter: "scale=-2:480",
        video_bitrate_k: 1400,
        audio_bitrate_k: 128,
    },
    QualityPreset {
        label: "720p",
        height: 720,
        scale_filter: "scale=-2:720",
        video_bitrate_k: 2800,
        audio_bitrate_k: 128,
    },
    QualityPreset {
        label: "1080p",
        height: 1080,
        scale_filter: "scale=-2:1080",
        video_bitrate_k: 5000,
        audio_bitrate_k: 160,
    },
];

// ── Types ───────────────────────────────────────────────────────────────

#[derive(serde::Serialize, Clone)]
pub struct TranscodeCapabilities {
    pub available: bool,
    pub variants: Vec<QualityVariant>,
    pub mode: String,
}

#[derive(serde::Serialize, Clone)]
pub struct QualityVariant {
    pub label: String,
    pub height: u32,
    pub available: bool,
}

#[derive(serde::Serialize, Clone)]
pub struct TranscodePrepareResult {
    pub job_id: String,
    pub status: String,
    pub progress: f32,
    pub playlist_url: Option<String>,
    pub error: Option<String>,
}

#[derive(serde::Serialize, Clone)]
pub struct TranscodeStatusResult {
    pub job_id: String,
    pub status: String,
    pub progress: f32,
    pub error: Option<String>,
    pub playlist_url: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TranscodeKey {
    pub owner_id: i64,
    pub folder_id: i64, // 0 = root/me
    pub message_id: i32,
    pub quality: String,
}

impl TranscodeKey {
    pub fn file_key(&self) -> String {
        format!("{}_{}_{}", self.owner_id, self.folder_id, self.message_id)
    }

    pub fn job_id(&self) -> String {
        format!(
            "{}_{}_{}_{}",
            self.owner_id, self.folder_id, self.message_id, self.quality
        )
    }
}

#[derive(Clone, Debug)]
pub enum JobPhase {
    NotStarted,
    CachingOriginal { progress: f32 },
    Transcoding { progress: f32 },
    Ready,
    Error(String),
    Cancelled,
}

pub struct TranscodeJob {
    pub key: TranscodeKey,
    pub phase: JobPhase,
    pub cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
    pub last_access: Instant,
    pub source_height: Option<u32>,
    pub(super) worker: Arc<WorkerState>,
}

#[derive(Default)]
pub(super) struct WorkerState {
    pub(super) active: AtomicBool,
    pub(super) cancelled: AtomicBool,
    pub(super) stopped: Notify,
}
pub(crate) struct WorkerLease(pub(super) Arc<WorkerState>);
impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::Release);
        self.0.stopped.notify_waiters();
    }
}
impl TranscodeJob {
    pub fn has_live_writer(&self) -> bool {
        self.worker.active.load(Ordering::Acquire)
    }
    /// Acquire exactly once after get_or_create_job returns is_new=true.
    pub(crate) fn writer_lease(&self) -> WorkerLease {
        WorkerLease(self.worker.clone())
    }
}
pub(super) async fn wait_for_worker(worker: &WorkerState) -> Result<(), String> {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let changed = worker.stopped.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !worker.active.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    })
    .await
    .map_err(|_| "CACHE_BUSY: The previous conversion is still stopping".into())
}

#[derive(Clone)]
pub struct TranscodeManager {
    pub network: Arc<crate::vpn_optimizer::NetworkConfig>,
    pub bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    pub cache_root: PathBuf,
    pub ffmpeg_path: Arc<Mutex<Option<PathBuf>>>,
    pub(super) jobs: Arc<Mutex<HashMap<String, Arc<Mutex<TranscodeJob>>>>>,
    pub(super) max_cache_bytes: Arc<Mutex<u64>>,
    pub(super) cache_snapshot: Arc<RwLock<CacheSnapshot>>,
    pub(super) cache_scan_in_flight: Arc<AtomicBool>,
    pub(super) cache_scan_pending: Arc<AtomicBool>,
    pub(super) evicting: Arc<AtomicBool>,
    pub(super) registration: Arc<Mutex<()>>,
}

#[derive(Clone, Default)]
pub(super) struct CacheSnapshot {
    pub(super) entries: Vec<CacheEntry>,
    pub(super) total_bytes: u64,
    pub(super) last_scanned_at: Option<i64>,
    pub(super) last_error: Option<String>,
}

pub(super) struct EvictionLease(pub(super) Arc<AtomicBool>);
impl Drop for EvictionLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(serde::Serialize)]
pub struct CachedVariantInfo {
    pub quality: String,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CacheEntry {
    pub file_key: String,
    pub quality: String,
    pub size_bytes: u64,
    pub playlist_exists: bool,
}

#[derive(Clone, serde::Serialize)]
pub struct DetailedCacheInfo {
    pub entries: Vec<CacheEntry>,
    pub total_bytes: u64,
    pub max_bytes: u64,
    pub scan_in_progress: bool,
    pub last_scanned_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(serde::Serialize, Clone)]
pub struct MasterPlaylistInfo {
    pub file_key: String,
    pub variants: Vec<MasterVariant>,
    pub master_playlist_url: Option<String>,
}

#[derive(serde::Serialize, Clone)]
pub struct MasterVariant {
    pub bandwidth: u32,
    pub resolution: String,
    pub quality: String,
    pub playlist_path: String,
}
