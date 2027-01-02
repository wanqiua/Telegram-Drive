//! Device-local split storage and volume admission. No setting enters cloud sync.
use crate::workspace::AccountGuard;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};
use tokio::sync::oneshot;

const GIB: u64 = 1024 * 1024 * 1024;
const HEADROOM: u64 = 16 * 1024 * 1024;
const CONFIG_FILE: &str = "media-split-storage.json";
const MAX_ROOTS: usize = 32;
const MAX_METADATA: u64 = 65_536;

#[derive(Clone, Serialize)]
pub(crate) struct StorageConfig {
    pub directory: PathBuf,
    pub uses_system_temp: bool,
    pub max_cache_bytes: u64,
    pub reserve_bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    selected_base: Option<PathBuf>,
    known_roots: Vec<PathBuf>,
    max_cache_bytes: u64,
    reserve_bytes: u64,
}

fn ordinary(path: &Path, directory: bool) -> Result<fs::Metadata, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PATH".into());
        }
    }
    if metadata.is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PATH".into());
    }
    Ok(metadata)
}

fn directory_chain(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("MEDIA_SPLIT_STORAGE_INVALID_DIRECTORY".into());
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => {
                current.push(component.as_os_str());
                ordinary(&current, true)?;
            }
            Component::Normal(name) => {
                current.push(name);
                ordinary(&current, true)?;
            }
            _ => return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PATH".into()),
        }
    }
    path.canonicalize().map_err(|error| error.to_string())
}

fn root_name() -> String {
    #[cfg(unix)]
    {
        format!("telegram-drive-staging-{}", unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        "telegram-drive-staging".into()
    }
}

fn default_root() -> Result<PathBuf, String> {
    let parent = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    Ok(parent.join(root_name()))
}

fn read_saved(app_root: &Path) -> Result<Option<Saved>, String> {
    let path = app_root.join(CONFIG_FILE);
    if !path.try_exists().map_err(|error| error.to_string())? {
        return Ok(None);
    }
    ordinary(&path, false)?;
    let mut bytes = Vec::new();
    File::open(&path)
        .and_then(|file| file.take(MAX_METADATA + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("MEDIA_SPLIT_STORAGE_CONFIG_INVALID".into());
    }
    let value: Saved =
        serde_json::from_slice(&bytes).map_err(|_| "MEDIA_SPLIT_STORAGE_CONFIG_INVALID")?;
    if value.version != 1
        || value.known_roots.len() > MAX_ROOTS
        || !(4 * GIB..=128 * GIB).contains(&value.max_cache_bytes)
        || !(GIB..=32 * GIB).contains(&value.reserve_bytes)
        || value.known_roots.iter().any(|root| {
            !root.is_absolute()
                || root
                    .file_name()
                    .is_none_or(|name| name != root_name().as_str())
        })
    {
        return Err("MEDIA_SPLIT_STORAGE_CONFIG_INVALID".into());
    }
    Ok(Some(value))
}

pub(crate) fn config_at(app_root: &Path) -> Result<StorageConfig, String> {
    ordinary(app_root, true)?;
    let saved = read_saved(app_root)?;
    let directory = match saved
        .as_ref()
        .and_then(|value| value.selected_base.as_ref())
    {
        Some(base) => directory_chain(base)?.join(root_name()),
        None => default_root()?,
    };
    Ok(StorageConfig {
        directory,
        uses_system_temp: saved
            .as_ref()
            .is_none_or(|value| value.selected_base.is_none()),
        max_cache_bytes: saved
            .as_ref()
            .map_or(8 * GIB, |value| value.max_cache_bytes),
        reserve_bytes: saved.as_ref().map_or(2 * GIB, |value| value.reserve_bytes),
    })
}

pub(crate) fn known_roots(app_root: &Path) -> Result<Vec<PathBuf>, String> {
    ordinary(app_root, true)?;
    let mut roots = vec![default_root()?];
    if let Some(saved) = read_saved(app_root)? {
        for root in saved
            .known_roots
            .into_iter()
            .chain(saved.selected_base.map(|base| base.join(root_name())))
        {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    let mut identities = std::collections::HashSet::new();
    roots.retain(|root| identities.insert(root.canonicalize().unwrap_or_else(|_| root.clone())));
    if roots.len() > MAX_ROOTS {
        return Err("MEDIA_SPLIT_STORAGE_HISTORY_LIMIT".into());
    }
    Ok(roots)
}

pub(crate) fn validate_root_at(app_root: &Path, root: &Path) -> Result<PathBuf, String> {
    if !known_roots(app_root)?.iter().any(|known| {
        known == root || known.canonicalize().ok().as_ref() == Some(&root.to_path_buf())
    }) {
        return Err("MEDIA_SPLIT_STORAGE_UNTRUSTED_ROOT".into());
    }
    let canonical = directory_chain(root)?;
    private_permissions(&canonical, true)?;
    Ok(canonical)
}

pub(crate) fn current_root(app_root: &Path) -> Result<PathBuf, String> {
    let app = directory_chain(app_root)?;
    let lock = lock_file(&app.join(".media-split-storage-config.lock"))?;
    lock.lock().map_err(|error| error.to_string())?;
    let config = config_at(app_root)?;
    let base = config
        .directory
        .parent()
        .ok_or("MEDIA_SPLIT_STORAGE_INVALID_DIRECTORY")?;
    let root = crate::temp_artifacts::staging_root_in(base).map_err(|error| error.to_string())?;
    directory_chain(&root)?;
    private_permissions(&root, true)?;
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let mut saved = read_saved(&app)?.unwrap_or(Saved {
        version: 1,
        selected_base: None,
        known_roots: Vec::new(),
        max_cache_bytes: config.max_cache_bytes,
        reserve_bytes: config.reserve_bytes,
    });
    if !saved.known_roots.contains(&root) {
        if saved.known_roots.len() >= MAX_ROOTS {
            return Err("MEDIA_SPLIT_STORAGE_HISTORY_LIMIT".into());
        }
        saved.known_roots.push(root.clone());
        crate::atomic_fs::write_private_atomic(
            &app.join(CONFIG_FILE),
            &serde_json::to_vec(&saved).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(root)
}

#[cfg(unix)]
fn private_permissions(path: &Path, create: bool) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = ordinary(path, true)?;
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err("MEDIA_SPLIT_STORAGE_FOREIGN_DIRECTORY".into());
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        if !create {
            return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(windows)]
fn private_permissions(path: &Path, create: bool) -> Result<(), String> {
    windows_privacy::directory(path, create)
}

fn lock_file(path: &Path) -> Result<File, String> {
    if path.try_exists().map_err(|error| error.to_string())? {
        ordinary(path, false)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|error| error.to_string())?;
    ordinary(path, false)?;
    Ok(file)
}

struct Probe(PathBuf);
impl Drop for Probe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn probe(root: &Path) -> Result<(), String> {
    let path = root.join(format!(".media-split-probe-{}", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&path).map_err(|error| error.to_string())?;
    let _probe = Probe(path);
    file.write_all(b"telegram-drive-split-storage\n")
        .and_then(|()| file.sync_all())
        .map_err(|error| error.to_string())
}

pub(crate) fn set_at(
    app_root: &Path,
    account: &AccountGuard,
    directory: Option<PathBuf>,
    max_cache_gb: u64,
    reserve_gb: u64,
) -> Result<StorageConfig, String> {
    account.validate()?;
    if account.root.canonicalize().ok() != app_root.canonicalize().ok() {
        return Err("ACCOUNT_CHANGED".into());
    }
    if !(4..=128).contains(&max_cache_gb) || !(1..=32).contains(&reserve_gb) {
        return Err("MEDIA_SPLIT_STORAGE_LIMIT_INVALID".into());
    }
    let app = directory_chain(app_root)?;
    let guard = lock_file(&app.join(".media-split-storage-config.lock"))?;
    guard.lock().map_err(|error| error.to_string())?;
    let old = read_saved(&app)?;
    let old_root = old
        .as_ref()
        .and_then(|value| value.selected_base.as_ref())
        .map(|base| base.join(root_name()));
    let selected_base = match directory {
        Some(path) if old_root.as_ref() == Some(&path) => {
            old.as_ref().and_then(|value| value.selected_base.clone())
        }
        Some(path) => {
            let base = directory_chain(&path)?;
            if base.parent().is_none()
                || app.starts_with(&base)
                || base.starts_with(&app)
                || base
                    .file_name()
                    .is_some_and(|name| name == root_name().as_str())
            {
                return Err("MEDIA_SPLIT_STORAGE_INVALID_DIRECTORY".into());
            }
            Some(base)
        }
        None => None,
    };
    let target = selected_base
        .as_ref()
        .map_or_else(default_root, |base| Ok(base.join(root_name())))?;
    let root = crate::temp_artifacts::staging_root_in(
        target
            .parent()
            .ok_or("MEDIA_SPLIT_STORAGE_INVALID_DIRECTORY")?,
    )
    .map_err(|error| error.to_string())?;
    directory_chain(&root)?;
    private_permissions(&root, true)?;
    probe(&root)?;
    volume_id(&root)?;
    let mut roots = known_roots(&app)?;
    if !roots.contains(&root) {
        roots.push(root.clone());
    }
    if roots.len() > MAX_ROOTS {
        return Err("MEDIA_SPLIT_STORAGE_HISTORY_LIMIT".into());
    }
    let saved = Saved {
        version: 1,
        selected_base,
        known_roots: roots,
        max_cache_bytes: max_cache_gb * GIB,
        reserve_bytes: reserve_gb * GIB,
    };
    account.commit(|| {
        crate::atomic_fs::write_private_atomic(
            &app.join(CONFIG_FILE),
            &serde_json::to_vec(&saved).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())
    })?;
    Ok(StorageConfig {
        directory: root,
        uses_system_temp: saved.selected_base.is_none(),
        max_cache_bytes: saved.max_cache_bytes,
        reserve_bytes: saved.reserve_bytes,
    })
}

#[tauri::command]
pub(crate) async fn cmd_media_split_storage_get(
    app: tauri::AppHandle,
    owner_id: String,
) -> Result<StorageConfig, String> {
    use tauri::Manager;
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    tokio::task::spawn_blocking(move || {
        let config = config_at(&root)?;
        account.validate()?;
        Ok(config)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn cmd_media_split_storage_set(
    app: tauri::AppHandle,
    owner_id: String,
    directory: Option<String>,
    max_cache_gb: u64,
    reserve_gb: u64,
) -> Result<StorageConfig, String> {
    use tauri::Manager;
    let root = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    tokio::task::spawn_blocking(move || {
        set_at(
            &root,
            &account,
            directory.map(PathBuf::from),
            max_cache_gb,
            reserve_gb,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(unix)]
fn volume_id(directory: &Path) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    Ok(format!("unix:{}", ordinary(directory, true)?.dev()))
}

#[cfg(windows)]
fn volume_id(directory: &Path) -> Result<String, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    let canonical = directory
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let path: Vec<u16> = canonical.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut mount = vec![0u16; 32768];
    let mut guid = vec![0u16; 128];
    // Both calls inspect the real volume behind the directory, including mounted volumes.
    if unsafe { GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0
        || unsafe {
            GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
        } == 0
    {
        return Err("MEDIA_SPLIT_STORAGE_VOLUME_UNAVAILABLE".into());
    }
    let end = guid
        .iter()
        .position(|value| *value == 0)
        .ok_or("MEDIA_SPLIT_STORAGE_VOLUME_UNAVAILABLE")?;
    Ok(String::from_utf16_lossy(&guid[..end]).to_ascii_lowercase())
}

fn payload(directory: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut pending = vec![directory.to_path_buf()];
    let mut nodes = 0usize;
    while let Some(path) = pending.pop() {
        ordinary(&path, true)?;
        for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            nodes += 1;
            if nodes > 8192 {
                return Err("MEDIA_SPLIT_STORAGE_ENTRY_LIMIT".into());
            }
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
            if metadata.is_dir() {
                ordinary(&entry.path(), true)?;
                pending.push(entry.path());
            } else {
                ordinary(&entry.path(), false)?;
                if !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".media-split-")
                {
                    total = total
                        .checked_add(metadata.len())
                        .ok_or("MEDIA_SPLIT_STORAGE_SIZE_OVERFLOW")?;
                }
            }
        }
    }
    Ok(total)
}

fn owned_payload(app_root: &Path, roots: &[PathBuf], volume: &str) -> Result<u64, String> {
    let mut total = 0u64;
    for root in roots {
        if !root.try_exists().map_err(|error| error.to_string())? {
            continue;
        }
        let root = validate_root_at(app_root, root)?;
        if volume_id(&root)? != volume {
            continue;
        }
        for entry in fs::read_dir(&root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !["media-split-cache-", ".media-split-cleanup-"]
                .iter()
                .any(|prefix| entry.file_name().to_string_lossy().starts_with(prefix))
            {
                continue;
            }
            ordinary(&entry.path(), true)?;
            let owner = entry.path().join(crate::media_split_temp::OWNER_FILE);
            if !owner.try_exists().map_err(|error| error.to_string())? {
                continue;
            }
            ordinary(&owner, false)?;
            let mut bytes = Vec::new();
            File::open(owner)
                .and_then(|file| file.take(MAX_METADATA + 1).read_to_end(&mut bytes))
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 > MAX_METADATA {
                continue;
            }
            let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
                continue;
            }
            if value
                .get("owner_id")
                .and_then(serde_json::Value::as_i64)
                .is_none_or(|owner| owner <= 0)
                || !value
                    .get("key_hex")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|key| {
                        key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
            {
                continue;
            }
            let Some(recorded) = value.get("app_root").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if Path::new(recorded).canonicalize().ok().as_ref() != Some(&app_root.to_path_buf()) {
                continue;
            }
            total = total
                .checked_add(payload(&entry.path())?)
                .ok_or("MEDIA_SPLIT_STORAGE_SIZE_OVERFLOW")?;
        }
    }
    Ok(total)
}

struct Entry {
    app: PathBuf,
    volume: String,
    expected: u64,
    written: u64,
    working: Option<PathBuf>,
}
#[derive(Default)]
struct Budget {
    entries: HashMap<String, Entry>,
    leases: HashMap<(PathBuf, String), Weak<File>>,
}
static BUDGET: LazyLock<Mutex<Budget>> = LazyLock::new(|| Mutex::new(Budget::default()));

#[derive(Clone)]
pub(crate) struct Reservation(Arc<ReservationInner>);

struct ReservationInner {
    id: String,
    app: PathBuf,
    volume: String,
    roots: Vec<PathBuf>,
    reserve: u64,
    expected: u64,
    account: AccountGuard,
    _lease: Arc<File>,
}

#[cfg(feature = "native-e2e")]
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Capacity {
    available_bytes: Option<u64>,
    max_cache_bytes: Option<u64>,
    reserve_bytes: Option<u64>,
}

#[cfg(feature = "native-e2e")]
fn fixture_capacity(app: &Path) -> Result<Capacity, String> {
    let marked = [Some(app), app.parent()].into_iter().flatten().any(|root| {
        fs::read(root.join(".native-e2e-fixture")).ok().as_deref()
            == Some(b"telegram-drive-synthetic-e2e\n")
    });
    if !marked {
        return Ok(Capacity::default());
    }
    let path = app.join("media-split-capacity-fixture.json");
    if !path.try_exists().map_err(|error| error.to_string())? {
        return Ok(Capacity::default());
    }
    ordinary(&path, false)?;
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("MEDIA_SPLIT_CAPACITY_FIXTURE_INVALID".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "MEDIA_SPLIT_CAPACITY_FIXTURE_INVALID".into())
}

fn free_bytes(app: &Path, directory: &Path) -> Result<u64, String> {
    #[cfg(feature = "native-e2e")]
    if let Some(available) = fixture_capacity(app)?.available_bytes {
        return Ok(available);
    }
    #[cfg(not(feature = "native-e2e"))]
    let _ = app;
    crate::workspace::device_cache::available_bytes(directory)
}

fn limits(app: &Path, config: &StorageConfig) -> Result<(u64, u64), String> {
    #[cfg(feature = "native-e2e")]
    {
        let fixture = fixture_capacity(app)?;
        Ok((
            fixture.max_cache_bytes.unwrap_or(config.max_cache_bytes),
            fixture.reserve_bytes.unwrap_or(config.reserve_bytes),
        ))
    }
    #[cfg(not(feature = "native-e2e"))]
    {
        let _ = app;
        Ok((config.max_cache_bytes, config.reserve_bytes))
    }
}

fn admission(
    app_root: &Path,
    staging: &Path,
    expected: u64,
    account: &AccountGuard,
) -> Result<Option<Reservation>, String> {
    account.validate()?;
    let app = directory_chain(app_root)?;
    if account.root.canonicalize().ok().as_ref() != Some(&app) {
        return Err("ACCOUNT_CHANGED".into());
    }
    let staging = directory_chain(staging)?;
    let config = config_at(&app)?;
    let roots = known_roots(&app)?;
    if !roots.iter().any(|root| staging.starts_with(root)) {
        return Err("MEDIA_SPLIT_STORAGE_UNTRUSTED_ROOT".into());
    }
    let volume = volume_id(&staging)?;
    let (max_cache, reserve) = limits(&app, &config)?;
    if expected > max_cache {
        return Err("MEDIA_SPLIT_STORAGE_CACHE_LIMIT".into());
    }
    let working = staging
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("media-split-cache-"))
        .then_some(staging.clone());
    let written = working.as_ref().map_or(Ok(0), |path| payload(path))?;
    if written > expected {
        return Err("MEDIA_SPLIT_STORAGE_BUDGET_EXCEEDED".into());
    }
    let mut budget = BUDGET
        .lock()
        .map_err(|_| "MEDIA_SPLIT_STORAGE_UNAVAILABLE")?;
    // Refresh occupied bytes while ledger updates are blocked. Existing payload
    // is already deducted from physical free space, so only unwritten output is
    // included in the volume reservation below.
    for entry in budget
        .entries
        .values_mut()
        .filter(|entry| entry.volume == volume)
    {
        if let Some(working) = &entry.working {
            entry.written = if working.try_exists().map_err(|error| error.to_string())? {
                payload(working)?
            } else {
                0
            };
        }
    }
    let existing = owned_payload(&app, &roots, &volume)?;
    let key = (app.clone(), volume.clone());
    let lease = match budget.leases.get(&key).and_then(Weak::upgrade) {
        Some(lease) => lease,
        None => {
            use sha2::{Digest, Sha256};
            let name = format!(
                ".media-split-storage-volume-{:x}.lock",
                Sha256::digest(volume.as_bytes())
            );
            let file = lock_file(&app.join(name))?;
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(error)) => return Err(error.to_string()),
            }
            let lease = Arc::new(file);
            budget.leases.insert(key, Arc::downgrade(&lease));
            lease
        }
    };
    let unwritten = expected.saturating_sub(written);
    let app_pending = budget
        .entries
        .values()
        .filter(|entry| entry.app == app && entry.volume == volume)
        .fold(0u64, |sum, entry| {
            sum.saturating_add(entry.expected.saturating_sub(entry.written))
        });
    let volume_pending = budget
        .entries
        .values()
        .filter(|entry| entry.volume == volume)
        .fold(0u64, |sum, entry| {
            sum.saturating_add(entry.expected.saturating_sub(entry.written))
        });
    if existing
        .saturating_add(app_pending)
        .saturating_add(unwritten)
        > max_cache
    {
        return Err("MEDIA_SPLIT_STORAGE_CAPACITY_EXCEEDED".into());
    }
    if free_bytes(&app, &staging)?
        < reserve
            .saturating_add(volume_pending)
            .saturating_add(unwritten)
            .saturating_add(HEADROOM)
    {
        return Err("MEDIA_SPLIT_STORAGE_NO_SPACE".into());
    }
    account.validate()?;
    let id = uuid::Uuid::new_v4().to_string();
    budget.entries.insert(
        id.clone(),
        Entry {
            app: app.clone(),
            volume: volume.clone(),
            expected,
            written,
            working,
        },
    );
    Ok(Some(Reservation(Arc::new(ReservationInner {
        id,
        app,
        volume,
        roots,
        reserve,
        expected,
        account: account.clone(),
        _lease: lease,
    }))))
}

pub(crate) async fn reserve(
    app_root: &Path,
    staging: &Path,
    bytes: u64,
    account: &AccountGuard,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Reservation, String> {
    loop {
        account.validate()?;
        let app = app_root.to_path_buf();
        let directory = staging.to_path_buf();
        let captured = account.clone();
        let result = tokio::select! {
            result = tokio::task::spawn_blocking(move || admission(&app, &directory, bytes, &captured)) => result.map_err(|error| error.to_string())??,
            _ = &mut *cancel => return Err("Transfer cancelled".into()),
            _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
        };
        if let Some(reservation) = result {
            return Ok(reservation);
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {},
            _ = &mut *cancel => return Err("Transfer cancelled".into()),
            _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
        }
    }
}

impl Reservation {
    pub(crate) fn check_space(&self, working_dir: &Path) -> Result<(), String> {
        let reservation = &self.0;
        reservation.account.validate()?;
        let working = directory_chain(working_dir)?;
        if !reservation
            .roots
            .iter()
            .any(|root| working.starts_with(root))
            || volume_id(&working)? != reservation.volume
        {
            return Err("MEDIA_SPLIT_STORAGE_UNTRUSTED_ROOT".into());
        }
        let written = payload(&working)?;
        if written > reservation.expected {
            return Err("MEDIA_SPLIT_STORAGE_BUDGET_EXCEEDED".into());
        }
        if free_bytes(&reservation.app, &working)? < reservation.reserve.saturating_add(HEADROOM) {
            return Err("MEDIA_SPLIT_STORAGE_NO_SPACE".into());
        }
        let mut budget = BUDGET
            .lock()
            .map_err(|_| "MEDIA_SPLIT_STORAGE_UNAVAILABLE")?;
        let entry = budget
            .entries
            .get_mut(&reservation.id)
            .ok_or("MEDIA_SPLIT_STORAGE_RESERVATION_LOST")?;
        if entry
            .working
            .as_ref()
            .is_some_and(|previous| previous != &working)
        {
            return Err("MEDIA_SPLIT_STORAGE_UNTRUSTED_ROOT".into());
        }
        entry.working = Some(working);
        entry.written = written;
        Ok(())
    }
}

impl Drop for ReservationInner {
    fn drop(&mut self) {
        if let Ok(mut budget) = BUDGET.lock() {
            budget.entries.remove(&self.id);
            budget.leases.retain(|_, lease| lease.strong_count() > 0);
        }
    }
}

#[cfg(windows)]
pub(crate) use windows_privacy::create_staging_directory;

#[cfg(windows)]
mod windows_privacy {
    use super::*;
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE},
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::CreateDirectoryW,
        System::Threading::GetCurrentProcess,
    };
    #[repr(C)]
    struct SidAttributes {
        sid: *mut c_void,
        attributes: u32,
    }
    #[repr(C)]
    struct TokenUser {
        user: SidAttributes,
    }
    #[repr(C)]
    struct Acl {
        revision: u8,
        unused: u8,
        size: u16,
        ace_count: u16,
        reserved: u16,
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
        fn GetTokenInformation(
            token: HANDLE,
            class: i32,
            data: *mut c_void,
            size: u32,
            needed: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *const c_void, text: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(path: *const u16, information: u32, descriptor: *const c_void) -> i32;
        fn GetNamedSecurityInfoW(
            path: *const u16,
            object: i32,
            information: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut Acl,
            sacl: *mut *mut Acl,
            descriptor: *mut *mut c_void,
        ) -> u32;
        fn GetAce(acl: *const Acl, index: u32, ace: *mut *mut c_void) -> i32;
    }
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    struct Local(*mut c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
    fn sid_string(sid: *const c_void) -> Result<String, String> {
        if sid.is_null() {
            return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
        }
        let mut text = ptr::null_mut();
        // The operating system validates the SID and owns the allocated terminated string.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let _local = Local(text.cast());
        let mut len = 0;
        while unsafe { *text.add(len) } != 0 {
            len += 1;
            if len > 256 {
                return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
            }
        }
        Ok(String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(text, len)
        }))
    }
    fn current_sid() -> Result<String, String> {
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut token) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let token = Token(token);
        let mut size = 0;
        unsafe {
            GetTokenInformation(token.0, 1, ptr::null_mut(), 0, &mut size);
        }
        if size == 0 || u64::from(size) > MAX_METADATA {
            return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
        }
        // usize storage is aligned for TOKEN_USER; it remains alive while the SID is read.
        let mut words = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        if unsafe { GetTokenInformation(token.0, 1, words.as_mut_ptr().cast(), size, &mut size) }
            == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let user = unsafe { &*words.as_ptr().cast::<TokenUser>() };
        sid_string(user.user.sid)
    }
    fn private_descriptor(user: &str) -> Result<Local, String> {
        let descriptor: Vec<u16> = format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut security = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor.as_ptr(),
                1,
                &mut security,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Local(security))
    }

    pub(crate) fn create_staging_directory(path: &Path) -> std::io::Result<()> {
        // An elevated token can default to the Administrators group as owner.
        // Set the user and protected ACL at creation, never take over an existing root.
        let security = private_descriptor(&current_sid().map_err(std::io::Error::other)?)
            .map_err(std::io::Error::other)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0,
            bInheritHandle: 0,
        };
        let filename: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // Both the terminated path and the descriptor live through CreateDirectoryW.
        let created = unsafe { CreateDirectoryW(filename.as_ptr(), &attributes) } != 0;
        if !created {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        // Recheck the actual owner before tightening an inherited legacy ACL.
        directory(path, !created).map_err(std::io::Error::other)
    }

    pub(super) fn directory(path: &Path, create: bool) -> Result<(), String> {
        ordinary(path, true)?;
        let user = current_sid()?;
        let filename: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut owner = ptr::null_mut();
        let mut acl = ptr::null_mut();
        let mut original = ptr::null_mut();
        // The returned owner and ACL borrow from original until LocalFree runs.
        let error = unsafe {
            GetNamedSecurityInfoW(
                filename.as_ptr(),
                1,
                5,
                &mut owner,
                ptr::null_mut(),
                &mut acl,
                ptr::null_mut(),
                &mut original,
            )
        };
        if error != 0 {
            return Err(std::io::Error::from_raw_os_error(error as i32).to_string());
        }
        let _original = Local(original);
        if sid_string(owner)? != user {
            return Err("MEDIA_SPLIT_STORAGE_FOREIGN_DIRECTORY".into());
        }
        if !create {
            if acl.is_null() {
                return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
            }
            for index in 0..unsafe { (*acl).ace_count } {
                let mut ace = ptr::null_mut();
                if unsafe { GetAce(acl, u32::from(index), &mut ace) } == 0 || ace.is_null() {
                    return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
                }
                let bytes = ace.cast::<u8>();
                let kind = unsafe { *bytes };
                if kind == 1 {
                    continue;
                } // A deny ACE does not grant another user access.
                if kind != 0 {
                    return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
                }
                let allowed = sid_string(unsafe { bytes.add(8).cast() })?;
                if allowed != user && allowed != "S-1-5-18" && allowed != "S-1-5-32-544" {
                    return Err("MEDIA_SPLIT_STORAGE_UNSAFE_PERMISSIONS".into());
                }
            }
            return Ok(());
        }
        let security = private_descriptor(&user)?;
        if unsafe { SetFileSecurityW(filename.as_ptr(), 0x80000004, security.0) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}
