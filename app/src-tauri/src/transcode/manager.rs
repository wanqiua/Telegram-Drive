//! Manager construction, account capabilities and validated cache paths.
use super::*;

impl TranscodeManager {
    pub fn new(cache_root: PathBuf) -> Self {
        Self::new_with_max_cache_bytes(cache_root, MAX_CACHE_BYTES)
    }

    pub fn new_with_max_cache_bytes(cache_root: PathBuf, max_cache_bytes: u64) -> Self {
        // Ensure subdirectories exist
        let _ = std::fs::create_dir_all(cache_root.join(ORIGINALS_DIR));
        let _ = std::fs::create_dir_all(cache_root.join(HLS_DIR));

        Self {
            network: Arc::new(crate::vpn_optimizer::NetworkConfig::new()),
            bandwidth: Arc::new(crate::bandwidth::BandwidthManager::at(
                cache_root.parent().unwrap_or(&cache_root),
            )),
            cache_root,
            ffmpeg_path: Arc::new(Mutex::new(None)),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            max_cache_bytes: Arc::new(Mutex::new(max_cache_bytes)),
            cache_snapshot: Arc::new(RwLock::new(CacheSnapshot::default())),
            cache_scan_in_flight: Arc::new(AtomicBool::new(false)),
            cache_scan_pending: Arc::new(AtomicBool::new(false)),
            evicting: Arc::new(AtomicBool::new(false)),
            registration: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_transport(
        mut self,
        network: Arc<crate::vpn_optimizer::NetworkConfig>,
        bandwidth: Arc<crate::bandwidth::BandwidthManager>,
    ) -> Self {
        self.network = network;
        self.bandwidth = bandwidth;
        self
    }

    /// Register before accessing any source/output. Eviction fences new registrations.
    pub async fn get_or_create_job(&self, key: &TranscodeKey) -> (Arc<Mutex<TranscodeJob>>, bool) {
        let _registration = self.registration.lock().await;
        let mut jobs = self.jobs.lock().await;
        let job_id = key.job_id();
        if let Some(job) = jobs.get(&job_id) {
            let mut current = job.lock().await;
            if current.has_live_writer() {
                current.last_access = Instant::now();
                return (job.clone(), false);
            }
        }
        let worker = Arc::new(WorkerState::default());
        worker.active.store(true, Ordering::Release);
        let job = Arc::new(Mutex::new(TranscodeJob {
            key: key.clone(),
            phase: JobPhase::NotStarted,
            cancel_tx: None,
            last_access: Instant::now(),
            source_height: None,
            worker,
        }));
        jobs.insert(job_id, job.clone());
        (job, true)
    }

    pub(crate) fn account(&self, expected: Option<&str>) -> Result<AccountGuard, String> {
        AccountGuard::open(
            self.cache_root
                .parent()
                .ok_or("Invalid streaming cache root")?,
            expected,
        )
    }
    pub(crate) fn account_for_key(&self, file_key: &str) -> Result<AccountGuard, String> {
        let parts: Vec<_> = file_key.split('_').collect();
        if parts.len() != 3
            || !parts[0].parse::<i64>().is_ok_and(|id| id > 0)
            || parts[1].parse::<i64>().is_err()
            || !parts[2].parse::<i32>().is_ok_and(|id| id > 0)
        {
            return Err("ACCOUNT_CHANGED: Invalid or unassigned cache identity".into());
        }
        self.account(Some(parts[0]))
    }

    pub(crate) async fn playback_account(&self, file_key: &str) -> Result<AccountGuard, String> {
        let account = self.account_for_key(file_key)?;
        let mut parts = file_key.rsplit('_');
        let message = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or("Invalid cache message")?;
        let folder = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or("Invalid cache folder")?;
        crate::workspace::envelope_cache::require_unregistered(
            &account,
            (folder != 0).then_some(folder),
            message,
            None,
        )
        .await?;
        Ok(account)
    }

    /// Get a clone of the jobs map for status queries.
    pub async fn get_job_snapshot(&self) -> HashMap<String, Arc<Mutex<TranscodeJob>>> {
        self.jobs.lock().await.clone()
    }

    /// Validate that a resolved path stays within the HLS cache directory.
    pub fn validate_hls_path(
        &self,
        file_key: &str,
        quality: &str,
        segment: Option<&str>,
    ) -> Option<PathBuf> {
        self.account_for_key(file_key).ok()?;
        // Sanitize inputs — only allow alphanumeric, underscores, hyphens, dots
        if file_key
            .chars()
            .any(|c| !c.is_alphanumeric() && c != '_' && c != '-')
        {
            return None;
        }
        if quality.chars().any(|c| !c.is_alphanumeric() && c != 'p') {
            return None;
        }

        let hls_root = self.cache_root.join(HLS_DIR);
        let mut resolved = hls_root.join(file_key).join(quality);

        if let Some(seg) = segment {
            // Only allow .ts and .m3u8 files
            if !seg.ends_with(".ts") && !seg.ends_with(".m3u8") {
                return None;
            }
            if seg.contains("..") || seg.contains('/') || seg.contains('\\') {
                return None;
            }
            resolved = resolved.join(seg);
        } else {
            resolved = resolved.join("index.m3u8");
        }

        // Canonicalize and verify it's within the HLS root
        match resolved.canonicalize() {
            Ok(canon) => {
                let hls_canon = hls_root.canonicalize().unwrap_or_else(|_| hls_root.clone());
                if canon.starts_with(&hls_canon) {
                    Some(canon)
                } else {
                    log::error!(
                        "Transcode: Path traversal attempt: {:?} not under {:?}",
                        canon,
                        hls_canon
                    );
                    None
                }
            }
            Err(_) => None, // File doesn't exist yet or path is invalid
        }
    }

    /// Return the path for a cached original file.
    pub fn original_path(&self, file_key: &str) -> PathBuf {
        self.cache_root
            .join(ORIGINALS_DIR)
            .join(format!("{}.mp4", file_key))
    }

    /// Return the HLS output directory for a job.
    pub fn hls_output_dir(&self, file_key: &str, quality: &str) -> PathBuf {
        self.cache_root.join(HLS_DIR).join(file_key).join(quality)
    }
}

// ── FFmpeg Detection ────────────────────────────────────────────────────
