//! store responsibilities of the durable transfer engine.
use super::*;

const DATABASE_SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;
PRAGMA busy_timeout = 5000;
CREATE TABLE IF NOT EXISTS transfer_schema (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);
INSERT OR IGNORE INTO transfer_schema (version, applied_at)
VALUES (1, CAST(strftime('%s', 'now') AS INTEGER));
CREATE TABLE IF NOT EXISTS transfer_jobs (
    id TEXT PRIMARY KEY NOT NULL,
    direction TEXT NOT NULL CHECK(direction IN ('upload', 'download')),
    status TEXT NOT NULL,
    queue_position INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS transfer_tombstones (id TEXT PRIMARY KEY NOT NULL);
CREATE INDEX IF NOT EXISTS idx_transfer_jobs_schedule
ON transfer_jobs(direction, status, queue_position);
"#;

#[derive(Clone)]
pub(crate) struct TransferStore {
    pub(super) connection: Arc<Mutex<sqlite::Connection>>,
}

impl TransferStore {
    pub(crate) fn open(path: &Path) -> Result<(Self, Vec<TransferJob>), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let connection = crate::multipart::journal::open(path)?;
        connection
            .execute(DATABASE_SCHEMA)
            .map_err(|error| format!("Could not initialize transfer database: {error}"))?;
        Self::maintain_tombstones(&connection, crate::app_time::unix_seconds())?;
        let mut jobs = Self::load_all_from(&connection)?;
        // A supervised transfer belongs to an operation that ended with the
        // previous process. Its supervisor plans the work again; a leftover
        // record must not run, or be resumed by hand, without it.
        for orphan in jobs.iter().filter(|job| job.origin.is_some()) {
            let mut remove = connection
                .prepare("DELETE FROM transfer_jobs WHERE id = ?")
                .map_err(|error| error.to_string())?;
            remove
                .bind((1, orphan.id.as_str()))
                .map_err(|error| error.to_string())?;
            remove.next().map_err(|error| error.to_string())?;
        }
        jobs.retain(|job| job.origin.is_none());
        for job in &mut jobs {
            if recover_after_restart(job) {
                Self::upsert_on(&connection, job)?;
            }
        }
        Ok((
            Self {
                connection: Arc::new(Mutex::new(connection)),
            },
            jobs,
        ))
    }

    /// Date tombstones and drop the ones past their retention. Databases
    /// written by earlier releases have no date column; it is added in place
    /// and stays compatible with those releases, which never read it.
    pub(super) fn maintain_tombstones(
        connection: &sqlite::Connection,
        now: i64,
    ) -> Result<(), String> {
        let mut columns = connection
            .prepare("PRAGMA table_info(transfer_tombstones)")
            .map_err(|e| e.to_string())?;
        let mut dated = false;
        while columns.next().map_err(|e| e.to_string())? == SqliteState::Row {
            if columns.read::<String, _>(1).map_err(|e| e.to_string())? == "removed_at" {
                dated = true;
            }
        }
        drop(columns);
        if !dated {
            connection
                .execute("ALTER TABLE transfer_tombstones ADD COLUMN removed_at INTEGER")
                .map_err(|e| format!("Could not update transfer database: {e}"))?;
        }
        for sql in [
            "UPDATE transfer_tombstones SET removed_at = ?1 WHERE removed_at IS NULL",
            "DELETE FROM transfer_tombstones WHERE removed_at < ?1",
        ] {
            let mut statement = connection.prepare(sql).map_err(|e| e.to_string())?;
            let bound = if sql.starts_with("UPDATE") {
                now
            } else {
                now.saturating_sub(TOMBSTONE_RETENTION_SECS)
            };
            statement.bind((1, bound)).map_err(|e| e.to_string())?;
            statement.next().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn load_all_from(
        connection: &sqlite::Connection,
    ) -> Result<Vec<TransferJob>, String> {
        let mut statement = connection
            .prepare(
                "SELECT payload_json FROM transfer_jobs ORDER BY queue_position, created_at, id",
            )
            .map_err(|error| error.to_string())?;
        let mut jobs = Vec::new();
        while statement.next().map_err(|error| error.to_string())? == SqliteState::Row {
            let payload = statement
                .read::<String, _>(0)
                .map_err(|error| error.to_string())?;
            jobs.push(
                serde_json::from_str(&payload)
                    .map_err(|error| format!("Invalid durable transfer record: {error}"))?,
            );
        }
        Ok(jobs)
    }

    pub(crate) async fn upsert(&self, job: &TransferJob) -> Result<(), String> {
        let connection = self.connection.clone();
        let job = job.clone();
        crate::db::with_connection(connection, move |connection| {
            Self::upsert_on(connection, &job)
        })
        .await
    }

    pub(super) fn upsert_on(
        connection: &sqlite::Connection,
        job: &TransferJob,
    ) -> Result<(), String> {
        let mut tombstone = connection
            .prepare("SELECT id FROM transfer_tombstones WHERE id = ?")
            .map_err(|e| e.to_string())?;
        tombstone
            .bind((1, job.id.as_str()))
            .map_err(|e| e.to_string())?;
        if tombstone.next().map_err(|e| e.to_string())? == SqliteState::Row {
            return Err("Transfer was removed; stale updates are rejected".into());
        }
        let payload = serde_json::to_string(job).map_err(|error| error.to_string())?;
        let mut statement = connection
            .prepare(
                "INSERT INTO transfer_jobs
                 (id, direction, status, queue_position, revision, payload_json, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET
                   direction = excluded.direction,
                   status = excluded.status,
                   queue_position = excluded.queue_position,
                   revision = excluded.revision,
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at
                 WHERE excluded.revision >= transfer_jobs.revision",
            )
            .map_err(|error| error.to_string())?;
        statement
            .bind((1, job.id.as_str()))
            .map_err(|e| e.to_string())?;
        statement
            .bind((2, enum_json(&job.direction)?.as_str()))
            .map_err(|e| e.to_string())?;
        statement
            .bind((3, enum_json(&job.status)?.as_str()))
            .map_err(|e| e.to_string())?;
        statement
            .bind((4, job.queue_position))
            .map_err(|e| e.to_string())?;
        statement
            .bind((5, u64_to_i64(job.revision)?))
            .map_err(|e| e.to_string())?;
        statement
            .bind((6, payload.as_str()))
            .map_err(|e| e.to_string())?;
        statement
            .bind((7, job.created_at))
            .map_err(|e| e.to_string())?;
        statement
            .bind((8, job.updated_at))
            .map_err(|e| e.to_string())?;
        statement.next().map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(super) async fn upsert_many(&self, jobs: &[TransferJob]) -> Result<(), String> {
        let connection = self.connection.clone();
        let jobs = jobs.to_vec();
        crate::db::with_connection(connection, move |connection| {
            connection
                .execute("BEGIN IMMEDIATE")
                .map_err(|e| e.to_string())?;
            let result = jobs
                .iter()
                .try_for_each(|job| Self::upsert_on(connection, job));
            match result {
                Ok(()) => match connection.execute("COMMIT") {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let _ = connection.execute("ROLLBACK");
                        Err(error.to_string())
                    }
                },
                Err(error) => {
                    let _ = connection.execute("ROLLBACK");
                    Err(error)
                }
            }
        })
        .await
    }

    pub(crate) async fn delete_many(&self, ids: &[String]) -> Result<(), String> {
        let connection = self.connection.clone();
        let ids = ids.to_vec();
        crate::db::with_connection(connection, move |connection| {
            connection
                .execute("BEGIN IMMEDIATE")
                .map_err(|e| e.to_string())?;
            let removed_at = crate::app_time::unix_seconds();
            let result = (|| {
                for id in &ids {
                    let mut tombstone = connection
                        .prepare(
                            "INSERT OR IGNORE INTO transfer_tombstones(id, removed_at) VALUES (?, ?)",
                        )
                        .map_err(|e| e.to_string())?;
                    tombstone
                        .bind((1, id.as_str()))
                        .map_err(|e| e.to_string())?;
                    tombstone.bind((2, removed_at)).map_err(|e| e.to_string())?;
                    tombstone.next().map_err(|e| e.to_string())?;
                    let mut remove = connection
                        .prepare("DELETE FROM transfer_jobs WHERE id = ?")
                        .map_err(|e| e.to_string())?;
                    remove.bind((1, id.as_str())).map_err(|e| e.to_string())?;
                    remove.next().map_err(|e| e.to_string())?;
                }
                Ok::<(), String>(())
            })();
            match result {
                Ok(()) => match connection.execute("COMMIT") {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let _ = connection.execute("ROLLBACK");
                        Err(error.to_string())
                    }
                },
                Err(error) => {
                    let _ = connection.execute("ROLLBACK");
                    Err(error)
                }
            }
        })
        .await
    }
}

pub(super) fn enum_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value)
        .map(|value| value.trim_matches('"').to_string())
        .map_err(|error| error.to_string())
}

pub(super) fn u64_to_i64(value: u64) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| "Transfer revision overflow".to_string())
}

pub(super) fn recover_after_restart(job: &mut TransferJob) -> bool {
    if job.status.is_active()
        || (job.owner_id.is_none()
            && !job.status.is_terminal()
            && job.status != TransferStatus::Paused)
    {
        job.status = TransferStatus::Paused;
        job.error = Some("Interrupted transfer. Inspect the destination before resuming; publication may already have completed.".into());
        job.error_category = Some(if job.owner_id.is_none() {
            TransferErrorCategory::Account
        } else {
            TransferErrorCategory::Interrupted
        });
        job.retry_at = None;
        job.speed_bytes_per_sec = 0;
    } else {
        return false;
    }
    job.persistence_pending = false;
    job.revision = job.revision.saturating_add(1);
    job.updated_at = now_millis();
    true
}

/// Essential state becomes visible only after its complete SQLite transaction succeeds.
pub(super) async fn commit_jobs(
    store: &TransferStore,
    jobs: &mut HashMap<String, TransferJob>,
    updated: &[TransferJob],
) -> Result<(), String> {
    store
        .upsert_many(updated)
        .await
        .map_err(|error| format!("PERSISTENCE_ERROR: Transfer changes were not saved: {error}"))?;
    for job in updated {
        jobs.insert(job.id.clone(), job.clone());
    }
    Ok(())
}

pub(crate) async fn commit_result(
    store: &TransferStore,
    jobs: &mut HashMap<String, TransferJob>,
    pending: &mut HashMap<String, TransferJob>,
    mut result: TransferJob,
) -> TransferJob {
    result.persistence_pending = false;
    if let Err(error) = commit_jobs(store, jobs, &[result.clone()]).await {
        pending.insert(result.id.clone(), result.clone());
        result.persistence_pending = true;
        result.error = Some(format!("{error}. The transfer result will be saved again; its data will not be transferred again."));
        result.error_category = Some(TransferErrorCategory::Persistence);
        jobs.insert(result.id.clone(), result.clone());
    } else {
        pending.remove(&result.id);
    }
    result
}
