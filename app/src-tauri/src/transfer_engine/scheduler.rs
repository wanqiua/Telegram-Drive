//! scheduler responsibilities of the durable transfer engine.
use super::*;

impl TransferEngine {
    pub(super) async fn schedule_once(self: &Arc<Self>) -> Option<i64> {
        if self.shutting_down.load(Ordering::Acquire) {
            return None;
        }
        let _mutation = self.mutation_lock.lock().await;
        if self.profile_paused.load(Ordering::Acquire) {
            return None;
        }
        // Failed final checkpoints retry metadata only, never the external operation.
        let retries: Vec<_> = self
            .pending_commits
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        for mut job in retries {
            job.revision = job.revision.saturating_add(1);
            job.persistence_pending = false;
            let mut jobs = self.jobs.write().await;
            if commit_jobs(&self.store, &mut jobs, &[job.clone()])
                .await
                .is_ok()
            {
                self.pending_commits.lock().await.remove(&job.id);
                drop(jobs);
                self.emit_job(&job);
                if job.status == TransferStatus::Completed {
                    self.cleanup_temporary_source(&job).await;
                }
            }
        }
        // Retry failed metadata commits only while there is work to save.
        let checkpoint = (!self.pending_commits.lock().await.is_empty())
            .then(|| now_millis().saturating_add(5000));
        if self.jobs.read().await.is_empty() {
            return checkpoint;
        }
        let Ok(account) = self.account(None) else {
            return checkpoint;
        };
        let connected = self
            .app
            .state::<TelegramState>()
            .client
            .lock()
            .await
            .is_some();
        #[cfg(feature = "native-e2e")]
        let connected = connected
            || self
                .app
                .try_state::<crate::native_e2e::flood_wait::Transport>()
                .is_some();
        if !connected {
            return checkpoint;
        }
        let limits = *self.limits.read().await;
        let mut active = self.active.lock().await;
        let mut jobs = self.jobs.write().await;
        // This map is loaded from SQLite. Timers use committed records
        // only, excluding paused, active and foreign jobs. A deadline that
        // expires while claiming remains eligible for the next iteration.
        let now = now_millis();
        let owner = account.owner.to_string();
        let state = self.app.state::<TelegramState>();
        let mut shared = state.flood_deadline(&account).ok()?;
        let mut delayed = None::<i64>;
        let mut work = false;
        for job in jobs
            .values()
            .filter(|j| j.owner_id.as_deref() == Some(owner.as_str()))
        {
            if job.error_category == Some(TransferErrorCategory::RateLimit) {
                if let Some(at) = job.retry_at.filter(|at| *at > shared) {
                    shared = state.extend_flood(&account, at).ok()?;
                }
            }
            if job.persistence_pending || active.contains_key(&job.id) {
                continue;
            }
            match job.status {
                TransferStatus::Pending | TransferStatus::WaitingForNetwork => work = true,
                TransferStatus::Cooldown => {
                    if let Some(at) = job.retry_at {
                        work = true;
                        if at > now {
                            delayed = Some(delayed.map_or(at, |first| first.min(at)));
                        }
                    }
                }
                _ => {}
            }
        }
        if shared > now {
            return [checkpoint, work.then_some(shared)]
                .into_iter()
                .flatten()
                .min();
        }
        let updates = claim_ready_jobs(
            &self.store,
            &mut jobs,
            &mut active,
            &account,
            limits,
            connected,
        )
        .await;
        drop(jobs);
        drop(active);
        for job in updates {
            self.emit_job(&job);
            if job.status == TransferStatus::Paused {
                continue;
            }
            let engine = self.clone();
            let scoped = job
                .publication_random_id
                .filter(|_| job.strict_publication || job.scheduled_post.is_some())
                .map(|id| {
                    let checkpoint = crate::scheduled_publication::Checkpoint {
                        engine: engine.clone(),
                        account: account.clone(),
                        job_id: job.id.clone(),
                        folder_id: job.folder_id,
                        publication_id: id,
                        pending: Mutex::new(job.scheduled_post),
                    };
                    let receipts = self.app.state::<TelegramState>().scheduled_receipts.clone();
                    (checkpoint, receipts)
                });
            let owner = account.owner;
            tauri::async_runtime::spawn(async move {
                let publication_id = job.publication_random_id;
                let replay = job.publication_replay;
                // The upload task-local scopes each own their future. Pass one
                // pinned job through them instead of copying the complete transfer
                // state machine into every wrapper on the worker stack.
                let execution = Box::pin(engine.execute(job));
                if let Some(id) = publication_id {
                    let upload =
                        crate::upload_publication::with_upload_id(owner, id, replay, execution);
                    if let Some((checkpoint, receipts)) = scoped {
                        receipts.with_strict_order(checkpoint.run(upload)).await;
                    } else {
                        upload.await;
                    }
                } else {
                    execution.await;
                }
            });
        }
        [checkpoint, delayed].into_iter().flatten().min()
    }
}

/// Reserve runnable work in SQLite before giving it to the transport.
/// A failed intent write pauses those jobs in memory and starts no transfer.
pub(crate) async fn claim_ready_jobs(
    store: &TransferStore,
    jobs: &mut HashMap<String, TransferJob>,
    active: &mut HashMap<String, TransferDirection>,
    account: &AccountGuard,
    limits: TransferLimits,
    connected: bool,
) -> Vec<TransferJob> {
    if !connected {
        return Vec::new();
    }
    let owner = account.owner.to_string();
    let upload_count = active
        .values()
        .filter(|&&direction| direction == TransferDirection::Upload)
        .count();
    let mut uploads = limits.uploads.saturating_sub(upload_count);
    let mut downloads = limits.downloads.saturating_sub(active.len() - upload_count);
    if limits.strict_upload_order
        && active.iter().any(|(id, direction)| {
            *direction == TransferDirection::Upload
                && jobs
                    .get(id)
                    .is_none_or(|job| job.owner_id.as_deref() == Some(&owner))
        })
    {
        uploads = 0;
    }
    if uploads == 0 && downloads == 0 {
        return Vec::new();
    }

    let now = now_millis();
    let mut head: Option<(&TransferJob, bool)> = None;
    let mut candidates: Vec<_> = jobs
        .values()
        .filter_map(|job| {
            if job.owner_id.as_deref() != Some(&owner) {
                return None;
            }
            let ready = !job.persistence_pending
                && !active.contains_key(&job.id)
                && (matches!(
                    job.status,
                    TransferStatus::Pending | TransferStatus::WaitingForNetwork
                ) || (job.status == TransferStatus::Cooldown
                    && job.retry_at.is_some_and(|at| at <= now)));
            if limits.strict_upload_order && job.direction == TransferDirection::Upload {
                // Only one upload can be claimed. Find its head in one pass so a
                // large paused queue is not re-sorted on every scheduler wakeup.
                let unresolved = job.persistence_pending
                    || !matches!(
                        job.status,
                        TransferStatus::Completed | TransferStatus::Cancelled
                    );
                if unresolved
                    && head.is_none_or(|(first, _)| job.queue_order() < first.queue_order())
                {
                    head = Some((job, ready));
                }
                None
            } else {
                ready.then_some((job, true))
            }
        })
        .collect();
    candidates.extend(head);
    candidates
        .sort_unstable_by(|(left, _), (right, _)| left.queue_order().cmp(&right.queue_order()));
    let mut selected = Vec::new();
    for (job, ready) in candidates {
        if uploads == 0 && downloads == 0 {
            break;
        }
        let slots = match job.direction {
            TransferDirection::Upload => &mut uploads,
            TransferDirection::Download => &mut downloads,
        };
        if *slots == 0 {
            continue;
        }
        if ready {
            let mut next = job.clone();
            if next.direction == TransferDirection::Upload {
                next.publication_replay = next.publication_random_id.is_some();
                next.strict_publication = limits.strict_upload_order;
                next.publication_random_id.get_or_insert_with(rand::random);
            }
            next.status = if job.kind == TransferKind::LocalUpload {
                TransferStatus::Uploading
            } else {
                TransferStatus::Downloading
            };
            next.error = None;
            next.error_category = None;
            next.retry_at = None;
            next.speed_bytes_per_sec = 0;
            next.revision = next.revision.saturating_add(1);
            next.updated_at = now;
            selected.push(next);
            *slots -= 1;
        }
    }
    if selected.is_empty() || account.validate().is_err() {
        return Vec::new();
    }
    if let Err(error) = commit_jobs(store, jobs, &selected).await {
        if error.starts_with("ACCOUNT_") {
            return Vec::new();
        }
        return selected
            .into_iter()
            .filter_map(|selection| {
                let job = jobs.get_mut(&selection.id)?;
                job.status = TransferStatus::Paused;
                job.error = Some(error.clone());
                job.error_category = Some(TransferErrorCategory::Persistence);
                job.revision = job.revision.saturating_add(1);
                Some(job.clone())
            })
            .collect();
    }
    for job in &selected {
        active.insert(job.id.clone(), job.direction);
    }
    selected
}
