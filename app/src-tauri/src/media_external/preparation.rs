//! Account-bound cancellation and stage progress reuse asset and FFmpeg lifecycles.
use super::{ExternalError, PreparedMedia};
use crate::workspace::AccountGuard;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};
use tokio::sync::Notify;

#[derive(Hash, PartialEq, Eq, Clone)]
struct Key {
    root: PathBuf,
    owner: i64,
    id: String,
}
struct Signal {
    stopped: AtomicBool,
    changed: Notify,
}
const EARLY_CANCEL_TTL: Duration = Duration::from_secs(15);
const EARLY_CANCEL_LIMIT: usize = 64;
#[derive(Default)]
struct Registry {
    active: HashMap<Key, Arc<Signal>>,
    cancelled: HashMap<Key, Instant>,
}
impl Registry {
    fn purge_expired(&mut self) {
        self.cancelled
            .retain(|_, cancelled| cancelled.elapsed() < EARLY_CANCEL_TTL);
    }
    fn remember_cancel(&mut self, key: Key) {
        self.purge_expired();
        if self.cancelled.len() >= EARLY_CANCEL_LIMIT && !self.cancelled.contains_key(&key) {
            if let Some(oldest) = self
                .cancelled
                .iter()
                .min_by_key(|(_, time)| **time)
                .map(|(key, _)| key.clone())
            {
                self.cancelled.remove(&oldest);
            }
        }
        self.cancelled.insert(key, Instant::now());
    }
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

pub(super) struct Preparation {
    pub(super) app: tauri::AppHandle,
    pub(super) account: AccountGuard,
    key: Key,
    signal: Arc<Signal>,
}

impl Preparation {
    pub(super) fn new(
        app: tauri::AppHandle,
        account: AccountGuard,
        id: Option<String>,
    ) -> Result<Self, ExternalError> {
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        crate::temp_artifacts::validate_transfer_id(&id)
            .map_err(|_| ExternalError::new("validate", "INVALID_SELECTION"))?;
        let key = Key {
            root: account.root.clone(),
            owner: account.owner,
            id,
        };
        let signal = Arc::new(Signal {
            stopped: AtomicBool::new(false),
            changed: Notify::new(),
        });
        let mut registry = REGISTRY
            .lock()
            .map_err(|_| ExternalError::new("prepare", "PREPARATION_BUSY"))?;
        registry.purge_expired();
        // Cancellation and registration share a lock. A briefly early IPC
        // cancellation consumes only this exact account/root/request identity.
        if registry.cancelled.remove(&key).is_some() {
            return Err(ExternalError::new("prepare", "CANCELLED"));
        }
        if registry.active.len() >= 4 || registry.active.contains_key(&key) {
            return Err(ExternalError::new("prepare", "PREPARATION_BUSY"));
        }
        registry.active.insert(key.clone(), signal.clone());
        drop(registry);
        Ok(Self {
            app,
            account,
            key,
            signal,
        })
    }
    pub(super) fn check(&self, stage: &'static str) -> Result<(), ExternalError> {
        self.account
            .validate()
            .map_err(|error| ExternalError::from_internal(stage, &error))?;
        if self.signal.stopped.load(Ordering::Acquire) {
            return Err(ExternalError::new(stage, "CANCELLED"));
        }
        Ok(())
    }
    pub(super) fn request_id(&self) -> &str {
        &self.key.id
    }
    pub(super) async fn interrupted(&self, stage: &'static str) -> ExternalError {
        loop {
            let notified = self.signal.changed.notified();
            if let Err(error) = self.check(stage) {
                return error;
            }
            tokio::select! {
                _ = notified => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
                _ = self.account.replaced() => return ExternalError::new(stage, "ACCOUNT_CHANGED"),
            }
        }
    }
    pub(super) fn progress(&self, stage: &'static str, index: Option<usize>, count: Option<usize>) {
        #[derive(Clone, serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Progress<'a> {
            owner_id: String,
            request_id: &'a str,
            stage: &'static str,
            part_index: Option<usize>,
            part_count: Option<usize>,
        }
        let payload = Progress {
            owner_id: self.account.owner.to_string(),
            request_id: &self.key.id,
            stage,
            part_index: index,
            part_count: count,
        };
        let _ = self.app.emit("media-external-progress", &payload);
    }
    fn asset_id(&self) -> String {
        format!("external-{}", self.key.id)
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        self.signal.stopped.store(true, Ordering::Release);
        self.signal.changed.notify_waiters();
        let _ = crate::workspace::assets::cancel_request(&self.account, &self.asset_id());
        if let Ok(mut registry) = REGISTRY.lock() {
            if registry
                .active
                .get(&self.key)
                .is_some_and(|signal| Arc::ptr_eq(signal, &self.signal))
            {
                registry.active.remove(&self.key);
            }
        }
    }
}

pub(super) fn cancel(account: &AccountGuard, id: &str) -> Result<(), ExternalError> {
    account
        .validate()
        .map_err(|error| ExternalError::from_internal("prepare", &error))?;
    crate::temp_artifacts::validate_transfer_id(id)
        .map_err(|_| ExternalError::new("validate", "INVALID_SELECTION"))?;
    let key = Key {
        root: account.root.clone(),
        owner: account.owner,
        id: id.to_string(),
    };
    let mut registry = REGISTRY
        .lock()
        .map_err(|_| ExternalError::new("prepare", "PREPARATION_BUSY"))?;
    registry.purge_expired();
    if let Some(signal) = registry.active.get(&key) {
        signal.stopped.store(true, Ordering::Release);
        signal.changed.notify_waiters();
    } else {
        registry.remember_cancel(key);
    }
    Ok(())
}

pub(super) async fn local_media(
    preparation: &Preparation,
    folder: Option<i64>,
    messages: &[i32],
    local_path: Option<String>,
) -> Result<PreparedMedia, ExternalError> {
    let ffmpeg = if messages.len() > 1 && local_path.is_none() {
        preparation.check("prepare")?;
        Some(
            crate::transcode::detect_ffmpeg(&preparation.app)
                .await
                .ok_or(ExternalError::new("merge", "FFMPEG_REQUIRED"))?,
        )
    } else {
        None
    };
    let mut sources = Vec::new();
    if let Some(path) = local_path {
        sources.push(path);
    } else {
        for (index, message) in messages.iter().enumerate() {
            preparation.check("download")?;
            preparation.progress("download", Some(index), Some(messages.len()));
            let operation = crate::workspace::assets::cmd_workspace_asset(
                preparation.app.clone(),
                preparation.account.owner.to_string(),
                format!(
                    "{}:{message}",
                    folder.map_or_else(|| "saved".into(), |value| value.to_string())
                ),
                false,
                Some(preparation.asset_id()),
                Some(false),
            );
            tokio::pin!(operation);
            let source = tokio::select! {
                biased;
                error = preparation.interrupted("download") => {
                    let _ = crate::workspace::assets::cancel_request(&preparation.account, &preparation.asset_id());
                    // The asset owner finishes deletion and releases its cache reservation.
                    let _ = operation.await; return Err(error);
                },
                source = &mut operation => source.map_err(|error| ExternalError::from_internal("download", &error))?,
            };
            sources.push(source);
        }
    }
    let mut prepared = PreparedMedia::new(String::new());
    for path in sources {
        preparation.check("prepare")?;
        let lease = crate::external_files::open_async(
            preparation.account.clone(),
            preparation
                .app
                .path()
                .app_cache_dir()
                .map_err(|_| ExternalError::new("prepare", "FILE_OPEN_REFUSED"))?,
            path.into(),
        )
        .await
        .map_err(|error| ExternalError::from_internal("prepare", &error))?;
        lease
            .checked(&preparation.account)
            .map_err(|error| ExternalError::from_internal("prepare", &error))?;
        prepared.leases.push(lease);
    }
    preparation.check("prepare")?;
    let paths = prepared
        .leases
        .iter()
        .map(|lease| {
            lease
                .checked(&preparation.account)
                .map_err(|error| ExternalError::from_internal("prepare", &error))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if paths.len() == 1 {
        prepared.target = paths[0].to_string_lossy().into_owned();
        return Ok(prepared);
    }
    let ext = paths[0]
        .extension()
        .and_then(|ext| ext.to_str())
        .ok_or(ExternalError::new("merge", "FORMAT_MISMATCH"))?
        .to_ascii_lowercase();
    if paths.iter().any(|path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_none_or(|value| !value.eq_ignore_ascii_case(&ext))
    }) {
        return Err(ExternalError::new("merge", "FORMAT_MISMATCH"));
    }
    let root = crate::temp_artifacts::staging_root()
        .map_err(|_| ExternalError::new("merge", "FILE_OPEN_REFUSED"))?;
    let size = paths
        .iter()
        .try_fold(0u64, |total, path| {
            std::fs::metadata(path).map(|metadata| total.saturating_add(metadata.len()))
        })
        .map_err(|_| ExternalError::new("merge", "FILE_OPEN_REFUSED"))?;
    crate::workspace::device_cache::ensure_free_space(&root, size)
        .map_err(|error| ExternalError::from_internal("merge", &error))?;
    let ffmpeg = ffmpeg
        .as_deref()
        .ok_or(ExternalError::new("merge", "FFMPEG_REQUIRED"))?;
    preparation.check("merge")?;
    preparation.progress("merge", None, Some(messages.len()));
    let merged = root.join(format!("media-{}.{}", uuid::Uuid::new_v4(), ext));
    let (file, guard) = crate::temp_artifacts::create_staging_file(merged.clone())
        .await
        .map_err(|_| ExternalError::new("merge", "FILE_OPEN_REFUSED"))?;
    drop(file);
    prepared.output = Some(guard);
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let operation = crate::media_split::merge_parts_with_ffmpeg(
        ffmpeg,
        &paths,
        &merged,
        &ext,
        &mut stopped,
        &preparation.account,
    );
    tokio::pin!(operation);
    tokio::select! {
        biased;
        error = preparation.interrupted("merge") => {
            let _ = stop.send(()); let _ = operation.await; return Err(error);
        },
        result = &mut operation => result.map_err(|error| ExternalError::from_internal("merge", &error))?,
    }
    preparation.check("merge")?;
    // The new local artifact receives the same account/content evidence as downloads.
    let account = preparation.account.clone();
    let produced = merged.clone();
    crate::external_files::register_async(account, produced)
        .await
        .map_err(|error| ExternalError::from_internal("merge", &error))?;
    preparation.check("merge")?;
    let lease = crate::external_files::open_async(
        preparation.account.clone(),
        preparation
            .app
            .path()
            .app_cache_dir()
            .map_err(|_| ExternalError::new("prepare", "FILE_OPEN_REFUSED"))?,
        merged.clone(),
    )
    .await
    .map_err(|error| ExternalError::from_internal("prepare", &error))?;
    prepared.leases.push(lease);
    prepared.target = merged.to_string_lossy().into_owned();
    prepared.kind = "movie";
    prepared.part_count = messages.len();
    Ok(prepared)
}
