//! Opt-in observations and controlled sources for real cache/process E2E journeys.
use super::{
    coordination::Request,
    source::{AssetInfo, AssetSource},
};
use crate::workspace::{cache_core, store::WorkspaceFile, AccountGuard};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Condvar, Mutex, OnceLock},
    time::Duration,
};

#[cfg(feature = "native-e2e")]
static METADATA_STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "native-e2e")]
static METADATA_FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "native-e2e")]
pub(super) struct MetadataWriteObservation;
#[cfg(feature = "native-e2e")]
impl MetadataWriteObservation {
    pub(super) fn new() -> Self {
        METADATA_STARTED.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
#[cfg(feature = "native-e2e")]
impl Drop for MetadataWriteObservation {
    fn drop(&mut self) {
        METADATA_FINISHED.fetch_add(1, Ordering::SeqCst);
    }
}
#[cfg(feature = "native-e2e")]
pub(crate) fn metadata_finished() -> u64 {
    METADATA_FINISHED.load(Ordering::SeqCst)
}
#[cfg(feature = "native-e2e")]
pub(crate) fn metadata_started() -> u64 {
    METADATA_STARTED.load(Ordering::SeqCst)
}
#[cfg(feature = "native-e2e")]
pub(crate) fn core_busy() -> bool {
    cache_core::busy()
}
#[cfg(feature = "native-e2e")]
pub(super) type FixtureThumbnail = (WorkspaceFile, Arc<dyn AssetSource>);
#[cfg(feature = "native-e2e")]
pub(super) type FixtureThumbnails = HashMap<(PathBuf, i64, String), FixtureThumbnail>;
#[cfg(feature = "native-e2e")]
pub(super) static THUMBNAIL_FIXTURES: OnceLock<std::sync::Mutex<FixtureThumbnails>> =
    OnceLock::new();
#[cfg(feature = "native-e2e")]
pub(crate) fn seed_thumbnail_fixture(
    account: &AccountGuard,
    file: WorkspaceFile,
    source: Box<dyn AssetSource>,
) {
    THUMBNAIL_FIXTURES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            (account.root.clone(), account.owner, file.key.clone()),
            (file, Arc::from(source)),
        );
}
#[cfg(feature = "native-e2e")]
pub(super) struct FixtureThumbnailSource(pub(super) Arc<dyn AssetSource>);
#[cfg(feature = "native-e2e")]
impl AssetSource for FixtureThumbnailSource {
    fn info(&self) -> &AssetInfo {
        self.0.info()
    }
    fn download<'a>(
        &'a self,
        target: &'a Path,
        thumbnail: bool,
        request: &'a Request,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> futures::future::BoxFuture<'a, Result<(), String>> {
        self.0.download(target, thumbnail, request, cancelled)
    }
}

#[cfg(feature = "native-e2e")]
static DECODING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "native-e2e")]
static DECODE_PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "native-e2e")]
pub(crate) struct DecodeObservation;
#[cfg(feature = "native-e2e")]
impl DecodeObservation {
    pub(crate) fn new() -> Self {
        let active = DECODING.fetch_add(1, Ordering::SeqCst) + 1;
        DECODE_PEAK.fetch_max(active, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        Self
    }
}
#[cfg(feature = "native-e2e")]
impl Drop for DecodeObservation {
    fn drop(&mut self) {
        DECODING.fetch_sub(1, Ordering::SeqCst);
    }
}
#[cfg(feature = "native-e2e")]
pub(crate) fn decode_peak() -> usize {
    DECODE_PEAK.load(Ordering::SeqCst)
}

#[cfg(feature = "native-e2e")]
static HEIC_PIN_GATE: std::sync::Mutex<Option<(PathBuf, PathBuf)>> = std::sync::Mutex::new(None);
#[cfg(feature = "native-e2e")]
pub(crate) fn test_heic_pin_gate(started: PathBuf, release: PathBuf) {
    *HEIC_PIN_GATE.lock().unwrap_or_else(|e| e.into_inner()) = Some((started, release));
}
#[cfg(feature = "native-e2e")]
pub(super) fn wait_heic_pin_gate() -> Result<(), String> {
    let gate = HEIC_PIN_GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some((started, release)) = gate {
        std::fs::write(started, b"ready").map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while !release.is_file() {
            if std::time::Instant::now() >= deadline {
                return Err("HEIC pin fixture deadline".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

#[derive(Default)]
struct CleanupRaceState {
    path: Option<PathBuf>,
    unregistered: bool,
    live_after_unregister: bool,
    clear_entered: bool,
    snapshot: bool,
    snapshot_contains: bool,
    removed: bool,
    error: Option<String>,
}

struct CleanupRace {
    directory: PathBuf,
    state: Mutex<CleanupRaceState>,
    wake: Condvar,
}

static CLEANUP_RACE: Mutex<Option<Arc<CleanupRace>>> = Mutex::new(None);

pub(crate) fn configure_cleanup_race(directory: PathBuf) {
    *CLEANUP_RACE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(CleanupRace {
        directory: directory.canonicalize().unwrap_or(directory),
        state: Mutex::new(CleanupRaceState::default()),
        wake: Condvar::new(),
    }));
}

fn cleanup_race(directory: &Path) -> Option<Arc<CleanupRace>> {
    CLEANUP_RACE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .filter(|race| race.directory == directory)
        .cloned()
}

/// Pause only a real canceled source's remaining unlink after its registry
/// lease has ended. A clear snapshots that live file before the worker resumes.
pub(super) fn cleanup_after_registry_release(path: &Path) {
    if path
        .extension()
        .is_none_or(|extension| extension != "source")
    {
        return;
    }
    let Some(directory) = path.parent() else {
        return;
    };
    let Some(race) = cleanup_race(directory) else {
        return;
    };
    if !cache_core::state().clearing.contains_key(directory) {
        return;
    }
    let mut state = race.state.lock().unwrap_or_else(|error| error.into_inner());
    if state.path.as_ref().is_some_and(|selected| selected != path) {
        return;
    }
    state.path = Some(path.into());
    state.unregistered = true;
    state.live_after_unregister = path.is_file();
    race.wake.notify_all();
    if state.live_after_unregister {
        let (mut state, timeout) = race
            .wake
            .wait_timeout_while(state, Duration::from_secs(10), |state| !state.snapshot)
            .unwrap_or_else(|error| error.into_inner());
        if timeout.timed_out() && !state.snapshot {
            state.error = Some("Native cache clear did not reach the live source snapshot".into());
            race.wake.notify_all();
        }
    }
}

pub(super) fn cleanup_after_file_remove(path: &Path) {
    let Some(directory) = path.parent() else {
        return;
    };
    let Some(race) = cleanup_race(directory) else {
        return;
    };
    let mut state = race.state.lock().unwrap_or_else(|error| error.into_inner());
    if state.path.as_deref() == Some(path) {
        state.removed = !path.exists();
        race.wake.notify_all();
    }
}

pub(super) fn cleanup_before_clear(directory: &Path) -> Result<(), String> {
    let Some(race) = cleanup_race(directory) else {
        return Ok(());
    };
    let mut state = race.state.lock().unwrap_or_else(|error| error.into_inner());
    state.clear_entered = true;
    let (mut state, timeout) = race
        .wake
        .wait_timeout_while(state, Duration::from_secs(10), |state| {
            !state.unregistered && state.error.is_none()
        })
        .unwrap_or_else(|error| error.into_inner());
    if timeout.timed_out() && !state.unregistered {
        state.error = Some("Native source did not finish its registry lease during clear".into());
        race.wake.notify_all();
    }
    match &state.error {
        Some(error) => Err(error.clone()),
        None => Ok(()),
    }
}

pub(super) fn cleanup_after_snapshot(
    directory: &Path,
    files: &[(PathBuf, std::fs::Metadata)],
) -> Result<(), String> {
    let Some(race) = cleanup_race(directory) else {
        return Ok(());
    };
    let mut state = race.state.lock().unwrap_or_else(|error| error.into_inner());
    state.snapshot = true;
    state.snapshot_contains = state
        .path
        .as_ref()
        .is_some_and(|selected| files.iter().any(|(path, _)| path == selected));
    if state.live_after_unregister && !state.snapshot_contains {
        state.error = Some("Native clear missed the live unregistered source".into());
    }
    race.wake.notify_all();
    if state.live_after_unregister && state.snapshot_contains {
        let (next, timeout) = race
            .wake
            .wait_timeout_while(state, Duration::from_secs(10), |state| {
                !state.removed && state.error.is_none()
            })
            .unwrap_or_else(|error| error.into_inner());
        state = next;
        if timeout.timed_out() && !state.removed {
            state.error = Some("Native source did not finish its actual unlink".into());
            race.wake.notify_all();
        }
    }
    match &state.error {
        Some(error) => Err(error.clone()),
        None => Ok(()),
    }
}

pub(crate) fn cleanup_race_report() -> serde_json::Value {
    let race = CLEANUP_RACE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(race) = race else {
        return serde_json::Value::Null;
    };
    let state = race.state.lock().unwrap_or_else(|error| error.into_inner());
    serde_json::json!({
        "path": state.path, "unregistered": state.unregistered, "clearEntered": state.clear_entered,
        "liveAfterUnregister": state.live_after_unregister, "snapshot": state.snapshot,
        "snapshotContains": state.snapshot_contains, "removed": state.removed, "error": state.error,
    })
}
