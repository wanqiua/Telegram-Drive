//! Typed conversion and cache IPC commands with account revalidation.
use super::*;

#[tauri::command]
pub async fn cmd_get_transcode_capabilities(
    manager: tauri::State<'_, Arc<TranscodeManager>>,
    app_handle: tauri::AppHandle,
) -> Result<TranscodeCapabilities, String> {
    // Lazy detection: if FFmpeg hasn't been detected yet, try now.
    // This fixes the race where the background detection hasn't completed
    // by the time the UI first asks for capabilities.
    let ffmpeg_available = {
        let path_guard = manager.ffmpeg_path.lock().await;
        if path_guard.is_some() {
            true
        } else {
            drop(path_guard);
            // Attempt lazy detection on first call
            if let Some(ffmpeg) = detect_ffmpeg(&app_handle).await {
                *manager.ffmpeg_path.lock().await = Some(ffmpeg);
                true
            } else {
                false
            }
        }
    };

    let variants: Vec<QualityVariant> = QUALITY_PRESETS
        .iter()
        .map(|p| QualityVariant {
            label: p.label.to_string(),
            height: p.height,
            available: ffmpeg_available,
        })
        .collect();

    Ok(TranscodeCapabilities {
        available: ffmpeg_available,
        variants,
        mode: if ffmpeg_available {
            "hls".to_string()
        } else {
            "original".to_string()
        },
    })
}

#[tauri::command]
pub async fn cmd_prepare_transcoded_stream(
    message_id: i32,
    folder_id: Option<i64>,
    quality: String,
    state: tauri::State<'_, TelegramState>,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<TranscodePrepareResult, String> {
    let account = manager.account(None)?;
    let folder_id = folder_id.unwrap_or(0);
    let key = TranscodeKey {
        owner_id: account.owner,
        folder_id,
        message_id,
        quality: quality.clone(),
    };
    let preset = QUALITY_PRESETS
        .iter()
        .find(|p| p.label == quality)
        .ok_or_else(|| format!("Unknown quality: {quality}"))?;
    let source = crate::commands::video_metadata::plain_video(
        &state,
        &account,
        (folder_id != 0).then_some(folder_id),
        message_id,
    )
    .await?;
    let job_arc = loop {
        let (job, is_new) = manager.get_or_create_job(&key).await;
        if is_new {
            break job;
        }
        let existing = job.lock().await;
        if existing.worker.cancelled.load(Ordering::Acquire) {
            let worker = existing.worker.clone();
            drop(existing);
            wait_for_worker(&worker).await?;
            account.validate()?;
            continue;
        }
        let (status, progress) = match &existing.phase {
            JobPhase::CachingOriginal { progress } => ("caching", *progress),
            JobPhase::Transcoding { progress } => ("transcoding", *progress),
            _ => ("pending", 0.0),
        };
        account.validate()?;
        return Ok(TranscodePrepareResult {
            job_id: key.job_id(),
            status: status.into(),
            progress,
            playlist_url: None,
            error: None,
        });
    };
    let worker = job_arc.lock().await.worker.clone();
    let lease = WorkerLease(worker.clone());
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
    job_arc.lock().await.cancel_tx = Some(cancel_tx);
    let output_dir = manager.hls_output_dir(&key.file_key(), &quality);
    if output_dir.join("index.m3u8").exists() {
        if validate_hls_output(&output_dir).is_ok() {
            account.validate()?;
            job_arc.lock().await.phase = JobPhase::Ready;
            return Ok(TranscodePrepareResult {
                job_id: key.job_id(),
                status: "ready".into(),
                progress: 1.0,
                playlist_url: Some(format!("/hls/{}/{}/index.m3u8", key.file_key(), quality)),
                error: None,
            });
        }
        std::fs::remove_dir_all(&output_dir).map_err(|e| e.to_string())?;
    }
    let preparation = async {
        let (client, media) = source.ok_or("Not connected to Telegram")?;
        let duration = crate::commands::video_metadata::probe_plain_metadata(
            &account,
            &client,
            &media,
            &manager.bandwidth,
        )
        .await
        .ok()
        .and_then(|metadata| metadata.duration_secs);
        account.validate()?;
        Ok::<_, String>((client, media, duration))
    };
    let (client, media, duration_secs) = tokio::select! {
        prepared = preparation => prepared?,
        _ = &mut cancel_rx => { job_arc.lock().await.phase = JobPhase::Cancelled; return Err("Cancelled".into()); },
        _ = async {loop {if account.validate().is_err() {break;} tokio::time::sleep(std::time::Duration::from_millis(200)).await;}} => return Err("ACCOUNT_CHANGED".into()),
    };
    let manager = manager.inner().clone();
    let preset = preset.clone();
    let spawned_key = key.clone();
    tauri::async_runtime::spawn(async move {
        execute_transcode_pipeline(
            &manager,
            &spawned_key,
            &preset,
            TranscodeSource {
                account,
                client,
                media,
                duration_secs,
            },
            cancel_rx,
        )
        .await;
        // The lease still protects this newly completed output during eviction.
        manager.evict_lru().await;
        drop(lease);
        manager.start_cache_reconciliation(false);
    });
    Ok(TranscodePrepareResult {
        job_id: key.job_id(),
        status: "started".into(),
        progress: 0.0,
        playlist_url: None,
        error: None,
    })
}

#[tauri::command]
pub async fn cmd_get_transcode_status(
    job_id: String,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<TranscodeStatusResult, String> {
    let account = manager.account(None)?;
    let jobs = manager.jobs.lock().await;
    let job_arc = jobs
        .get(&job_id)
        .ok_or_else(|| format!("Job {} not found", job_id))?;

    let job = job_arc.lock().await;
    if job.key.owner_id != account.owner {
        return Err("ACCOUNT_CHANGED".into());
    }
    account.validate()?;
    let (status_str, progress, error, playlist_url) = match &job.phase {
        JobPhase::NotStarted => ("pending".to_string(), 0.0, None, None),
        JobPhase::CachingOriginal { progress } => ("caching".to_string(), *progress, None, None),
        JobPhase::Transcoding { progress } => ("transcoding".to_string(), *progress, None, None),
        JobPhase::Ready => (
            "ready".to_string(),
            1.0,
            None,
            Some(format!(
                "/hls/{}/{}/index.m3u8",
                job.key.file_key(),
                job.key.quality
            )),
        ),
        JobPhase::Error(e) => ("error".to_string(), 0.0, Some(e.clone()), None),
        JobPhase::Cancelled => ("cancelled".to_string(), 0.0, None, None),
    };

    let key = job.key.file_key();
    drop(job);
    drop(jobs);
    if playlist_url.is_some() {
        manager.playback_account(&key).await?;
    }
    Ok(TranscodeStatusResult {
        job_id,
        status: status_str,
        progress,
        error,
        playlist_url,
    })
}

#[tauri::command]
pub async fn cmd_cancel_transcode(
    job_id: String,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<(), String> {
    let account = manager.account(None)?;
    let worker = {
        let jobs = manager.jobs.lock().await;
        let job = jobs.get(&job_id).ok_or("Transcode job not found")?;
        let mut job = job.lock().await;
        if job.key.owner_id != account.owner {
            return Err("ACCOUNT_CHANGED".into());
        }
        job.worker.cancelled.store(true, Ordering::Release);
        if let Some(tx) = job.cancel_tx.take() {
            let _ = tx.send(());
        }
        job.phase = JobPhase::Cancelled;
        job.worker.clone()
    };
    wait_for_worker(&worker).await?;
    account.validate()
}

// ── Cache management commands ───────────────────────────────────────

#[tauri::command]
pub async fn cmd_set_transcode_cache_limit(
    max_gb: u32,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<(), String> {
    let gb = max_gb.clamp(1, 50);
    let max_bytes = (gb as u64) * 1024 * 1024 * 1024;
    manager.set_max_cache_bytes(max_bytes).await;
    log::info!(
        "Transcode: Cache limit set to {} GB ({} bytes)",
        gb,
        max_bytes
    );
    Ok(())
}

// ── Cached variants command ─────────────────────────────────────────

#[tauri::command]
pub async fn cmd_get_cached_variants(
    message_id: i32,
    folder_id: Option<i64>,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<Vec<CachedVariantInfo>, String> {
    let account = manager.account(None)?;
    let folder_id = folder_id.unwrap_or(0);
    let file_key = format!("{}_{}_{}", account.owner, folder_id, message_id);

    let variants: Vec<CachedVariantInfo> = QUALITY_PRESETS
        .iter()
        .map(|p| {
            let output_dir = manager.hls_output_dir(&file_key, p.label);
            CachedVariantInfo {
                quality: p.label.to_string(),
                available: validate_hls_output(&output_dir).is_ok(),
            }
        })
        .collect();

    account.validate()?;
    Ok(variants)
}

// ── Detailed cache info (per-file per-quality with sizes) ──────────

#[tauri::command]
pub async fn cmd_get_detailed_transcode_cache(
    refresh: Option<bool>,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<DetailedCacheInfo, String> {
    let manager = manager.inner().clone();
    let has_snapshot = manager
        .cache_snapshot
        .read()
        .await
        .last_scanned_at
        .is_some();
    if !manager.cache_scan_in_flight.load(Ordering::Acquire)
        && (refresh.unwrap_or(false) || !has_snapshot)
    {
        manager.start_cache_reconciliation(false);
    }
    Ok(manager.detailed_cache_snapshot().await)
}

// ── Clear transcode cache (all, per-file, or per-variant) ──────────

#[tauri::command]
pub async fn cmd_clear_transcode_cache(
    file_key: Option<String>,
    quality: Option<String>,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<String, String> {
    let manager = manager.inner().clone();
    let account = if let Some(key) = &file_key {
        manager.account_for_key(key)?
    } else {
        manager.account(None)?
    };
    let cache_root = manager.cache_root.clone();
    // Keep registration locked until removal completes so a newly queued job
    // cannot start writing into a directory that is being cleared.
    let _registration = manager.registration.lock().await;
    let jobs = manager.jobs.lock().await;
    for job in jobs.values() {
        let job = job.lock().await;
        let selected = file_key
            .as_ref()
            .is_none_or(|key| key == &job.key.file_key());
        if selected && job.has_live_writer() {
            return Err("CACHE_BUSY: Wait for active video conversions to finish before clearing their cache".into());
        }
    }
    account.validate()?;
    #[cfg(desktop)]
    crate::media_hls::clear_account(&account, file_key.as_deref()).await?;
    #[cfg(desktop)]
    crate::media_virtual::clear_account(&account, file_key.as_deref()).await?;
    let result = tokio::task::spawn_blocking(move || {
        account.validate()?;
        match (file_key, quality) {
            (None, None) => clear_all_transcode_cache(&cache_root),
            (Some(file_key), None) => clear_file_transcode_cache(&cache_root, &file_key),
            (Some(file_key), Some(quality)) => {
                clear_variant_transcode_cache(&cache_root, &file_key, &quality)
            }
            (None, Some(_)) => Err("Cannot clear quality without specifying file key".to_string()),
        }
    })
    .await
    .map_err(|error| format!("Transcode cache clear task failed: {error}"))?;
    drop(jobs);
    if result.is_ok() {
        manager.start_cache_reconciliation(false);
    }
    result
}

#[tauri::command]
pub async fn cmd_get_master_playlist_info(
    message_id: i32,
    folder_id: Option<i64>,
    manager: tauri::State<'_, Arc<TranscodeManager>>,
) -> Result<MasterPlaylistInfo, String> {
    let account = manager.account(None)?;
    let folder_id = folder_id.unwrap_or(0);
    let file_key = format!("{}_{}_{}", account.owner, folder_id, message_id);

    manager.playback_account(&file_key).await?;
    let mut variants: Vec<MasterVariant> = Vec::new();

    for preset in QUALITY_PRESETS {
        let output_dir = manager.hls_output_dir(&file_key, preset.label);
        if validate_hls_output(&output_dir).is_ok() {
            // Try to read the playlist to get bandwidth info
            let bandwidth =
                estimate_bandwidth(&output_dir).unwrap_or(preset.video_bitrate_k * 1000);

            variants.push(MasterVariant {
                bandwidth,
                resolution: format!("{}x{}", preset.height * 16 / 9, preset.height),
                quality: preset.label.to_string(),
                playlist_path: format!("/hls/{}/{}/index.m3u8", file_key, preset.label),
            });
        }
    }

    let has_variants = !variants.is_empty();
    let master_url = if has_variants {
        Some(format!("/hls/{}/master.m3u8", file_key))
    } else {
        None
    };

    account.validate()?;
    Ok(MasterPlaylistInfo {
        file_key: file_key.clone(),
        variants,
        master_playlist_url: master_url,
    })
}
