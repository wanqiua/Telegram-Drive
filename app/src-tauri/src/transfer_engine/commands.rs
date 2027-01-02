//! commands responsibilities of the durable transfer engine.
use super::*;

pub(crate) async fn retry_failed_upload(
    store: &TransferStore,
    jobs: &mut HashMap<String, TransferJob>,
    pending: &mut HashMap<String, TransferJob>,
    prompt_tokens: &mut HashMap<String, u64>,
    account: &AccountGuard,
    id: &str,
    prompt_token: Option<u64>,
) -> Result<RetryFailedUploadResult, String> {
    account.validate()?;
    let mut job = jobs
        .get(id)
        .cloned()
        .ok_or_else(|| "Transfer was not found".to_string())?;
    if job.owner_id.as_deref() != Some(account.owner.to_string().as_str()) {
        return Err("ACCOUNT_CHANGED: Transfer is not owned by this account".into());
    }
    if job.direction != TransferDirection::Upload {
        return Ok(RetryFailedUploadResult {
            job,
            retried: false,
        });
    }
    // A saved publication result always wins over a stale failed-row snapshot.
    // Repair its checkpoint without ever scheduling the external operation again.
    if let Some(mut result) = pending.get(id).cloned() {
        result.revision = job.revision.saturating_add(1);
        result.persistence_pending = false;
        account.validate()?;
        commit_jobs(store, jobs, &[result.clone()]).await?;
        pending.remove(id);
        return Ok(RetryFailedUploadResult {
            job: result,
            retried: false,
        });
    }
    if job.status != TransferStatus::Failed || job.persistence_pending {
        return Ok(RetryFailedUploadResult {
            job,
            retried: false,
        });
    }
    job.status = TransferStatus::Pending;
    job.progress = 0;
    job.transferred_bytes = 0;
    job.speed_bytes_per_sec = 0;
    // A manual retry gets a fresh automatic retry budget.
    job.network_retries = 0;
    job.error = None;
    job.error_category = None;
    job.retry_at = None;
    job.revision = job.revision.saturating_add(1);
    job.updated_at = now_millis();
    account.validate()?;
    commit_jobs(store, jobs, &[job.clone()]).await?;
    prompt_tokens.remove(id);
    if let Some(token) = prompt_token {
        prompt_tokens.insert(id.to_string(), token);
    }
    Ok(RetryFailedUploadResult { job, retried: true })
}

impl TransferEngine {
    pub(super) async fn enqueue_many(
        &self,
        requests: Vec<TransferEnqueueRequest>,
    ) -> Result<Vec<TransferJob>, String> {
        for request in &requests {
            request.validate()?;
        }
        let _mutation = self.mutation_lock.lock().await;
        let account = self.account(None)?;
        for request in &requests {
            if request
                .owner_id
                .as_deref()
                .is_some_and(|owner| owner != account.owner.to_string())
            {
                return Err("ACCOUNT_CHANGED: Transfer belongs to another account".into());
            }
        }
        let mut jobs = self.jobs.write().await;
        let mut position = jobs
            .values()
            .map(|job| job.queue_position)
            .max()
            .unwrap_or(0);
        let now = now_millis();
        let mut changed = Vec::with_capacity(requests.len());
        let mut tokens = Vec::new();
        let mut created_ids = std::collections::HashSet::new();
        for request in requests {
            if changed.iter().any(|job: &TransferJob| job.id == request.id) {
                return Err("Duplicate transfer ID in batch".into());
            }
            if let Some(existing) = jobs.get(&request.id) {
                if existing.owner_id != request.owner_id {
                    return Err("Transfer ID belongs to a different owner".into());
                }
                changed.push(existing.clone());
                continue;
            }
            created_ids.insert(request.id.clone());
            position = position.saturating_add(1);
            let requested = request.initial_status.unwrap_or(TransferStatus::Pending);
            let status = if request.owner_id.is_none() && !requested.is_terminal() {
                TransferStatus::Paused
            } else if requested.is_active() {
                TransferStatus::Pending
            } else {
                requested
            };
            if let Some(token) = request.prompt_token {
                if request.owner_id.is_some() {
                    tokens.push((request.id.clone(), token));
                }
            }
            changed.push(TransferJob {
                id: request.id,
                owner_id: request.owner_id,
                direction: request.direction,
                kind: request.kind,
                status,
                download_outcome: None,
                path: request.path,
                url: request.url,
                folder_id: request.folder_id,
                message_id: request.message_id,
                publication_proof: None,
                publication_random_id: None,
                publication_replay: false,
                strict_publication: false,
                scheduled_post: None,
                filename: request.filename,
                save_path: request.save_path,
                collision_policy: request.collision_policy,
                protection_mode: request.protection_mode,
                protect_metadata: request.protect_metadata,
                video_upload_mode: request.video_upload_mode,
                video_filename_caption: request.video_filename_caption,
                dedup_mode: request.dedup_mode,
                copy_intent: None,
                temp_zip_path: request.temp_zip_path,
                progress: 0,
                transferred_bytes: 0,
                total_bytes: request.total_bytes.unwrap_or(0),
                speed_bytes_per_sec: 0,
                error: None,
                error_category: None,
                persistence_pending: false,
                retry_at: request
                    .retry_at
                    .filter(|deadline| status == TransferStatus::Cooldown && *deadline > 0),
                network_retries: 0,
                origin: request.origin,
                sync_path: request.sync_path,
                queue_position: position,
                revision: 1,
                created_at: now,
                updated_at: now,
            });
        }
        let reserved_paths: Vec<PathBuf> = jobs
            .values()
            .filter(|job| {
                job.direction == TransferDirection::Download
                    && job.status != TransferStatus::Completed
            })
            .filter_map(|job| job.save_path.as_ref().map(PathBuf::from))
            .collect();
        let changed = tokio::task::spawn_blocking(move || {
            reserve_new_downloads(changed, &created_ids, &reserved_paths)
        })
        .await
        .map_err(|error| format!("Download reservation task failed: {error}"))??;
        account.validate()?;
        commit_jobs(&self.store, &mut jobs, &changed).await?;
        drop(jobs);
        self.prompt_tokens.lock().await.extend(tokens);
        for job in &changed {
            self.emit_job(job);
        }
        self.notify.notify_one();
        Ok(changed)
    }

    pub(super) async fn retry_failed_upload(
        &self,
        id: &str,
        owner_id: &str,
        prompt_token: Option<u64>,
    ) -> Result<RetryFailedUploadResult, String> {
        let _mutation = self.mutation_lock.lock().await;
        let account = self.account(Some(owner_id))?;
        let mut jobs = self.jobs.write().await;
        let before = jobs.get(id).map(|job| job.revision);
        let mut pending = self.pending_commits.lock().await;
        let mut tokens = self.prompt_tokens.lock().await;
        let result = retry_failed_upload(
            &self.store,
            &mut jobs,
            &mut pending,
            &mut tokens,
            &account,
            id,
            prompt_token,
        )
        .await?;
        drop(tokens);
        drop(pending);
        drop(jobs);
        if before != Some(result.job.revision) {
            self.emit_job(&result.job);
            if result.job.status == TransferStatus::Completed && !result.job.persistence_pending {
                self.cleanup_temporary_source(&result.job).await;
            }
            self.notify.notify_one();
        }
        Ok(result)
    }

    pub(super) async fn transition(
        &self,
        id: &str,
        action: TransferAction,
        expected: Option<&str>,
    ) -> Result<TransferJob, String> {
        let _mutation = self.mutation_lock.lock().await;
        let account = self.account(expected)?;
        let active = self.active.lock().await.contains_key(id);
        let mut jobs = self.jobs.write().await;
        let mut job = jobs
            .get(id)
            .cloned()
            .ok_or_else(|| "Transfer was not found".to_string())?;
        if job.owner_id.as_deref() != Some(account.owner.to_string().as_str()) {
            return Err("ACCOUNT_CHANGED: Transfer is not owned by this account".into());
        }
        let pending_result = self.pending_commits.lock().await.get(id).cloned();
        if let Some(mut pending) = pending_result {
            pending.revision = job.revision.saturating_add(1);
            pending.persistence_pending = false;
            account.validate()?;
            commit_jobs(&self.store, &mut jobs, &[pending.clone()]).await?;
            self.pending_commits.lock().await.remove(id);
            self.emit_job(&pending);
            self.notify.notify_one();
            return Ok(pending);
        }
        let should_cancel =
            active && matches!(action, TransferAction::Pause | TransferAction::Cancel);
        match action {
            TransferAction::Pause if !job.status.is_terminal() => {
                job.status = TransferStatus::Paused
            }
            TransferAction::Cancel if !job.status.is_terminal() => {
                job.status = TransferStatus::Cancelled
            }
            TransferAction::Resume if job.status == TransferStatus::Paused => {
                job.status = TransferStatus::Pending;
                job.network_retries = 0;
            }
            TransferAction::Retry
                if matches!(
                    job.status,
                    TransferStatus::Failed
                        | TransferStatus::Cancelled
                        | TransferStatus::WaitingForUnlock
                        | TransferStatus::WaitingForNetwork
                        | TransferStatus::Cooldown
                ) =>
            {
                job.status = TransferStatus::Pending;
                job.progress = 0;
                job.transferred_bytes = 0;
                // A manual retry gets a fresh automatic retry budget.
                job.network_retries = 0;
            }
            _ => return Ok(job),
        }
        job.error = None;
        job.error_category = None;
        job.retry_at = None;
        job.speed_bytes_per_sec = 0;
        job.revision = job.revision.saturating_add(1);
        job.updated_at = now_millis();
        account.validate()?;
        commit_jobs(&self.store, &mut jobs, &[job.clone()]).await?;
        drop(jobs);
        self.emit_job(&job);
        if should_cancel {
            let _ = app_commands::fs::cancel_running_transfer(
                id.to_string(),
                self.app.state::<TelegramState>(),
            )
            .await;
        }
        self.notify.notify_one();
        if job.kind == TransferKind::UrlUpload && job.status == TransferStatus::Cancelled {
            app_commands::fs::discard_interrupted_url(id, &account)?;
        }
        if matches!(
            job.status,
            TransferStatus::Paused | TransferStatus::Cancelled
        ) {
            self.cleanup_split_source(&job).await;
        }
        Ok(job)
    }

    pub(super) async fn transition_all(
        &self,
        direction: TransferDirection,
        action: TransferAction,
        expected: Option<&str>,
    ) -> Result<Vec<TransferJob>, String> {
        let account = self.account(expected)?;
        let owner = account.owner.to_string();
        let ids: Vec<_> = self
            .jobs
            .read()
            .await
            .values()
            .filter(|job| {
                job.owner_id.as_deref() == Some(owner.as_str())
                    && job.direction == direction
                    && !job.status.is_terminal()
            })
            .map(|job| job.id.clone())
            .collect();
        let mut changed = Vec::new();
        for id in ids {
            changed.push(self.transition(&id, action, Some(&owner)).await?);
        }
        Ok(changed)
    }

    pub(super) async fn clear_terminal(
        &self,
        direction: TransferDirection,
        include_failed_and_cancelled: bool,
        expected: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let _mutation = self.mutation_lock.lock().await;
        let account = self.account(expected)?;
        let owner = account.owner.to_string();
        let active: std::collections::HashSet<_> =
            self.active.lock().await.keys().cloned().collect();
        let mut jobs = self.jobs.write().await;
        let ids: Vec<_> = jobs
            .values()
            .filter(|job| {
                job.owner_id.as_deref() == Some(owner.as_str())
                    && !active.contains(&job.id)
                    && !job.persistence_pending
                    && job.direction == direction
                    && (job.status == TransferStatus::Completed
                        || (include_failed_and_cancelled
                            && matches!(
                                job.status,
                                TransferStatus::Failed | TransferStatus::Cancelled
                            )))
            })
            .map(|job| job.id.clone())
            .collect();
        account.validate()?;
        for id in &ids {
            if jobs
                .get(id)
                .is_some_and(|j| j.kind == TransferKind::UrlUpload)
            {
                app_commands::fs::discard_interrupted_url(id, &account)?;
            }
            if let Some(job) = jobs.get(id) {
                let result =
                    crate::media_split_temp::cleanup_job_at(&self.root, &account, job).await?;
                if result.failed_entries > 0
                    || result
                        .errors
                        .iter()
                        .any(|error| error.code == "MEDIA_SPLIT_TEMP_BUSY")
                {
                    return Err("MEDIA_SPLIT_TEMP_CLEANUP_PENDING: Retry after temporary files are released".into());
                }
            }
        }
        self.store.delete_many(&ids).await?;
        for id in &ids {
            jobs.remove(id);
            self.prompt_tokens.lock().await.remove(id);
            let _ = self.app.emit("transfer-removed", id);
        }
        self.notify.notify_one();
        Ok(ids)
    }

    pub(super) async fn remove_terminal(
        &self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<bool, String> {
        let _mutation = self.mutation_lock.lock().await;
        let account = self.account(expected)?;
        let owner = account.owner.to_string();
        let active = self.active.lock().await.contains_key(id);
        let mut jobs = self.jobs.write().await;
        let Some(job) = jobs.get(id) else {
            return Ok(false);
        };
        if job.owner_id.as_deref() != Some(owner.as_str()) {
            return Err("ACCOUNT_CHANGED: Transfer is not owned by this account".into());
        }
        if job.persistence_pending
            || !matches!(
                job.status,
                TransferStatus::Completed | TransferStatus::Failed | TransferStatus::Cancelled
            )
        {
            return Err(
                "Only finished, failed, or cancelled transfer records can be removed".into(),
            );
        }
        if active {
            let _ = app_commands::fs::cancel_running_transfer(
                id.to_string(),
                self.app.state::<TelegramState>(),
            )
            .await;
            return Err("TRANSFER_BUSY: Wait for the cancelled upload writer to finish".into());
        }
        account.validate()?;
        if job.kind == TransferKind::UrlUpload {
            app_commands::fs::discard_interrupted_url(id, &account)?;
        }
        let result = crate::media_split_temp::cleanup_job_at(&self.root, &account, job).await?;
        if result.failed_entries > 0
            || result
                .errors
                .iter()
                .any(|error| error.code == "MEDIA_SPLIT_TEMP_BUSY")
        {
            return Err(
                "MEDIA_SPLIT_TEMP_CLEANUP_PENDING: Retry after temporary files are released".into(),
            );
        }
        let ids = vec![id.to_string()];
        self.store.delete_many(&ids).await?;
        jobs.remove(id);
        self.prompt_tokens.lock().await.remove(id);
        let _ = self.app.emit("transfer-removed", id);
        self.notify.notify_one();
        Ok(true)
    }

    pub async fn active_paths(&self) -> Vec<PathBuf> {
        let jobs = self.jobs.read().await;
        let mut paths = Vec::new();
        for job in jobs
            .values()
            .filter(|job| job.status != TransferStatus::Completed || job.persistence_pending)
        {
            paths.extend(
                [
                    job.path.as_ref(),
                    job.temp_zip_path.as_ref(),
                    job.save_path.as_ref(),
                ]
                .into_iter()
                .flatten()
                .map(PathBuf::from),
            );
            if job.kind == TransferKind::UrlUpload {
                // Current private staging directory, plus the shared temporary
                // directory used by releases before 4.0.
                let mut roots = vec![std::env::temp_dir()];
                if let Ok(staging) = crate::temp_artifacts::staging_root() {
                    roots.push(staging);
                }
                for root in roots {
                    // Historical queue entries may predate ID validation.
                    for (prefix, suffix) in [
                        ("tg_drive_", ".tmp"),
                        ("tg_drive_", ".tmp.meta.json"),
                        ("tg_drive_encrypted_", ""),
                    ] {
                        if let Ok(path) =
                            crate::temp_artifacts::staging_file_path(&root, prefix, &job.id, suffix)
                        {
                            paths.push(path);
                        }
                    }
                }
            }
        }
        paths
    }

    pub async fn completed_downloads(&self, owner_id: &str) -> Result<Vec<TransferJob>, String> {
        let account = self.account(Some(owner_id))?;
        let jobs = self
            .jobs
            .read()
            .await
            .values()
            .filter(|job| {
                job.owner_id.as_deref() == Some(owner_id)
                    && job.direction == TransferDirection::Download
                    && job.status == TransferStatus::Completed
                    && job.download_outcome != Some(DownloadOutcome::Skipped)
                    && !job.persistence_pending
            })
            .cloned()
            .collect();
        account.validate()?;
        Ok(jobs)
    }

    pub async fn snapshot(&self) -> Vec<TransferJob> {
        let owner = self
            .account(None)
            .ok()
            .map(|account| account.owner.to_string());
        let mut jobs: Vec<_> = self
            .jobs
            .read()
            .await
            .values()
            .filter(|job| owner.is_some() && job.owner_id == owner)
            .cloned()
            .collect();
        jobs.sort_unstable_by(|left, right| left.queue_order().cmp(&right.queue_order()));
        jobs
    }

    pub async fn pause_all_directions(&self) -> Result<usize, String> {
        let mut changed = 0;
        for direction in [TransferDirection::Upload, TransferDirection::Download] {
            changed += self
                .transition_all(direction, TransferAction::Pause, None)
                .await?
                .into_iter()
                .filter(|job| job.status == TransferStatus::Paused)
                .count();
        }
        Ok(changed)
    }

    pub async fn resume_all_directions(&self) -> Result<usize, String> {
        let mut changed = 0;
        for direction in [TransferDirection::Upload, TransferDirection::Download] {
            changed += self
                .transition_all(direction, TransferAction::Resume, None)
                .await?
                .into_iter()
                .filter(|job| job.status == TransferStatus::Pending)
                .count();
        }
        Ok(changed)
    }
}

#[derive(Clone, Copy)]
pub(super) enum TransferAction {
    Pause,
    Cancel,
    Resume,
    Retry,
}

/// Capture the original scoped operation or durable queue owner. Its epoch is
/// checked again against the actual connected client and before publication.
pub async fn capture_job_account(app: &AppHandle, id: &str) -> Result<AccountGuard, String> {
    if let Some(account) = operation_account()? {
        return Ok(account);
    }
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    if let Some(engine) = app.try_state::<Arc<TransferEngine>>() {
        let expected = match engine.jobs.read().await.get(id) {
            Some(job) => Some(job.owner_id.clone().ok_or_else(|| {
                "ACCOUNT_REQUIRED: Review this legacy transfer first".to_string()
            })?),
            None => None,
        };
        return engine.account(expected.as_deref());
    }
    AccountGuard::open(&root, None)
}

pub(super) fn reserve_new_downloads(
    mut jobs: Vec<TransferJob>,
    created_ids: &std::collections::HashSet<String>,
    reserved_paths: &[PathBuf],
) -> Result<Vec<TransferJob>, String> {
    let mut reserved = reserved_paths
        .iter()
        .filter_map(|path| destination_key(path).ok())
        .collect();
    for job in &mut jobs {
        if job.direction != TransferDirection::Download
            || !created_ids.contains(&job.id)
            || job.status.is_terminal()
        {
            continue;
        }
        // Legacy imports may refer to unavailable removable drives. Preserve
        // their original paused metadata for review; never silently adopt them.
        if job.owner_id.is_none() {
            continue;
        }
        let path = Path::new(
            job.save_path
                .as_deref()
                .ok_or("Download destination is missing")?,
        );
        let reserved_path = reserve_destination(path, job.collision_policy, &mut reserved)?;
        // A supervised download is staged under an internal name; it keeps
        // the name its supervisor gave it for display.
        if job.origin.is_none() {
            job.filename = reserved_path
                .file_name()
                .ok_or("Download filename is missing")?
                .to_string_lossy()
                .into_owned();
        }
        job.save_path = Some(reserved_path.to_string_lossy().into_owned());
    }
    Ok(jobs)
}

pub(super) fn record_download_response(job: &mut TransferJob, response: &str) {
    if let Ok(publication) = serde_json::from_str::<DownloadPublication>(response) {
        job.download_outcome = Some(publication.outcome);
        job.filename = Path::new(&publication.save_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| job.filename.clone());
        job.save_path = Some(publication.save_path);
        if publication.outcome == DownloadOutcome::Skipped {
            job.transferred_bytes = 0;
        }
    }
}

#[tauri::command]
pub async fn cmd_transfer_enqueue_many(
    requests: Vec<TransferEnqueueRequest>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<TransferJob>, String> {
    engine.enqueue_many(requests).await
}

#[tauri::command]
pub async fn cmd_transfer_list(
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<TransferJob>, String> {
    Ok(engine.snapshot().await)
}

#[tauri::command]
pub async fn cmd_transfer_set_limits(
    max_uploads: usize,
    max_downloads: usize,
    strict_upload_order: Option<bool>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<(), String> {
    // Acknowledging the new limits and claiming a batch are serialized.
    let _mutation = engine.mutation_lock.lock().await;
    engine
        .limits
        .write()
        .await
        .update(max_uploads, max_downloads, strict_upload_order);
    engine.notify.notify_one();
    Ok(())
}

macro_rules! item_action_command {
    ($name:ident, $action:expr) => {
        #[tauri::command]
        pub async fn $name(
            id: String,
            owner_id: Option<String>,
            engine: State<'_, Arc<TransferEngine>>,
        ) -> Result<TransferJob, String> {
            engine.transition(&id, $action, owner_id.as_deref()).await
        }
    };
}

item_action_command!(cmd_transfer_pause, TransferAction::Pause);
item_action_command!(cmd_transfer_resume, TransferAction::Resume);
item_action_command!(cmd_transfer_cancel, TransferAction::Cancel);
item_action_command!(cmd_transfer_retry, TransferAction::Retry);

#[tauri::command]
pub async fn cmd_transfer_retry_failed_upload(
    id: String,
    owner_id: String,
    prompt_token: Option<u64>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<RetryFailedUploadResult, String> {
    engine
        .retry_failed_upload(&id, &owner_id, prompt_token)
        .await
}

#[tauri::command]
pub async fn cmd_transfer_supply_prompt_token(
    id: String,
    prompt_token: u64,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<(), String> {
    let account = engine.account(None)?;
    let jobs = engine.jobs.read().await;
    if jobs
        .get(&id)
        .is_none_or(|job| job.owner_id.as_deref() != Some(account.owner.to_string().as_str()))
    {
        return Err("ACCOUNT_CHANGED: Transfer is not owned by this account".into());
    }
    account.validate()?;
    drop(jobs);
    engine.prompt_tokens.lock().await.insert(id, prompt_token);
    engine.notify.notify_one();
    Ok(())
}

#[tauri::command]
pub async fn cmd_transfer_pause_all(
    direction: TransferDirection,
    owner_id: Option<String>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<TransferJob>, String> {
    engine
        .transition_all(direction, TransferAction::Pause, owner_id.as_deref())
        .await
}

#[tauri::command]
pub async fn cmd_transfer_resume_all(
    direction: TransferDirection,
    owner_id: Option<String>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<TransferJob>, String> {
    engine
        .transition_all(direction, TransferAction::Resume, owner_id.as_deref())
        .await
}

#[tauri::command]
pub async fn cmd_transfer_cancel_all(
    direction: TransferDirection,
    owner_id: Option<String>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<TransferJob>, String> {
    engine
        .transition_all(direction, TransferAction::Cancel, owner_id.as_deref())
        .await
}

#[tauri::command]
pub async fn cmd_transfer_clear_terminal(
    direction: TransferDirection,
    owner_id: Option<String>,
    include_failed_and_cancelled: bool,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<Vec<String>, String> {
    engine
        .clear_terminal(direction, include_failed_and_cancelled, owner_id.as_deref())
        .await
}

#[tauri::command]
pub async fn cmd_transfer_remove(
    id: String,
    owner_id: Option<String>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<bool, String> {
    engine.remove_terminal(&id, owner_id.as_deref()).await
}
