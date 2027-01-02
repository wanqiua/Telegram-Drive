//! activity responsibilities of the durable transfer engine.
use super::*;

pub(super) fn protected_activity_metadata(job: &TransferJob) -> bool {
    job.protection_mode
        .as_deref()
        .is_some_and(|mode| mode != "standard")
        || (job.protect_metadata == Some(true)
            && job.protection_mode.as_deref() != Some("standard"))
        || matches!(
            job.status,
            TransferStatus::WaitingForUnlock
                | TransferStatus::Encrypting
                | TransferStatus::Decrypting
        )
}

pub(super) fn activity_projection(job: &TransferJob) -> TransferJob {
    let mut projected = job.clone();
    projected.publication_random_id = None;
    projected.publication_proof = None;
    projected.scheduled_post = None;
    if protected_activity_metadata(job) {
        // The queue keeps its retry inputs privately. Activity receives no
        // protected names, source URLs, paths, sizes, or raw failure payloads.
        projected.filename.clear();
        projected.path = None;
        projected.url = None;
        projected.save_path = None;
        projected.sync_path = None;
        projected.temp_zip_path = None;
        projected.error = None;
        projected.total_bytes = 0;
        projected.transferred_bytes = 0;
        projected.speed_bytes_per_sec = 0;
    }
    projected
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyTransfer {
    pub(super) id: String,
    pub(super) filename: String,
    pub(super) direction: TransferDirection,
    pub(super) kind: TransferKind,
    pub(super) status: TransferStatus,
    pub(super) created_at: i64,
    pub(super) total_bytes: u64,
    pub(super) can_adopt: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferActivitySnapshot {
    pub(super) owner_id: String,
    pub(super) total_jobs: usize,
    pub(super) jobs: Vec<TransferJob>,
    pub(super) legacy: Vec<LegacyTransfer>,
}

pub(super) fn adopt_legacy(job: &TransferJob, owner: &str) -> Result<TransferJob, String> {
    if job.owner_id.is_some() {
        return Err("Only unassigned transfers can be reviewed".into());
    }
    if job.direction == TransferDirection::Download && job.status != TransferStatus::Completed {
        return Err(
            "Requeue unfinished legacy downloads from the current account's file list".into(),
        );
    }
    let mut adopted = job.clone();
    adopted.owner_id = Some(owner.into());
    if !adopted.status.is_terminal() || adopted.status != TransferStatus::Completed {
        adopted.status = TransferStatus::Paused;
    }
    adopted.error = None;
    adopted.error_category = None;
    adopted.retry_at = None;
    adopted.speed_bytes_per_sec = 0;
    adopted.revision = adopted.revision.saturating_add(1);
    adopted.updated_at = now_millis();
    Ok(adopted)
}

#[tauri::command]
pub async fn cmd_transfer_activity(
    owner_id: String,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<TransferActivitySnapshot, String> {
    let account = engine.account(Some(&owner_id))?;
    let records = engine.jobs.read().await;
    activity_for_account(&account, &records)
}

pub(crate) fn activity_for_account(
    account: &AccountGuard,
    records: &HashMap<String, TransferJob>,
) -> Result<TransferActivitySnapshot, String> {
    let owner_id = account.owner.to_string();
    let mut jobs: Vec<_> = records
        .values()
        .filter(|job| job.owner_id.as_deref() == Some(&owner_id))
        .map(activity_projection)
        .collect();
    jobs.sort_by_key(|job| std::cmp::Reverse((job.updated_at, job.queue_position)));
    let total_jobs = jobs.len();
    jobs.truncate(500);
    let legacy = records
        .values()
        .filter(|job| job.owner_id.is_none())
        .map(|job| LegacyTransfer {
            id: job.id.clone(),
            filename: if protected_activity_metadata(job) {
                String::new()
            } else {
                job.filename.clone()
            },
            direction: job.direction,
            kind: job.kind,
            status: job.status,
            created_at: job.created_at,
            total_bytes: if protected_activity_metadata(job) {
                0
            } else {
                job.total_bytes
            },
            can_adopt: job.direction == TransferDirection::Upload
                || job.status == TransferStatus::Completed,
        })
        .collect();
    account.validate()?;
    Ok(TransferActivitySnapshot {
        owner_id,
        total_jobs,
        jobs,
        legacy,
    })
}

#[tauri::command]
pub async fn cmd_transfer_adopt_legacy(
    owner_id: String,
    ids: Vec<String>,
    confirmed_ownership: bool,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<(), String> {
    if !confirmed_ownership {
        return Err("Confirm that these transfers belong to the current account".into());
    }
    let _mutation = engine.mutation_lock.lock().await;
    let account = engine.account(Some(&owner_id))?;
    let mut jobs = engine.jobs.write().await;
    let updates = ids
        .iter()
        .map(|id| {
            jobs.get(id)
                .ok_or_else(|| "Legacy transfer was not found".into())
                .and_then(|job| adopt_legacy(job, &owner_id))
        })
        .collect::<Result<Vec<_>, String>>()?;
    account.validate()?;
    commit_jobs(&engine.store, &mut jobs, &updates).await?;
    for job in &updates {
        engine.emit_job(job);
    }
    engine.notify.notify_one();
    Ok(())
}

#[tauri::command]
pub async fn cmd_transfer_discard_legacy(
    owner_id: String,
    ids: Vec<String>,
    engine: State<'_, Arc<TransferEngine>>,
) -> Result<(), String> {
    let _mutation = engine.mutation_lock.lock().await;
    let account = engine.account(Some(&owner_id))?;
    let mut jobs = engine.jobs.write().await;
    if ids
        .iter()
        .any(|id| jobs.get(id).is_none_or(|job| job.owner_id.is_some()))
    {
        return Err("Only unassigned queue records can be discarded".into());
    }
    account.validate()?;
    engine.store.delete_many(&ids).await?;
    for id in ids {
        jobs.remove(&id);
        engine.prompt_tokens.lock().await.remove(&id);
    }
    engine.notify.notify_one();
    // Source files and download destinations are never deleted by record removal.
    Ok(())
}
