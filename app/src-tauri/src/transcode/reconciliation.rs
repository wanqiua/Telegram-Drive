//! Cache snapshots, orphan reconciliation and bounded pinned eviction.
use super::*;

impl TranscodeManager {
    /// Reconcile the detailed cache inventory once on the blocking pool. The
    /// settings command serves the last snapshot immediately while this work
    /// is running, so large collections of HLS segments cannot block the UI.
    pub fn start_cache_reconciliation(self: &Arc<Self>, clean_partial_outputs: bool) {
        if self
            .cache_scan_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.cache_scan_pending.store(true, Ordering::Release);
            return;
        }
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            let scan_started_at = std::time::Instant::now();
            let cache_root = manager.cache_root.clone();
            let result = tokio::task::spawn_blocking(move || {
                if clean_partial_outputs {
                    Self::clean_partial_outputs(&cache_root);
                }
                scan_transcode_cache(&cache_root)
            })
            .await
            .map_err(|error| format!("Transcode cache inspection task failed: {error}"))
            .and_then(|result| result);

            let mut snapshot = manager.cache_snapshot.write().await;
            match result {
                Ok(entries) => {
                    snapshot.total_bytes = entries
                        .iter()
                        .fold(0u64, |total, entry| total.saturating_add(entry.size_bytes));
                    snapshot.entries = entries;
                    snapshot.last_scanned_at = Some(crate::app_time::unix_seconds());
                    snapshot.last_error = None;
                    log::info!(
                        "Transcode cache reconciliation found {} variants ({} bytes) in {:?}",
                        snapshot.entries.len(),
                        snapshot.total_bytes,
                        scan_started_at.elapsed()
                    );
                }
                Err(error) => {
                    log::warn!("Transcode cache reconciliation failed: {error}");
                    snapshot.last_error = Some(error);
                    snapshot.last_scanned_at = Some(crate::app_time::unix_seconds());
                }
            }
            drop(snapshot);
            manager.cache_scan_in_flight.store(false, Ordering::Release);
            if manager.cache_scan_pending.swap(false, Ordering::AcqRel) {
                manager.start_cache_reconciliation(false);
            }
        });
    }

    pub(super) async fn detailed_cache_snapshot(&self) -> DetailedCacheInfo {
        let snapshot = self.cache_snapshot.read().await.clone();
        DetailedCacheInfo {
            entries: snapshot.entries,
            total_bytes: snapshot.total_bytes,
            max_bytes: self.get_max_cache_bytes().await,
            scan_in_progress: self.cache_scan_in_flight.load(Ordering::Acquire),
            last_scanned_at: snapshot.last_scanned_at,
            last_error: snapshot.last_error,
        }
    }

    /// Clean up incomplete HLS directories from previous runs.
    pub(super) fn clean_partial_outputs(cache_root: &Path) {
        // Reconciliation is deliberately off the startup critical path. Only
        // remove old partials so a transcode begun immediately after launch
        // cannot race this background cleanup.
        const STALE_PARTIAL_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        let is_stale = |path: &Path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .and_then(|modified| modified.elapsed().map_err(std::io::Error::other))
                .is_ok_and(|age| age >= STALE_PARTIAL_AGE)
        };
        let hls_root = cache_root.join(HLS_DIR);
        if let Ok(entries) = std::fs::read_dir(&hls_root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    // Check if index.m3u8 exists in any quality subfolder
                    let mut has_playlist = false;
                    if let Ok(q_dirs) = std::fs::read_dir(&path) {
                        for q_entry in q_dirs.flatten() {
                            if q_entry.path().join("index.m3u8").exists() {
                                has_playlist = true;
                                break;
                            }
                        }
                    }
                    if !has_playlist && is_stale(&path) {
                        log::info!("Transcode: Cleaning up partial output: {:?}", path);
                        let _ = std::fs::remove_dir_all(&path);
                    }
                }
            }
        }
        // Also clean incomplete original downloads (zero-size or .part files)
        let orig_root = cache_root.join(ORIGINALS_DIR);
        if let Ok(entries) = std::fs::read_dir(&orig_root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let should_remove = if path.extension().and_then(|e| e.to_str()) == Some("part")
                    {
                        true // Orphaned partial download
                    } else if let Ok(meta) = std::fs::metadata(&path) {
                        meta.len() == 0 // Zero-size completed file
                    } else {
                        false
                    };
                    if should_remove && is_stale(&path) {
                        log::info!("Transcode: Removing incomplete file: {:?}", path);
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }

    /// Get current max cache bytes.
    pub async fn get_max_cache_bytes(&self) -> u64 {
        *self.max_cache_bytes.lock().await
    }

    /// Set max cache bytes.
    pub async fn set_max_cache_bytes(&self, bytes: u64) {
        *self.max_cache_bytes.lock().await = bytes;
    }

    /// Get total cache size by walking the cache directory.
    pub fn total_cache_size(&self) -> u64 {
        #[cfg(feature = "native-e2e")]
        encoding_fixture::slow_filesystem(&self.cache_root);
        let mut total: u64 = 0;
        let walker = walkdir::WalkDir::new(&self.cache_root).min_depth(1);
        for entry in walker.into_iter().flatten() {
            if entry.file_type().is_file() {
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                }
            }
        }
        total
    }

    /// Evict oldest files until cache is under the limit.
    /// Never evict files that belong to active jobs.
    pub async fn evict_lru(&self) {
        if self.evicting.swap(true, Ordering::AcqRel) {
            return;
        }
        let lease = EvictionLease(self.evicting.clone());
        // Prevent a new writer from acquiring a path after the snapshot.
        // Status, cancellation and existing jobs remain independent.
        let registration = self.registration.clone().lock_owned().await;
        let jobs = self.get_job_snapshot().await;
        let mut protected = Vec::new();
        for job in jobs.values() {
            let job = job.lock().await;
            if job.has_live_writer() {
                let original = self.original_path(&job.key.file_key());
                protected.push(original.with_extension("mp4.part"));
                protected.push(original);
                protected.push(self.hls_output_dir(&job.key.file_key(), &job.key.quality));
                protected.push(self.cache_root.join("fmp4").join(job.key.file_key()));
            }
        }
        let max = self.get_max_cache_bytes().await;
        let manager = self.clone();
        // The worker owns both guards, even if the awaiting caller goes away.
        if let Err(error) = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            let _registration = registration;
            manager.evict_inactive(&protected, max);
        })
        .await
        {
            log::warn!("Streaming cache eviction stopped: {error}");
        }
    }

    pub(super) fn evict_inactive(&self, protected: &[PathBuf], max: u64) {
        if !std::fs::symlink_metadata(&self.cache_root).is_ok_and(|m| m.file_type().is_dir()) {
            return;
        }
        let current = self.total_cache_size();
        if current <= max {
            return;
        }

        // Collect all files with their modification times
        let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let walker = walkdir::WalkDir::new(&self.cache_root).min_depth(1);
        for entry in walker.into_iter().flatten() {
            if entry.file_type().is_file() {
                if let Ok(meta) = entry.metadata() {
                    files.push((
                        entry.path().to_path_buf(),
                        meta.len(),
                        meta.modified().unwrap_or(UNIX_EPOCH),
                    ));
                }
            }
        }

        // Sort by modification time (oldest first)
        files.sort_by_key(|(_, _, mtime)| *mtime);

        let mut freed: u64 = 0;
        let target = current.saturating_sub(max);

        for (path, size, _) in &files {
            if freed >= target {
                break;
            }

            if protected
                .iter()
                .any(|root| path == root || path.starts_with(root))
            {
                continue;
            }
            if let Err(e) = std::fs::remove_file(path) {
                log::warn!("Transcode: Failed to evict {:?}: {}", path, e);
            } else {
                freed = freed.saturating_add(*size);
                log::debug!("Transcode: Evicted {:?} ({} bytes)", path, size);
            }
        }

        // Clean up empty directories
        Self::clean_empty_dirs(&self.cache_root, 2, protected);

        log::info!(
            "Transcode: LRU eviction complete. Freed {} bytes, target was {} bytes",
            freed,
            target
        );
    }

    pub(super) fn clean_empty_dirs(path: &Path, depth: usize, protected: &[PathBuf]) {
        if depth == 0 {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let p = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if protected.iter().any(|root| p.starts_with(root)) {
                        continue;
                    }
                    Self::clean_empty_dirs(&p, depth - 1, protected);
                    if protected.iter().any(|root| root.starts_with(&p)) {
                        continue;
                    }
                    if std::fs::read_dir(&p)
                        .map(|mut d| d.next().is_none())
                        .unwrap_or(false)
                    {
                        let _ = std::fs::remove_dir(&p);
                    }
                }
            }
        }
    }
}
