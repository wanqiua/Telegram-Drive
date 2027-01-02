//! One registry owns request cancellation, category locks and live cache paths.
use super::admission::{cache_entries, kept, orphan_age, private_directory, temporary};
use crate::workspace::{
    cache_core::{self, state as cache_state, Clearing},
    AccountGuard,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use tauri::Manager;
use tokio::sync::{Mutex, RwLock, Semaphore};

static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> = OnceLock::new();
pub(super) static READERS: OnceLock<Semaphore> = OnceLock::new();
pub(super) static ASSET_READERS: OnceLock<Arc<Semaphore>> = OnceLock::new();
static CATEGORY_LOCKS: OnceLock<std::sync::Mutex<HashMap<PathBuf, Arc<RwLock<()>>>>> =
    OnceLock::new();
static REQUESTS: OnceLock<std::sync::Mutex<HashMap<String, PendingRequest>>> = OnceLock::new();

struct PendingRequest {
    cancelled: Arc<AtomicBool>,
    directory: PathBuf,
}
pub fn active_paths() -> HashSet<PathBuf> {
    cache_core::active_paths()
}
pub(super) fn category_lock(directory: &Path) -> Arc<RwLock<()>> {
    CATEGORY_LOCKS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(directory.into())
        .or_insert_with(|| Arc::new(RwLock::new(())))
        .clone()
}

pub(crate) struct ActivePath {
    path: PathBuf,
    token: String,
    pub(super) disposable: AtomicBool,
    pub(super) cleanup_pin: AtomicBool,
}
impl ActivePath {
    pub(super) fn new(path: PathBuf, token: String, disposable: bool) -> Self {
        cache_state().paths.insert(path.clone(), token.clone());
        Self {
            path,
            token,
            disposable: AtomicBool::new(disposable),
            cleanup_pin: AtomicBool::new(false),
        }
    }
}
impl Drop for ActivePath {
    fn drop(&mut self) {
        let mut state = cache_state();
        let owned = state.paths.get(&self.path) == Some(&self.token);
        let disposable = self.disposable.load(Ordering::SeqCst);
        let cleanup_pin = self.cleanup_pin.load(Ordering::SeqCst);
        if owned && disposable {
            // Clear and admission enumerate while holding this same registry
            // lock. Finish the unlink before making this path unowned, so a
            // collected entry cannot disappear between their scan and delete.
            let _ = std::fs::remove_file(&self.path);
            if cleanup_pin {
                let _ = std::fs::remove_file(self.path.with_extension("pin"));
            }
        }
        if owned {
            state.paths.remove(&self.path);
        }
        drop(state);
        #[cfg(feature = "native-e2e")]
        if owned && disposable && !cleanup_pin {
            super::native_fixture::cleanup_after_registry_release(&self.path);
        }
        #[cfg(feature = "native-e2e")]
        if owned && disposable && !cleanup_pin {
            super::native_fixture::cleanup_after_file_remove(&self.path);
        }
    }
}

fn requests() -> std::sync::MutexGuard<'static, HashMap<String, PendingRequest>> {
    REQUESTS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
pub(crate) struct Request {
    key: String,
    pub(super) token: String,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) directory: PathBuf,
    pub(super) epoch: u64,
}
impl Request {
    pub(super) fn new(owner: &str, id: Option<String>, directory: PathBuf) -> Result<Self, String> {
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if id.is_empty() || id.len() > 128 {
            return Err("Invalid preview request".into());
        }
        let key = format!("{owner}:{id}");
        let state = cache_state();
        let cancelled = Arc::new(AtomicBool::new(state.clearing.contains_key(&directory)));
        if let Some(old) = requests().insert(
            key.clone(),
            PendingRequest {
                cancelled: cancelled.clone(),
                directory: directory.clone(),
            },
        ) {
            old.cancelled.store(true, Ordering::SeqCst);
        }
        let epoch = state.epoch(&directory);
        drop(state);
        Ok(Self {
            key,
            directory,
            epoch,
            token: uuid::Uuid::new_v4().to_string(),
            cancelled,
        })
    }
    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst) || !cache_state().valid(&self.directory, self.epoch)
    }
    pub(super) async fn interrupted(&self, account: &AccountGuard) -> String {
        loop {
            if self.cancelled() {
                return "CANCELLED".into();
            }
            if let Err(error) = account.validate() {
                return error;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut active = requests();
        if active
            .get(&self.key)
            .is_some_and(|value| Arc::ptr_eq(&value.cancelled, &self.cancelled))
        {
            active.remove(&self.key);
        }
    }
}
pub fn cancel_owner(owner: i64) {
    let prefix = format!("{owner}:");
    for (key, request) in requests().iter() {
        if key.starts_with(&prefix) {
            request.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
pub async fn cmd_workspace_cancel_asset(
    app: tauri::AppHandle,
    owner_id: String,
    request_id: String,
) -> Result<(), String> {
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    cancel_request(&account, &request_id).map(|_| ())
}

pub(crate) fn cancel_request(account: &AccountGuard, id: &str) -> Result<bool, String> {
    account.validate()?;
    if let Some(request) = requests().get(&format!("{}:{id}", account.owner)) {
        request.cancelled.store(true, Ordering::SeqCst);
        Ok(true)
    } else {
        Ok(false)
    }
}

pub async fn clear_owner(app: &tauri::AppHandle, owner: i64, category: &str) -> Result<(), String> {
    let cache = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    clear_at(&root, &cache, owner, category).await
}
pub(crate) async fn clear_at(
    root: &Path,
    cache: &Path,
    owner: i64,
    category: &str,
) -> Result<(), String> {
    cache_core::register(cache, None)?;
    if !["previews", "thumbnails", "staging"].contains(&category) {
        return Err("Unknown cache category".into());
    }
    if category != "staging" {
        crate::external_files::invalidate_account(root, owner)?;
    }
    let categories = if category == "staging" {
        vec!["previews", "thumbnails"]
    } else {
        vec![category]
    };
    for category_name in categories {
        let directory = private_directory(
            cache,
            &["previews", "workspace", &owner.to_string(), category_name],
            false,
        )?;
        clear_directory(&directory, category == "staging").await?;
    }
    Ok(())
}

async fn clear_directory(directory: &Path, staging_only: bool) -> Result<(), String> {
    let directory = directory.to_path_buf();
    if staging_only {
        return tokio::task::spawn_blocking(move || {
            let active = cache_state();
            for (path, meta) in cache_entries(&directory)? {
                if temporary(&path) && orphan_age(&meta) && !active.paths.contains_key(&path) {
                    std::fs::remove_file(path).map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    // Invalidate synchronously before waiting; retain both gates through deletion.
    let clearing = Clearing::new(&directory);
    for request in requests().values() {
        if request.directory == directory {
            request.cancelled.store(true, Ordering::SeqCst);
        }
    }
    let exclusive = category_lock(&directory).write_owned().await;
    tokio::task::spawn_blocking(move || {
        let _clearing = clearing;
        let _exclusive = exclusive;
        #[cfg(feature = "native-e2e")]
        super::native_fixture::cleanup_before_clear(&directory)?;
        let _mutation = cache_state();
        let entries = cache_entries(&directory)?;
        #[cfg(feature = "native-e2e")]
        super::native_fixture::cleanup_after_snapshot(&directory, &entries)?;
        for (path, _) in entries {
            if !kept(&path) {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn file_lock(key: String) -> Arc<Mutex<()>> {
    let mut locks = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .await;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(|lock| lock.upgrade()) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}
