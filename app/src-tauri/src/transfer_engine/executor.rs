//! executor responsibilities of the durable transfer engine.
use super::*;

impl TransferEngine {
    /// Run one transfer on behalf of another part of the application and wait
    /// for it to settle. It shares the queue's limits, retries, cooldowns and
    /// progress reporting, and can be paused or cancelled like any other.
    ///
    /// The caller owns the outcome: whatever happens, including the caller
    /// being dropped, the transfer is withdrawn so that it can never finish
    /// later with nobody to record the result.
    pub async fn run_supervised(
        self: &Arc<Self>,
        request: TransferEnqueueRequest,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) -> Result<TransferJob, String> {
        struct Withdraw {
            engine: Arc<TransferEngine>,
            id: String,
            armed: bool,
            epoch: u64,
        }
        impl Drop for Withdraw {
            fn drop(&mut self) {
                if self.armed {
                    let engine = self.engine.clone();
                    let id = std::mem::take(&mut self.id);
                    let epoch = self.epoch;
                    tauri::async_runtime::spawn(async move { engine.withdraw(&id, epoch).await });
                }
            }
        }
        if request.origin.is_none() {
            return Err("A supervised transfer must name its origin".into());
        }
        let mut guard = Withdraw {
            engine: self.clone(),
            id: request.id.clone(),
            armed: true,
            epoch: crate::workspace::database_epoch(),
        };
        self.enqueue_many(vec![request]).await?;
        let outcome = self.wait_settled(&guard.id, &mut stop).await;
        guard.armed = false;
        self.withdraw(&guard.id, guard.epoch).await;
        outcome
    }

    pub(super) async fn wait_settled(
        &self,
        id: &str,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<TransferJob, String> {
        let mut offline_since: Option<std::time::Instant> = None;
        loop {
            if *stop.borrow() {
                return Err("Folder sync shutdown requested".into());
            }
            // Registered before the state is read, so no change is missed.
            let changed = self.changes.notified();
            let Some(job) = self.jobs.read().await.get(id).cloned() else {
                return Err("The transfer was removed".into());
            };
            if let Some(outcome) = supervised_outcome(&job) {
                return outcome.map(|()| job);
            }
            // A queued transfer does not start while Telegram is disconnected.
            // Give the supervisor its turn back instead of holding it here.
            let waiting_to_start = matches!(
                job.status,
                TransferStatus::Pending | TransferStatus::WaitingForNetwork
            );
            let connected = self
                .app
                .state::<TelegramState>()
                .client
                .lock()
                .await
                .is_some();
            if waiting_to_start && !connected {
                let since = *offline_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= SUPERVISED_OFFLINE_GRACE {
                    return Err("Client not connected".into());
                }
            } else {
                offline_since = None;
            }
            tokio::select! {
                _ = changed => {}
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                result = stop.changed() => {
                    if result.is_err() {
                        return Err("Folder sync shutdown requested".into());
                    }
                }
            }
        }
    }

    /// Stop and forget a supervised transfer. Returns once the operation that
    /// was running has stopped, or after a bounded wait.
    pub(super) async fn withdraw(&self, id: &str, epoch: u64) {
        let was_active = {
            let _mutation = self.mutation_lock.lock().await;
            if epoch != crate::workspace::database_epoch() {
                return;
            }
            let was_active = self.active.lock().await.contains_key(id);
            let mut jobs = self.jobs.write().await;
            if jobs.remove(id).is_some() {
                if let Err(error) = self.store.delete_many(&[id.to_string()]).await {
                    log::warn!("Could not remove supervised transfer {id}: {error}");
                }
                let _ = self.app.emit("transfer-removed", id);
            }
            drop(jobs);
            self.prompt_tokens.lock().await.remove(id);
            self.pending_commits.lock().await.remove(id);
            if was_active {
                let _ = app_commands::fs::cancel_running_transfer(
                    id.to_string(),
                    self.app.state::<TelegramState>(),
                )
                .await;
            }
            was_active
        };
        self.changes.notify_waiters();
        self.notify.notify_one();
        if was_active {
            let deadline = std::time::Instant::now() + WITHDRAW_SETTLE_TIMEOUT;
            while self.active.lock().await.contains_key(id) && std::time::Instant::now() < deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            let _mutation = self.mutation_lock.lock().await;
            if epoch != crate::workspace::database_epoch() {
                return;
            }
            // The cancellation request is single-use; do not leave it behind.
            self.app
                .state::<TelegramState>()
                .cancelled_transfers
                .write()
                .await
                .remove(id);
        }
    }

    pub(crate) async fn scheduled_client(
        &self,
        account: &AccountGuard,
    ) -> Result<grammers_client::Client, String> {
        let state = self.app.state::<TelegramState>();
        let client = state
            .client
            .lock()
            .await
            .clone()
            .ok_or("Client not connected")?;
        account.validate_client(&client).await?;
        Ok(client)
    }

    // Retain the driver's task-local Telegram transport while exercising the
    // same queue, durable claim, publication ID and completion as a worker.
    #[cfg(feature = "native-e2e")]
    pub(crate) async fn execute_dedup_fixture(
        self: &Arc<Self>,
        request: Option<TransferEnqueueRequest>,
        account: &AccountGuard,
    ) -> Result<TransferJob, String> {
        let id = if let Some(request) = request {
            let id = request.id.clone();
            self.enqueue_many(vec![request]).await?;
            id
        } else {
            let id = "fixture-copy".to_string();
            self.transition(&id, TransferAction::Retry, Some(&account.owner.to_string()))
                .await?;
            id
        };
        let job = {
            let mut active = self.active.lock().await;
            let mut jobs = self.jobs.write().await;
            let limits = *self.limits.read().await;
            claim_ready_jobs(&self.store, &mut jobs, &mut active, account, limits, true)
                .await
                .into_iter()
                .find(|job| job.id == id)
                .ok_or("Fixture did not claim upload")?
        };
        let publication = job
            .publication_random_id
            .ok_or("Missing fixture publication")?;
        crate::upload_publication::with_upload_id(
            account.owner,
            publication,
            job.publication_replay,
            Box::pin(self.clone().execute(job)),
        )
        .await;
        self.jobs
            .read()
            .await
            .get(&id)
            .cloned()
            .ok_or_else(|| "Missing fixture result".into())
    }

    pub(crate) async fn save_copy_intent(
        &self,
        account: &AccountGuard,
        id: &str,
        publication_id: NonZeroI64,
        intent: crate::upload_publication::CopyIntent,
    ) -> Result<(), String> {
        let _mutation = self.mutation_lock.lock().await;
        account.validate()?;
        let mut jobs = self.jobs.write().await;
        let mut job = jobs
            .get(id)
            .filter(|job| {
                job.owner_id.as_deref() == Some(account.owner.to_string().as_str())
                    && job.publication_random_id == Some(publication_id)
                    && job.scheduled_post.is_none()
                    && job.dedup_mode.as_deref() == Some("instant_copy")
            })
            .cloned()
            .ok_or("The queued copy is unavailable for this account.")?;
        job.copy_intent = Some(intent);
        job.revision = job.revision.saturating_add(1);
        commit_jobs(&self.store, &mut jobs, &[job]).await
    }

    pub(crate) async fn save_scheduled_post(
        &self,
        account: &AccountGuard,
        id: &str,
        publication_id: NonZeroI64,
        post: crate::scheduled_publication::PendingPost,
    ) -> Result<(), String> {
        let _mutation = self.mutation_lock.lock().await;
        account.validate()?;
        let mut jobs = self.jobs.write().await;
        let mut job = jobs
            .get(id)
            .filter(|job| {
                job.owner_id.as_deref() == Some(account.owner.to_string().as_str())
                    && job.publication_random_id == Some(publication_id)
            })
            .cloned()
            .ok_or("The queued upload is no longer available for this account.")?;
        if job.scheduled_post == Some(post) {
            return Ok(());
        }
        job.scheduled_post = Some(post);
        job.revision = job.revision.saturating_add(1);
        commit_jobs(&self.store, &mut jobs, &[job]).await?;
        if post.resources_finalized {
            self.app
                .state::<Arc<crate::bandwidth::BandwidthManager>>()
                .finalized_upload(&account.owner.to_string(), publication_id);
        }
        Ok(())
    }

    pub(crate) async fn scheduled_destination(
        &self,
        account: &AccountGuard,
        folder: Option<i64>,
    ) -> Result<(grammers_client::Client, grammers_session::types::PeerId), String> {
        let client = self.scheduled_client(account).await?;
        let state = self.app.state::<TelegramState>();
        let peer = app_commands::utils::resolve_peer(&client, folder, &state.peer_cache).await?;
        account.validate()?;
        Ok((client, peer.id()))
    }

    pub(crate) async fn while_waiting_for_video<
        F: std::future::Future<Output = Result<i32, String>>,
    >(
        &self,
        account: &AccountGuard,
        id: &str,
        work: F,
    ) -> Result<i32, String> {
        let interrupted = async {
            loop {
                let change = self.video_controls.notified();
                let running = self
                    .jobs
                    .read()
                    .await
                    .get(id)
                    .is_some_and(|job| job.status.is_active());
                if !running || self.shutting_down.load(Ordering::Acquire) {
                    return Err("Transfer cancelled".to_owned());
                }
                account.validate()?;
                tokio::select! { _=change=>{}, _=tokio::time::sleep(std::time::Duration::from_secs(5))=>{} }
            }
        };
        tokio::select! { result=work=>result, result=interrupted=>result }
    }

    #[cfg(feature = "native-e2e")]
    pub(crate) async fn fixture_active(&self, id: &str) -> bool {
        self.active.lock().await.contains_key(id)
    }

    pub(super) async fn execute(self: Arc<Self>, job: TransferJob) {
        #[cfg(feature = "native-e2e")]
        crate::native_e2e::flood_wait::claimed(&self.app, &job.id).await;

        let account = job
            .owner_id
            .as_deref()
            .ok_or_else(|| "ACCOUNT_REQUIRED: Review this legacy transfer first".to_string())
            .and_then(|owner| self.account(Some(owner)));
        let leaf = async {
            let prompt_token = self.prompt_tokens.lock().await.remove(&job.id);
            match job.kind {
                TransferKind::LocalUpload => {
                    app_commands::fs::upload_local_file(
                        app_commands::fs::LocalUpload {
                            path: job.path.clone().unwrap_or_default(),
                            transfer_id: Some(job.id.clone()),
                            sync_path: job.sync_path.clone(),
                            options: app_commands::fs::UploadOptions {
                                folder_id: job.folder_id,
                                protection_mode: job.protection_mode.clone(),
                                prompt_token,
                                protect_metadata: job.protect_metadata,
                                video_upload_mode: job.video_upload_mode.clone(),
                                video_filename_caption: job.video_filename_caption,
                                dedup_mode: job.dedup_mode.clone(),
                            },
                        },
                        app_commands::fs::TransferContext::from_app(&self.app),
                        job.owner_id.clone(),
                    )
                    .await
                }
                TransferKind::UrlUpload => {
                    app_commands::cmd_upload_from_url(
                        job.url.clone().unwrap_or_default(),
                        job.folder_id,
                        job.id.clone(),
                        job.protection_mode.clone(),
                        prompt_token,
                        job.protect_metadata,
                        job.video_upload_mode.clone(),
                        job.video_filename_caption,
                        self.app.clone(),
                        self.app.state::<TelegramState>(),
                        self.app.state::<Arc<BandwidthManager>>(),
                        self.app.state::<Arc<NetworkConfig>>(),
                        self.app.state::<CryptoState>(),
                        self.app.state::<DbConnection>(),
                        job.owner_id.clone(),
                        job.dedup_mode.clone(),
                    )
                    .await
                }
                TransferKind::Download => {
                    app_commands::cmd_download_file(
                        DownloadFileRequest {
                            owner_id: job.owner_id.clone(),
                            message_id: job.message_id.unwrap_or_default(),
                            save_path: job.save_path.clone().unwrap_or_default(),
                            folder_id: job.folder_id,
                            transfer_id: Some(job.id.clone()),
                            prompt_token,
                            collision_policy: job.collision_policy,
                        },
                        self.app.clone(),
                        self.app.state::<TelegramState>(),
                        self.app.state::<Arc<BandwidthManager>>(),
                        self.app.state::<Arc<NetworkConfig>>(),
                        self.app.state::<CryptoState>(),
                        self.app.state::<DbConnection>(),
                    )
                    .await
                }
            }
        };
        tokio::pin!(leaf);
        // Check the deadline even if a durable receipt bypasses the leaf.
        // Keep reconciliation and its original publication ID intact.
        let reconcile = async {
            let account = account.as_ref().map_err(Clone::clone)?;
            let state = self.app.state::<TelegramState>();
            let respect = self
                .app
                .state::<Arc<NetworkConfig>>()
                .should_respect_flood_wait();
            state
                .wait_for_flood_cooldown(account, &job.id, respect)
                .await?;
            crate::scheduled_publication::checkpoint::settle(leaf).await
        };
        let ((result, shortcut), publication_proof) = crate::upload_publication::capture_proof(
            crate::upload_publication::track_copy(self.clone(), &job, reconcile),
        )
        .await;

        // Honor a server reply even when pause or cancellation wins the
        // local checkpoint race. Never attribute a late reply to a new owner.
        let deadline = match (&result, &account) {
            (Err(error), Ok(owner)) => {
                let state = self.app.state::<TelegramState>();
                if error == app_commands::flood::DEFERRED {
                    Some(state.flood_deadline(owner))
                } else {
                    flood_wait_seconds(error).map(|secs| state.record_flood_wait(owner, secs))
                }
            }
            _ => None,
        };
        let _mutation = self.mutation_lock.lock().await;
        // Preparation can return through its cancellation receiver before the
        // transfer loop consumes the shared marker. Retire it before another
        // worker with this durable ID can be claimed.
        self.app
            .state::<TelegramState>()
            .cancelled_transfers
            .write()
            .await
            .remove(&job.id);
        self.active.lock().await.remove(&job.id);
        self.progress_checkpoints.lock().await.remove(&job.id);
        self.rates.lock().await.remove(&job.id);
        let updated = {
            let mut jobs = self.jobs.write().await;
            let Some(mut current) = jobs.get(&job.id).cloned() else {
                self.notify.notify_one();
                self.changes.notify_waiters();
                return;
            };
            match result {
                Ok(response) => {
                    // Successful publication wins over a late pause/cancel race.
                    current.apply_success(&response);
                    if job.sync_path.is_some() {
                        current.publication_proof = publication_proof
                            .filter(|proof| Some(proof.message_id) == current.message_id);
                    }
                    if current.status == TransferStatus::Completed {
                        if let Some(done) = shortcut {
                            current.transferred_bytes = 0;
                            if done.skipped {
                                current.folder_id = done.folder;
                            }
                        }
                        current.copy_intent = None;
                    }
                }
                Err(_error)
                    if matches!(
                        current.status,
                        TransferStatus::Pending
                            | TransferStatus::Paused
                            | TransferStatus::Cancelled
                    ) =>
                {
                    current.speed_bytes_per_sec = 0;
                    if matches!(
                        current.status,
                        TransferStatus::Pending | TransferStatus::Paused
                    ) {
                        current.error = None;
                    }
                }
                Err(error) => match deadline {
                    Some(Ok(at)) => apply_rate_limit(&mut current, at),
                    Some(Err(err)) => apply_failure(&mut current, err, now_millis()),
                    None => apply_failure(&mut current, error, now_millis()),
                },
            }
            current.revision = current.revision.saturating_add(1);
            current.updated_at = now_millis();
            let mut pending = self.pending_commits.lock().await;
            commit_result(&self.store, &mut jobs, &mut pending, current).await
        };
        self.emit_job(&updated);
        if !updated.persistence_pending
            && updated.status != TransferStatus::Completed
            && matches!(
                updated.status,
                TransferStatus::Paused
                    | TransferStatus::Failed
                    | TransferStatus::Cancelled
                    | TransferStatus::WaitingForNetwork
                    | TransferStatus::Cooldown
            )
        {
            self.cleanup_split_source(&updated).await;
        }
        if !updated.persistence_pending && updated.status == TransferStatus::Completed {
            if let (Some(owner), Some(id)) =
                (updated.owner_id.as_deref(), updated.publication_random_id)
            {
                self.app
                    .state::<Arc<crate::bandwidth::BandwidthManager>>()
                    .finalized_upload(owner, id);
            }
            self.cleanup_temporary_source(&updated).await;
        }
        self.notify.notify_one();
    }

    pub(super) async fn persist_and_emit(&self, job: TransferJob) {
        match self.store.upsert(&job).await {
            Ok(()) => {
                self.emit_job(&job);
            }
            Err(error) => log::error!("Could not persist transfer {}: {}", job.id, error),
        }
    }

    pub(super) async fn cleanup_temporary_source(&self, job: &TransferJob) {
        self.cleanup_split_source(job).await;
        if let Some(path) = job.temp_zip_path.as_ref() {
            if let Err(error) =
                app_commands::cmd_delete_temp_zip(path.clone(), self.app.clone()).await
            {
                log::warn!(
                    "Could not clean transfer temporary source {}: {}",
                    job.id,
                    error
                );
            }
        }
    }

    pub(super) async fn cleanup_split_source(&self, job: &TransferJob) {
        if job.kind != TransferKind::LocalUpload {
            return;
        }
        let Some(owner) = job.owner_id.as_deref() else {
            return;
        };
        let account = match self.account(Some(owner)) {
            Ok(account) => account,
            Err(_) => return,
        };
        match crate::media_split_temp::cleanup_job_at(&self.root, &account, job).await {
            Ok(result) if result.failed_entries > 0 => {
                log::warn!("Upload split temporary cleanup is deferred for {}", job.id);
                let _ = self.app.emit("media-split-cleanup-result", &result);
            }
            Err(error) => {
                log::warn!(
                    "Upload split temporary cleanup failed for {}: {error}",
                    job.id
                );
                let _ = self.app.emit("media-split-cleanup-error", error);
            }
            _ => {}
        }
    }
}

/// Whether a supervised transfer has reached a state its supervisor must act
/// on. `None` while the queue is still working on it, including while the user
/// has it paused.
pub(crate) fn supervised_outcome(job: &TransferJob) -> Option<Result<(), String>> {
    let failure = |fallback: &str| {
        Err(job
            .error
            .clone()
            .filter(|error| !error.is_empty())
            .unwrap_or_else(|| fallback.to_string()))
    };
    match job.status {
        TransferStatus::Completed => Some(Ok(())),
        TransferStatus::Failed => Some(failure("The transfer failed")),
        TransferStatus::Cancelled => Some(failure("Transfer cancelled")),
        // Only the user can supply what is missing; the supervisor reports it.
        TransferStatus::WaitingForUnlock => {
            Some(failure("[VAULT_LOCKED] Unlock the vault to continue"))
        }
        // The queue paused it for a reason the user did not choose.
        TransferStatus::Paused if job.error_category.is_some() => {
            Some(failure("The transfer was paused"))
        }
        _ => None,
    }
}

pub(super) fn apply_rate_limit(job: &mut TransferJob, at: i64) {
    job.speed_bytes_per_sec = 0;
    job.status = TransferStatus::Cooldown;
    job.retry_at = Some(at);
    job.error_category = Some(TransferErrorCategory::RateLimit);
    job.error = Some("Waiting for Telegram's shared rate limit".into());
}

pub(crate) fn apply_failure(job: &mut TransferJob, error: String, now: i64) {
    job.speed_bytes_per_sec = 0;
    job.retry_at = None;
    job.error_category = Some(classify_failure(&error));
    if error.contains("VAULT_LOCKED") || error.contains("KEY_REQUIRED") {
        job.status = TransferStatus::WaitingForUnlock;
        job.error = Some(error);
        return;
    }
    if let Some(seconds) = flood_wait_seconds(&error) {
        apply_rate_limit(job, app_commands::flood::deadline(seconds, now));
        return;
    }
    if error.contains("ACCOUNT_") {
        job.status = TransferStatus::Paused;
    } else if error.contains("Client not connected") {
        job.status = TransferStatus::WaitingForNetwork;
    } else if error.contains("Transfer cancelled") {
        job.status = TransferStatus::Cancelled;
    } else if job.error_category == Some(TransferErrorCategory::Network) {
        // A dropped connection is usually temporary. Retry a few times with
        // growing waits before asking the user to step in.
        match NETWORK_RETRY_BACKOFF_SECS.get(job.network_retries as usize) {
            Some(wait) => {
                job.network_retries += 1;
                job.status = TransferStatus::Cooldown;
                job.retry_at = Some(now.saturating_add(wait * 1_000));
            }
            None => job.status = TransferStatus::Failed,
        }
    } else {
        job.status = TransferStatus::Failed;
    }
    job.error = Some(error);
}

pub(super) fn classify_failure(error: &str) -> TransferErrorCategory {
    let lower = error.to_lowercase();
    if error.contains("ACCOUNT_") {
        TransferErrorCategory::Account
    } else if error.contains("VAULT_LOCKED") || error.contains("KEY_REQUIRED") {
        TransferErrorCategory::Unlock
    } else if flood_wait_seconds(error).is_some() {
        TransferErrorCategory::RateLimit
    } else if lower.contains("cancelled") {
        TransferErrorCategory::Cancelled
    } else if lower.contains("no such file") || lower.contains("not found") {
        TransferErrorCategory::SourceMissing
    } else if lower.contains("no space")
        || lower.contains("disk full")
        || lower.contains("permission denied")
    {
        TransferErrorCategory::Storage
    } else if lower.contains("integrity")
        || lower.contains("authentication failed")
        || lower.contains("verification")
    {
        TransferErrorCategory::Integrity
    } else if lower.contains("network")
        || lower.contains("connection")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("broken pipe")
        || lower.contains("reset by peer")
        || lower.contains("unexpected eof")
        || lower.contains("early eof")
        || lower.contains("temporarily unavailable")
        || lower.contains("client not connected")
    {
        TransferErrorCategory::Network
    } else {
        TransferErrorCategory::Other
    }
}
