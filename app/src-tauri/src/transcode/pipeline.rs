//! Account-bound conversion source, job execution and cancellation.
use super::*;

pub(super) struct TranscodeSource {
    pub(super) account: AccountGuard,
    pub(super) client: grammers_client::Client,
    pub(super) media: Media,
    pub(super) duration_secs: Option<f64>,
}

/// Cache the original and transcode HLS on the async runtime.
pub(super) async fn execute_transcode_pipeline(
    manager: &TranscodeManager,
    key: &TranscodeKey,
    quality_preset: &QualityPreset,
    source: TranscodeSource,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let TranscodeSource {
        account,
        client,
        media,
        duration_secs,
    } = source;
    let job_arc = {
        let jobs = manager.jobs.lock().await;
        jobs.get(&key.job_id()).cloned()
    };

    let job_arc = match job_arc {
        Some(j) => j,
        None => return,
    };

    let ffmpeg_path = { manager.ffmpeg_path.lock().await.clone() };

    let ffmpeg_path = match ffmpeg_path {
        Some(p) => p,
        None => {
            let mut job = job_arc.lock().await;
            job.phase = JobPhase::Error("FFmpeg not available".to_string());
            return;
        }
    };

    if account.validate().is_err() {
        job_arc.lock().await.phase = JobPhase::Error("ACCOUNT_CHANGED".into());
        return;
    }
    let source_lock = crate::workspace::assets::file_lock(format!(
        "transcode-source:{}:{}",
        manager.cache_root.display(),
        key.file_key()
    ))
    .await;
    let source_guard = tokio::select! {
        guard = source_lock.lock() => guard,
        _ = &mut cancel_rx => { job_arc.lock().await.phase = JobPhase::Cancelled; return; }
    };
    let file_key = key.file_key();
    let original_path = manager.original_path(&file_key);
    let output_dir = manager.hls_output_dir(&file_key, &key.quality);

    // ── Step 1: Cache original if needed ────────────────────────────
    if !original_path.exists() {
        {
            let mut job = job_arc.lock().await;
            job.phase = JobPhase::CachingOriginal { progress: 0.0 };
        }

        let job_arc_clone = job_arc.clone();
        match cache_original(
            &client,
            &media,
            &original_path,
            &mut cancel_rx,
            |progress| {
                let job_arc = job_arc_clone.clone();
                tauri::async_runtime::spawn(async move {
                    let mut job = job_arc.lock().await;
                    if job.has_live_writer()
                        && !job.worker.cancelled.load(Ordering::Acquire)
                        && matches!(job.phase, JobPhase::CachingOriginal { .. })
                    {
                        job.phase = JobPhase::CachingOriginal { progress };
                    }
                });
            },
            &account,
            manager,
        )
        .await
        {
            Ok(size) => {
                log::info!(
                    "Transcode: Cached original ({} bytes), starting transcode...",
                    size
                );
            }
            Err(e) => {
                let mut job = job_arc.lock().await;
                job.phase = if job.worker.cancelled.load(Ordering::Acquire) {
                    JobPhase::Cancelled
                } else {
                    JobPhase::Error(format!("Cache failed: {}", e))
                };
                return;
            }
        }
    }

    drop(source_guard);
    if account.validate().is_err() {
        job_arc.lock().await.phase = JobPhase::Error("ACCOUNT_CHANGED".into());
        return;
    }
    // ── Step 2: Detect source resolution ────────────────────────────
    let source_height = {
        let data = bounded_source_prefix(&original_path).unwrap_or_default();
        if data.len() > 1024 {
            mp4_utils::scan_video_tkhd_dimensions(
                &data[..std::cmp::min(2 * 1024 * 1024, data.len())],
            )
            .1
        } else {
            None
        }
    };

    {
        let mut job = job_arc.lock().await;
        job.source_height = source_height;
    }

    // Check if source is lower than requested quality — skip if so
    if let Some(src_h) = source_height {
        if src_h < quality_preset.height {
            let mut job = job_arc.lock().await;
            job.phase = JobPhase::Error(format!(
                "Source is {}p, cannot transcode to {}p",
                src_h, quality_preset.height
            ));
            return;
        }
    }

    // ── Step 3: Transcode ───────────────────────────────────────────
    {
        let mut job = job_arc.lock().await;
        job.phase = JobPhase::Transcoding { progress: 0.0 };
    }

    let job_arc_clone = job_arc.clone();
    let result = run_transcode(
        &ffmpeg_path,
        HlsVariant {
            input_path: &original_path,
            output_dir: &output_dir,
            quality: quality_preset,
            duration_secs,
        },
        &mut cancel_rx,
        |progress| {
            let job_arc = job_arc_clone.clone();
            tauri::async_runtime::spawn(async move {
                let mut job = job_arc.lock().await;
                if job.has_live_writer()
                    && !job.worker.cancelled.load(Ordering::Acquire)
                    && matches!(job.phase, JobPhase::Transcoding { .. })
                {
                    job.phase = JobPhase::Transcoding { progress };
                }
            });
        },
        &account,
    )
    .await;

    match result {
        Ok(()) => {
            let mut job = job_arc.lock().await;
            job.phase = JobPhase::Ready;
            log::info!("Transcode: Job {} completed successfully", key.job_id());
        }
        Err(e) => {
            let mut job = job_arc.lock().await;
            job.phase = if job.worker.cancelled.load(Ordering::Acquire) {
                JobPhase::Cancelled
            } else {
                JobPhase::Error(e)
            };
        }
    }
}

// ── Tauri Commands ──────────────────────────────────────────────────────
