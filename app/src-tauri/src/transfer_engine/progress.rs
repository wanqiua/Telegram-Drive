//! progress responsibilities of the durable transfer engine.
use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct ProgressPayload {
    pub(super) id: String,
    pub(super) percent: u8,
    pub(super) uploaded_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) speed_bytes_per_sec: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct RemoteProgressPayload {
    pub(super) id: String,
    pub(super) phase: TransferStatus,
    pub(super) percent: u8,
    pub(super) speed: u64,
    pub(super) uploaded_bytes: u64,
    pub(super) total_bytes: u64,
}

impl TransferEngine {
    pub(super) fn install_progress_listeners(self: &Arc<Self>) {
        let engine = self.clone();
        self.app.listen("upload-progress", move |event| {
            if let Ok(payload) = serde_json::from_str::<ProgressPayload>(event.payload()) {
                let engine = engine.clone();
                let epoch = crate::workspace::database_epoch();
                tauri::async_runtime::spawn(async move {
                    engine
                        .record_progress(
                            (epoch, payload.id),
                            Some(TransferStatus::Uploading),
                            payload.percent,
                            payload.uploaded_bytes,
                            payload.total_bytes,
                            payload.speed_bytes_per_sec,
                        )
                        .await;
                });
            }
        });

        let engine = self.clone();
        self.app.listen("download-progress", move |event| {
            if let Ok(payload) = serde_json::from_str::<ProgressPayload>(event.payload()) {
                let engine = engine.clone();
                let epoch = crate::workspace::database_epoch();
                tauri::async_runtime::spawn(async move {
                    engine
                        .record_progress(
                            (epoch, payload.id),
                            Some(TransferStatus::Downloading),
                            payload.percent,
                            payload.uploaded_bytes,
                            payload.total_bytes,
                            payload.speed_bytes_per_sec,
                        )
                        .await;
                });
            }
        });

        let engine = self.clone();
        self.app.listen("remote-upload-progress", move |event| {
            if let Ok(payload) = serde_json::from_str::<RemoteProgressPayload>(event.payload()) {
                let engine = engine.clone();
                let epoch = crate::workspace::database_epoch();
                tauri::async_runtime::spawn(async move {
                    engine
                        .record_progress(
                            (epoch, payload.id),
                            Some(payload.phase),
                            payload.percent,
                            payload.uploaded_bytes,
                            payload.total_bytes,
                            payload.speed,
                        )
                        .await;
                });
            }
        });
    }

    pub(super) async fn record_progress(
        &self,
        (epoch, id): (u64, String),
        phase: Option<TransferStatus>,
        progress: u8,
        transferred_bytes: u64,
        total_bytes: u64,
        _speed_bytes_per_sec: u64,
    ) {
        let _mutation = self.mutation_lock.lock().await;
        if epoch != crate::workspace::database_epoch()
            || !self.active.lock().await.contains_key(&id)
        {
            return;
        }
        let mut rates = self.rates.lock().await;
        let updated = {
            let mut jobs = self.jobs.write().await;
            let Some(job) = jobs.get_mut(&id) else {
                return;
            };
            if !job.status.is_active() {
                return;
            }
            let previous_phase = job.status;
            if let Some(phase) = phase {
                job.status = phase;
            }
            let continuing = previous_phase == job.status && job.total_bytes == total_bytes;
            job.progress = if continuing {
                job.progress.max(progress)
            } else {
                progress
            };
            // Resume readers consume already uploaded prefixes again to rebuild
            // their digest. Those historical bytes are not new network traffic.
            job.transferred_bytes = if continuing {
                job.transferred_bytes.max(transferred_bytes)
            } else {
                transferred_bytes
            };
            job.total_bytes = total_bytes;
            let now = std::time::Instant::now();
            job.speed_bytes_per_sec = rates
                .entry(id.clone())
                .or_insert_with(|| {
                    crate::transfer_rate::TransferRate::new(now, job.transferred_bytes)
                })
                .sample(now, job.transferred_bytes);
            job.revision = job.revision.saturating_add(1);
            job.updated_at = now_millis();
            job.clone()
        };
        drop(rates);
        // The interface gets every update; the database gets a checkpoint.
        // Each write is a synchronous commit, so writing all of them made the
        // disk the busiest part of a fast transfer.
        let checkpoint_due = {
            let mut checkpoints = self.progress_checkpoints.lock().await;
            let due = checkpoints
                .get(&updated.id)
                .is_none_or(|last| last.elapsed() >= PROGRESS_CHECKPOINT_INTERVAL);
            if due {
                checkpoints.insert(updated.id.clone(), std::time::Instant::now());
            }
            due
        };
        if checkpoint_due {
            self.persist_and_emit(updated).await;
        } else {
            self.emit_job(&updated);
        }
    }
}
