//! Safe cleanup of upload splitting workspaces. Recovery records and source
//! files are never deleted. The uploader and cleaner share an OS file lease.
use crate::{transfer_engine::TransferJob, workspace::AccountGuard};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::Manager;

pub(crate) const OWNER_FILE: &str = ".media-split-owner.json";
const CACHE_PREFIX: &str = "media-split-cache-";
const CLEANUP_PREFIX: &str = ".media-split-cleanup-";
const RECEIPT_KIND: &str = "media-split-v2";

#[derive(Clone, Serialize)]
pub(crate) struct EntryError {
    pub entry: String,
    pub code: String,
}

#[derive(Default, Serialize)]
pub(crate) struct TempStatus {
    pub directory: String,
    pub total_bytes: u64,
    pub reclaimable_bytes: u64,
    pub retained_bytes: u64,
    pub entry_count: usize,
    pub reclaimable_entries: usize,
    pub retained_entries: usize,
    pub errors: Vec<EntryError>,
    pub pending_cleanup_entries: usize,
}

#[derive(Default, Serialize)]
pub(crate) struct CleanupResult {
    pub freed_bytes: u64,
    pub removed_entries: usize,
    pub skipped_entries: usize,
    pub failed_entries: usize,
    pub remaining_bytes: u64,
    pub errors: Vec<EntryError>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    version: u32,
    owner_id: i64,
    app_root: PathBuf,
    transfer_id: String,
    key_hex: String,
    source: PathBuf,
}

#[derive(Clone)]
pub(crate) struct CacheLease {
    _file: Arc<File>,
}

fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_account_root(app_root: &Path, account: &AccountGuard) -> Result<(), String> {
    account.validate()?;
    if app_root != account.root {
        return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
    }
    Ok(())
}

fn ordinary_node(path: &Path, directory: bool) -> Result<fs::Metadata, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("UNSAFE_ENTRY".into());
        }
    }
    if metadata.is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err("UNSAFE_ENTRY".into());
    }
    Ok(metadata)
}

fn private_directory(path: &Path) -> Result<(), String> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    ordinary_node(path, true)?;
    Ok(())
}

/// Lock files live outside staging so neither a split retry nor the historical
/// age-based staging sweep can replace a lock inode while a worker holds it.
pub(crate) fn acquire_lease(app_root: &Path, key_hex: &str) -> Result<CacheLease, String> {
    if !valid_key(key_hex) {
        return Err("MEDIA_SPLIT_TEMP_INVALID_KEY".into());
    }
    ordinary_node(app_root, true)?;
    let locks = app_root.join(".media-split-temp-locks");
    private_directory(&locks)?;
    let path = locks.join(format!("{}.lock", &key_hex[..32]));
    if path.try_exists().map_err(|error| error.to_string())? {
        ordinary_node(&path, false)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path).map_err(|error| error.to_string())?;
    ordinary_node(&path, false)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => "MEDIA_SPLIT_TEMP_BUSY".into(),
        std::fs::TryLockError::Error(error) => error.to_string(),
    })?;
    Ok(CacheLease {
        _file: Arc::new(file),
    })
}

pub(crate) fn register_cache(
    directory: &Path,
    account: &AccountGuard,
    key_hex: &str,
    transfer_id: &str,
    source: &Path,
) -> Result<(), String> {
    if !valid_key(key_hex)
        || directory.file_name().and_then(|name| name.to_str())
            != Some(format!("{CACHE_PREFIX}{}", &key_hex[..32]).as_str())
    {
        return Err("MEDIA_SPLIT_TEMP_INVALID_DIRECTORY".into());
    }
    ordinary_node(directory, true)?;
    let owner = Owner {
        version: 1,
        owner_id: account.owner,
        app_root: account.root.clone(),
        transfer_id: transfer_id.into(),
        key_hex: key_hex.into(),
        source: source.into(),
    };
    let path = directory.join(OWNER_FILE);
    if path.try_exists().map_err(|error| error.to_string())? {
        let previous = read_owner(&path)?;
        if previous.owner_id != owner.owner_id
            || previous.key_hex != owner.key_hex
            || previous.app_root != owner.app_root
            || previous.transfer_id != owner.transfer_id
            || previous.source != owner.source
        {
            return Err("MEDIA_SPLIT_TEMP_OWNER_MISMATCH".into());
        }
        return Ok(());
    }
    account.commit(|| {
        crate::atomic_fs::write_private_atomic(
            &path,
            &serde_json::to_vec(&owner).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())
    })
}

fn read_owner(path: &Path) -> Result<Owner, String> {
    ordinary_node(path, false)?;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() > 65_536 {
        return Err("INVALID_OWNER".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "INVALID_OWNER".into())
}

#[derive(Default)]
struct References {
    jobs: Vec<TransferJob>,
    keys: HashMap<String, (i64, String, PathBuf)>,
    receipts: HashMap<String, HashSet<i64>>,
}

fn readonly_database(path: &Path) -> Result<Option<sqlite::Connection>, String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
        Ok(_) => {}
    }
    ordinary_node(path, false)?;
    let mut connection =
        sqlite::Connection::open_with_flags(path, sqlite::OpenFlags::new().with_read_only())
            .map_err(|error| error.to_string())?;
    connection
        .set_busy_timeout(500)
        .map_err(|error| error.to_string())?;
    Ok(Some(connection))
}

/// Do not open TransferStore here: its restart recovery mutates task records.
fn references(app_root: &Path, current_owner: i64) -> Result<References, String> {
    let profiles = crate::profiles::ProfileStore::load(app_root)?;
    let mut databases = HashSet::from([app_root.join("transfers.db")]);
    let mut owners = HashSet::from([current_owner]);
    for profile in &profiles.profiles {
        crate::profiles::validate_target(app_root, &profiles, profile.owner_id)?;
        owners.insert(profile.owner_id);
        databases.insert(app_root.join(&profile.transfers_db_rel_path));
    }
    let workspace = app_root.join("workspace");
    if workspace.try_exists().map_err(|error| error.to_string())? {
        ordinary_node(&workspace, true)?;
        for entry in fs::read_dir(&workspace).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if let Some(owner) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i64>().ok())
                .filter(|owner| *owner > 0)
            {
                ordinary_node(&entry.path(), true)?;
                owners.insert(owner);
            }
        }
    }
    let mut references = References::default();
    for path in databases {
        let Some(database) = readonly_database(&path)? else {
            continue;
        };
        let mut query = database
            .prepare("SELECT payload_json FROM transfer_jobs")
            .map_err(|error| error.to_string())?;
        while query.next().map_err(|error| error.to_string())? == sqlite::State::Row {
            let job: TransferJob = serde_json::from_str(
                &query
                    .read::<String, _>(0)
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            if let Some(owner) = job.owner_id.as_deref().and_then(|owner| owner.parse().ok()) {
                if let Some(key) = crate::media_split::cache_key_for_job(app_root, owner, &job)? {
                    references.keys.insert(
                        key[..32].into(),
                        (
                            owner,
                            job.id.clone(),
                            PathBuf::from(job.path.as_deref().unwrap_or_default()),
                        ),
                    );
                }
            }
            references.jobs.push(job);
        }
    }
    for owner in owners {
        let directory = workspace.join(owner.to_string());
        if !directory.try_exists().map_err(|error| error.to_string())? {
            continue;
        }
        ordinary_node(&directory, true)?;
        let Some(database) = readonly_database(&directory.join("workspace.db"))? else {
            continue;
        };
        let mut query = database
            .prepare("SELECT id FROM workspace_records WHERE kind=?")
            .map_err(|error| error.to_string())?;
        query
            .bind((1, RECEIPT_KIND))
            .map_err(|error| error.to_string())?;
        while query.next().map_err(|error| error.to_string())? == sqlite::State::Row {
            let id = query
                .read::<String, _>(0)
                .map_err(|error| error.to_string())?;
            let key = id
                .strip_prefix("media:")
                .filter(|key| valid_key(key))
                .ok_or("MEDIA_SPLIT_TEMP_INVALID_RECEIPT")?;
            references
                .receipts
                .entry(key[..32].into())
                .or_default()
                .insert(owner);
        }
    }
    Ok(references)
}

fn directory_key(name: &str) -> Option<&str> {
    let suffix = name.strip_prefix(CACHE_PREFIX).or_else(|| {
        let suffix = name.strip_prefix(CLEANUP_PREFIX)?;
        let (key, id) = suffix.split_once('-')?;
        uuid::Uuid::parse_str(id).ok()?;
        Some(key)
    })?;
    (suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(suffix)
}

struct Entry {
    path: PathBuf,
    name: String,
    bytes: u64,
    key: Option<String>,
    retained: Option<String>,
    owner: Option<Owner>,
    identity: Option<(u64, u64)>,
    keep_metadata: bool,
}

#[cfg(unix)]
fn directory_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = ordinary_node(path, true)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn directory_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
    };
    ordinary_node(path, true)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|error| error.to_string())?;
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // The directory handle remains open and Windows initializes this output.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let info = unsafe { info.assume_init() };
    Ok((
        info.dwVolumeSerialNumber.into(),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

fn size_and_payloads(directory: &Path) -> Result<(u64, bool), String> {
    ordinary_node(directory, true)?;
    let mut bytes = 0_u64;
    let mut safe = true;
    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let metadata = match ordinary_node(&entry.path(), false) {
            Ok(metadata) => metadata,
            Err(_) => {
                safe = false;
                continue;
            }
        };
        bytes = bytes.saturating_add(metadata.len());
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        let segment = name
            .strip_prefix("segment-")
            .and_then(|name| name.split_once('.'));
        let generated = crate::media_split::parse_split_part_name(name)
            .is_some_and(|part| part.stem == "tdsplit" || part.stem.starts_with("tdsplit_"));
        safe &= name == OWNER_FILE
            || generated
            || segment.is_some_and(|(index, extension)| {
                index.len() == 3
                    && index.bytes().all(|byte| byte.is_ascii_digit())
                    && crate::media_split::media_extension(&format!("source.{extension}")).is_some()
            });
    }
    Ok((bytes, safe))
}

fn payload_bytes(directory: &Path) -> Result<u64, String> {
    ordinary_node(directory, true)?;
    let mut bytes = 0u64;
    for item in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let item = item.map_err(|error| error.to_string())?;
        if item.file_name() != OWNER_FILE {
            bytes = bytes.saturating_add(ordinary_node(&item.path(), false)?.len());
        }
    }
    Ok(bytes)
}

fn inspect_entry(
    path: PathBuf,
    name: String,
    app_root: &Path,
    account: &AccountGuard,
    references: &References,
) -> Result<Option<Entry>, String> {
    let Some(short_key) = directory_key(&name).map(str::to_owned) else {
        return Ok(None);
    };
    let mut entry = Entry {
        path,
        name,
        bytes: 0,
        key: None,
        retained: None,
        owner: None,
        identity: None,
        keep_metadata: false,
    };
    let (bytes, payloads_safe) = match size_and_payloads(&entry.path) {
        Ok(value) => value,
        Err(_) => {
            entry.retained = Some("UNSAFE_ENTRY".into());
            return Ok(Some(entry));
        }
    };
    entry.bytes = bytes;
    entry.identity = Some(directory_identity(&entry.path)?);
    let manifest = entry.path.join(OWNER_FILE);
    let (owner, transfer, source, key) =
        if manifest.try_exists().map_err(|error| error.to_string())? {
            let manifest = match read_owner(&manifest) {
                Ok(manifest) => manifest,
                Err(_) => {
                    entry.retained = Some("INVALID_OWNER".into());
                    return Ok(Some(entry));
                }
            };
            if manifest.version != 1
                || manifest.owner_id <= 0
                || !valid_key(&manifest.key_hex)
                || manifest.key_hex[..32] != short_key
                || manifest.app_root.canonicalize().ok() != app_root.canonicalize().ok()
            {
                entry.retained = Some("UNKNOWN_OWNER".into());
                return Ok(Some(entry));
            }
            entry.owner = Some(manifest.clone());
            (
                manifest.owner_id,
                manifest.transfer_id,
                manifest.source,
                manifest.key_hex,
            )
        } else if let Some((owner, transfer, source)) = references.keys.get(&short_key) {
            (
                *owner,
                transfer.clone(),
                source.clone(),
                format!("{short_key}{}", "0".repeat(32)),
            )
        } else if let Some(owners) = references.receipts.get(&short_key) {
            if !owners.contains(&account.owner) {
                return Ok(None);
            }
            entry.retained = Some("RESUME_DATA".into());
            return Ok(Some(entry));
        } else {
            entry.retained = Some("UNKNOWN_OWNER".into());
            return Ok(Some(entry));
        };
    if owner != account.owner {
        return Ok(None);
    }
    entry.key = Some(key);
    let canonical_directory = entry
        .path
        .canonicalize()
        .map_err(|error| error.to_string())?;
    // Another transfer can use a generated part as its original source. Its
    // different ID/account must not make that source eligible for deletion.
    let referenced_source = references.jobs.iter().any(|job| {
        [&job.path, &job.temp_zip_path, &job.save_path]
            .into_iter()
            .flatten()
            .any(|path| {
                let path = Path::new(path);
                path.starts_with(&entry.path)
                    || path
                        .canonicalize()
                        .ok()
                        .is_some_and(|path| path.starts_with(&canonical_directory))
            })
    });
    let has_receipt = references.receipts.contains_key(&short_key);
    let regeneration_safe = if has_receipt {
        match crate::media_split::can_regenerate_cache_at(
            account,
            entry.key.as_deref().ok_or("INVALID_OWNER")?,
            &entry.path,
        ) {
            Ok(safe) => safe,
            Err(_) => {
                entry.retained = Some("RECOVERY_CHECK_FAILED".into());
                return Ok(Some(entry));
            }
        }
    } else {
        false
    };
    entry.keep_metadata = has_receipt && regeneration_safe;
    if entry.keep_metadata {
        entry.bytes = payload_bytes(&entry.path)?;
    }
    if !payloads_safe {
        entry.retained = Some("UNSAFE_CONTENTS".into());
    } else if referenced_source {
        entry.retained = Some("TASK_SOURCE".into());
    } else if references.jobs.iter().any(|job| {
        job.id == transfer
            && (job.owner_id.is_none() || job.owner_id.as_deref() == Some(&owner.to_string()))
            && (!job.status.is_terminal() || job.persistence_pending)
            && !regeneration_safe
    }) {
        entry.retained = Some("TASK_IN_USE".into());
    } else if has_receipt && !regeneration_safe {
        entry.retained = Some("RESUME_DATA".into());
    } else if !source.is_file() {
        entry.retained = Some("SOURCE_MISSING".into());
    } else if source
        .canonicalize()
        .map_err(|error| error.to_string())?
        .starts_with(&canonical_directory)
    {
        entry.retained = Some("UNSAFE_SOURCE".into());
    } else if entry.keep_metadata && entry.bytes == 0 {
        entry.retained = Some("RECOVERY_METADATA".into());
    }
    Ok(Some(entry))
}

fn validate_staging(staging: &Path) -> Result<(), String> {
    ordinary_node(staging, true)?;
    let parent = staging
        .parent()
        .ok_or("MEDIA_SPLIT_TEMP_INVALID_DIRECTORY")?;
    if crate::temp_artifacts::staging_root_in(parent).map_err(|error| error.to_string())? != staging
    {
        return Err("MEDIA_SPLIT_TEMP_INVALID_DIRECTORY".into());
    }
    Ok(())
}

fn collect(
    app_root: &Path,
    account: &AccountGuard,
    staging: &Path,
) -> Result<(TempStatus, Vec<Entry>), String> {
    validate_account_root(app_root, account)?;
    validate_staging(staging)?;
    let references = references(app_root, account.owner)
        .map_err(|error| format!("MEDIA_SPLIT_TEMP_SCAN_FAILED: {error}"))?;
    let mut status = TempStatus {
        directory: staging.to_string_lossy().into(),
        ..TempStatus::default()
    };
    let mut entries = Vec::new();
    for item in fs::read_dir(staging).map_err(|error| error.to_string())? {
        let item = item.map_err(|error| error.to_string())?;
        let Some(mut entry) = inspect_entry(
            item.path(),
            item.file_name().to_string_lossy().into(),
            app_root,
            account,
            &references,
        )?
        else {
            continue;
        };
        if entry.retained.is_none() {
            match acquire_lease(app_root, entry.key.as_deref().ok_or("INVALID_OWNER")?) {
                Ok(_lease) => {}
                Err(error) if error == "MEDIA_SPLIT_TEMP_BUSY" => {
                    entry.retained = Some("IN_USE".into())
                }
                Err(_) => entry.retained = Some("LOCK_UNAVAILABLE".into()),
            }
        }
        status.entry_count += 1;
        status.total_bytes = status.total_bytes.saturating_add(entry.bytes);
        if let Some(code) = &entry.retained {
            status.retained_entries += 1;
            status.retained_bytes = status.retained_bytes.saturating_add(entry.bytes);
            status.errors.push(EntryError {
                entry: entry.name.clone(),
                code: code.clone(),
            });
        } else {
            status.reclaimable_entries += 1;
            status.reclaimable_bytes = status.reclaimable_bytes.saturating_add(entry.bytes);
        }
        entries.push(entry);
    }
    account.validate()?;
    let pending = pending_requests(app_root, account.owner)?
        .into_iter()
        .filter(|request| request.directory.parent() == Some(staging))
        .collect::<Vec<_>>();
    status.pending_cleanup_entries = pending.len();
    status.errors.extend(
        pending
            .into_iter()
            .filter(|request| !request.code.is_empty())
            .map(|request| EntryError {
                entry: request
                    .directory
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                code: format!("CLEANUP_PENDING: {}", request.code),
            }),
    );
    Ok((status, entries))
}

/// Flat generated files only: never recursively walk or remove arbitrary trees.
/// The random sibling name prevents a restarted uploader from reusing a directory
/// being removed; failures restore its name and keep the ownership marker.
fn remove_disposable(entry: &Entry, account: &AccountGuard, staging: &Path) -> Result<(), String> {
    if entry.keep_metadata {
        account.commit(|| {
            validate_staging(staging)?;
            ordinary_node(&entry.path, true)?;
            if Some(directory_identity(&entry.path)?) != entry.identity {
                return Err("DIRECTORY_CHANGED".into());
            }
            if entry.owner.as_ref().is_none_or(|owner| {
                read_owner(&entry.path.join(OWNER_FILE)).ok().as_ref() != Some(owner)
            }) {
                return Err("OWNER_CHANGED".into());
            }
            if !size_and_payloads(&entry.path)?.1 {
                return Err("UNSAFE_CONTENTS".into());
            }
            for item in fs::read_dir(&entry.path).map_err(|error| error.to_string())? {
                let item = item.map_err(|error| error.to_string())?;
                if item.file_name() == OWNER_FILE {
                    continue;
                }
                ordinary_node(&entry.path, true)?;
                if Some(directory_identity(&entry.path)?) != entry.identity {
                    return Err("DIRECTORY_CHANGED".into());
                }
                ordinary_node(&item.path(), false)?;
                fs::remove_file(item.path()).map_err(|error| error.to_string())?;
            }
            Ok(())
        })?;
        return Ok(());
    }
    let short = directory_key(&entry.name).ok_or("INVALID_OWNER")?;
    let quarantine = staging.join(format!("{CLEANUP_PREFIX}{short}-{}", uuid::Uuid::new_v4()));
    account.commit(|| {
        validate_staging(staging)?;
        ordinary_node(&entry.path, true)?;
        if Some(directory_identity(&entry.path)?) != entry.identity {
            return Err("DIRECTORY_CHANGED".into());
        }
        fs::rename(&entry.path, &quarantine).map_err(|error| error.to_string())
    })?;
    let marker = (|| {
        let path = quarantine.join(OWNER_FILE);
        ordinary_node(&path, false)?;
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if bytes.len() > 65_536 {
            return Err("INVALID_OWNER".to_owned());
        }
        Ok(bytes)
    })()
    .ok();
    let result = (|| {
        if Some(directory_identity(&quarantine)?) != entry.identity {
            return Err("DIRECTORY_CHANGED".into());
        }
        match &entry.owner {
            Some(expected) if read_owner(&quarantine.join(OWNER_FILE))? != *expected => {
                return Err("OWNER_CHANGED".into())
            }
            None if quarantine
                .join(OWNER_FILE)
                .try_exists()
                .map_err(|error| error.to_string())? =>
            {
                return Err("OWNER_CHANGED".into())
            }
            _ => {}
        }
        let (_, safe) = size_and_payloads(&quarantine)?;
        if !safe {
            return Err("UNSAFE_CONTENTS".into());
        }
        for item in fs::read_dir(&quarantine).map_err(|error| error.to_string())? {
            let item = item.map_err(|error| error.to_string())?;
            if item.file_name() == OWNER_FILE {
                continue;
            }
            account.commit(|| {
                validate_staging(staging)?;
                ordinary_node(&quarantine, true)?;
                ordinary_node(&item.path(), false)?;
                fs::remove_file(item.path()).map_err(|error| error.to_string())
            })?;
        }
        account.commit(|| {
            ordinary_node(&quarantine, true)?;
            if quarantine
                .join(OWNER_FILE)
                .try_exists()
                .map_err(|error| error.to_string())?
            {
                ordinary_node(&quarantine.join(OWNER_FILE), false)?;
                fs::remove_file(quarantine.join(OWNER_FILE)).map_err(|error| error.to_string())?;
            }
            fs::remove_dir(&quarantine).map_err(|error| error.to_string())
        })
    })();
    if result.is_err() {
        if let Some(marker) = marker {
            if !quarantine.join(OWNER_FILE).exists() {
                let _ =
                    crate::atomic_fs::write_private_atomic(&quarantine.join(OWNER_FILE), &marker);
            }
        }
        if let Err(error) = fs::rename(&quarantine, &entry.path) {
            return Err(format!(
                "{}; RESTORE_FAILED: {error}",
                result.err().unwrap_or_default()
            ));
        }
    }
    result
}

pub(crate) async fn scan_at(
    app_root: &Path,
    account: &AccountGuard,
    staging: &Path,
) -> Result<TempStatus, String> {
    let (app_root, account, staging) = (app_root.to_owned(), account.clone(), staging.to_owned());
    tokio::task::spawn_blocking(move || collect(&app_root, &account, &staging).map(|value| value.0))
        .await
        .map_err(|error| error.to_string())?
}

pub(crate) async fn clear_at(
    app_root: &Path,
    account: &AccountGuard,
    staging: &Path,
) -> Result<CleanupResult, String> {
    let (app_root, account, staging) = (app_root.to_owned(), account.clone(), staging.to_owned());
    tokio::task::spawn_blocking(move || {
        let (_, entries) = collect(&app_root, &account, &staging)?;
        let mut result = CleanupResult::default();
        for entry in entries {
            account.validate()?;
            if let Some(code) = entry.retained {
                result.skipped_entries += 1;
                result.errors.push(EntryError {
                    entry: entry.name,
                    code,
                });
                continue;
            }
            let _lease =
                match acquire_lease(&app_root, entry.key.as_deref().ok_or("INVALID_OWNER")?) {
                    Ok(lease) => lease,
                    Err(error) => {
                        result.skipped_entries += 1;
                        result.errors.push(EntryError {
                            entry: entry.name,
                            code: error,
                        });
                        continue;
                    }
                };
            // A transfer may have resumed since the user inspected the status.
            let references = references(&app_root, account.owner)?;
            let Some(fresh) = inspect_entry(
                entry.path.clone(),
                entry.name.clone(),
                &app_root,
                &account,
                &references,
            )?
            else {
                result.skipped_entries += 1;
                continue;
            };
            if let Some(code) = fresh.retained {
                result.skipped_entries += 1;
                result.errors.push(EntryError {
                    entry: fresh.name,
                    code,
                });
                continue;
            }
            match remove_disposable(&fresh, &account, &staging) {
                Ok(()) => {
                    result.removed_entries += 1;
                    result.freed_bytes = result.freed_bytes.saturating_add(fresh.bytes);
                    let request =
                        CleanupRequest::for_entry(&app_root, &account, &fresh, false, "")?;
                    if let Err(error) = retire_request(&account, &request) {
                        result.failed_entries += 1;
                        result.errors.push(EntryError {
                            entry: fresh.name.clone(),
                            code: format!("CLEANUP_RECORD_FAILED: {error}"),
                        });
                    }
                }
                Err(error) => {
                    // A failed restore can leave a random sibling quarantine.
                    // Count its real bytes too, and expose it to the next scan.
                    let remaining = (|| -> Result<u64, String> {
                        let short = directory_key(&fresh.name).ok_or("INVALID_OWNER")?;
                        let mut bytes = 0_u64;
                        for item in fs::read_dir(&staging).map_err(|error| error.to_string())? {
                            let item = item.map_err(|error| error.to_string())?;
                            if item.file_name().to_str().and_then(directory_key) == Some(short) {
                                bytes = bytes.saturating_add(if fresh.keep_metadata {
                                    payload_bytes(&item.path())?
                                } else {
                                    size_and_payloads(&item.path())?.0
                                });
                            }
                        }
                        Ok(bytes)
                    })()
                    .unwrap_or(fresh.bytes);
                    result.freed_bytes = result
                        .freed_bytes
                        .saturating_add(fresh.bytes.saturating_sub(remaining));
                    result.failed_entries += 1;
                    let request =
                        CleanupRequest::for_entry(&app_root, &account, &fresh, false, &error)?;
                    queue_request(&account, &request)?;
                    result.errors.push(EntryError {
                        entry: fresh.name,
                        code: format!("DELETE_FAILED: {error}"),
                    });
                }
            }
        }
        result.remaining_bytes = collect(&app_root, &account, &staging)?.0.total_bytes;
        account.validate()?;
        Ok(result)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn cmd_media_split_temp_status(
    app_handle: tauri::AppHandle,
    owner_id: String,
) -> Result<TempStatus, String> {
    let root = app_handle
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    scan_all_at(&root, &account).await
}

#[tauri::command]
pub(crate) async fn cmd_media_split_temp_clear(
    app_handle: tauri::AppHandle,
    owner_id: String,
) -> Result<CleanupResult, String> {
    let root = app_handle
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    clear_all_at(&root, &account).await
}

const CLEANUP_REQUESTS: &str = ".media-split-temp-cleanups";

#[derive(Clone, Serialize, Deserialize)]
struct CleanupRequest {
    version: u32,
    owner_id: i64,
    app_root: PathBuf,
    directory: PathBuf,
    key_hex: String,
    published: bool,
    code: String,
}

impl CleanupRequest {
    fn for_entry(
        app_root: &Path,
        account: &AccountGuard,
        entry: &Entry,
        published: bool,
        code: &str,
    ) -> Result<Self, String> {
        Ok(Self {
            version: 1,
            owner_id: account.owner,
            app_root: app_root.into(),
            directory: entry.path.clone(),
            key_hex: entry.key.clone().ok_or("INVALID_OWNER")?,
            published,
            code: code.into(),
        })
    }
    fn path(&self) -> PathBuf {
        self.app_root.join(CLEANUP_REQUESTS).join(format!(
            "{}-{}.json",
            self.owner_id,
            &self.key_hex[..32]
        ))
    }
}

fn queue_request(account: &AccountGuard, request: &CleanupRequest) -> Result<(), String> {
    account.validate()?;
    if request.version != 1
        || request.owner_id != account.owner
        || request.app_root != account.root
        || !valid_key(&request.key_hex)
    {
        return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
    }
    ordinary_node(&request.app_root, true)?;
    private_directory(&request.app_root.join(CLEANUP_REQUESTS))?;
    account.commit(|| {
        let mut bounded = request.clone();
        bounded.code = bounded.code.chars().take(2048).collect();
        match fs::symlink_metadata(request.path()) {
            Ok(_) => {
                ordinary_node(&request.path(), false)?;
                let mut bytes = Vec::new();
                File::open(request.path())
                    .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
                    .map_err(|error| error.to_string())?;
                if bytes.len() > 65_536 {
                    return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
                }
                let previous: CleanupRequest = serde_json::from_slice(&bytes)
                    .map_err(|_| "MEDIA_SPLIT_TEMP_INVALID_REQUEST")?;
                if previous.version != 1
                    || previous.owner_id != request.owner_id
                    || previous.app_root != request.app_root
                    || previous.key_hex != request.key_hex
                {
                    return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
                }
                // Later queue/manual cleanup must not downgrade the durable proof
                // that this transfer has already published its remote identity.
                bounded.published |= previous.published;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let bytes = serde_json::to_vec(&bounded).map_err(|error| error.to_string())?;
        if bytes.len() > 65_536 {
            return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
        }
        crate::atomic_fs::write_private_atomic(&request.path(), &bytes)
            .map_err(|error| error.to_string())
    })
}

fn retire_request(account: &AccountGuard, request: &CleanupRequest) -> Result<(), String> {
    account.commit(|| match fs::symlink_metadata(request.path()) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
        Ok(_) => {
            ordinary_node(&request.path(), false)?;
            fs::remove_file(request.path()).map_err(|error| error.to_string())
        }
    })
}

fn pending_requests(app_root: &Path, owner: i64) -> Result<Vec<CleanupRequest>, String> {
    let directory = app_root.join(CLEANUP_REQUESTS);
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
        Ok(_) => {
            ordinary_node(&directory, true)?;
        }
    }
    let mut requests = Vec::new();
    for item in fs::read_dir(&directory).map_err(|error| error.to_string())? {
        let item = item.map_err(|error| error.to_string())?;
        let name = item.file_name();
        let name = name.to_str().unwrap_or_default();
        if !name.starts_with(&format!("{owner}-")) || !name.ends_with(".json") {
            continue;
        }
        ordinary_node(&item.path(), false)?;
        let mut bytes = Vec::new();
        File::open(item.path())
            .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if bytes.len() > 65_536 {
            return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
        }
        let request: CleanupRequest =
            serde_json::from_slice(&bytes).map_err(|_| "MEDIA_SPLIT_TEMP_INVALID_REQUEST")?;
        if request.version != 1
            || request.owner_id != owner
            || request.app_root != app_root
            || !valid_key(&request.key_hex)
            || request.path().file_name() != Some(item.file_name().as_os_str())
        {
            return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
        }
        requests.push(request);
    }
    Ok(requests)
}

/// A durable cleanup ticket exists before any helper can write a payload.
/// Dropping an interrupted async operation never deletes while a writer lives;
/// a later maintenance pass must acquire the uploader's OS lease first.
pub(crate) struct UploadCleanupGuard {
    account: AccountGuard,
    request: CleanupRequest,
}

impl UploadCleanupGuard {
    pub(crate) fn new(
        app_root: &Path,
        account: &AccountGuard,
        directory: &Path,
        key_hex: &str,
    ) -> Result<Self, String> {
        if !valid_key(key_hex)
            || directory.file_name().and_then(|name| name.to_str())
                != Some(format!("{CACHE_PREFIX}{}", &key_hex[..32]).as_str())
        {
            return Err("MEDIA_SPLIT_TEMP_INVALID_DIRECTORY".into());
        }
        let request = CleanupRequest {
            version: 1,
            owner_id: account.owner,
            app_root: app_root.into(),
            directory: directory.into(),
            key_hex: key_hex.into(),
            published: false,
            code: String::new(),
        };
        queue_request(account, &request)?;
        Ok(Self {
            account: account.clone(),
            request,
        })
    }
    pub(crate) async fn finish(self, regeneration_safe: bool) -> Result<CleanupResult, String> {
        finish_upload_at(
            &self.request.app_root,
            &self.account,
            &self.request.directory,
            &self.request.key_hex,
            regeneration_safe,
        )
        .await
    }
    pub(crate) async fn finish_success(mut self) -> Result<CleanupResult, String> {
        self.request.published = true;
        queue_request(&self.account, &self.request)?;
        finish_success_at(
            &self.request.app_root,
            &self.account,
            &self.request.directory,
            &self.request.key_hex,
        )
        .await
    }
}

fn add_result(result: &mut CleanupResult, addition: CleanupResult) {
    result.freed_bytes = result.freed_bytes.saturating_add(addition.freed_bytes);
    result.removed_entries += addition.removed_entries;
    result.skipped_entries += addition.skipped_entries;
    result.failed_entries += addition.failed_entries;
    result.remaining_bytes = result
        .remaining_bytes
        .saturating_add(addition.remaining_bytes);
    result.errors.extend(addition.errors);
}

fn finish_locked(
    app_root: &Path,
    account: &AccountGuard,
    directory: &Path,
    key_hex: &str,
    regeneration_safe: bool,
    published: bool,
) -> Result<CleanupResult, String> {
    validate_account_root(app_root, account)?;
    if !valid_key(key_hex) {
        return Err("MEDIA_SPLIT_TEMP_INVALID_REQUEST".into());
    }
    let staging = directory
        .parent()
        .ok_or("MEDIA_SPLIT_TEMP_INVALID_DIRECTORY")?;
    crate::media_split_storage::validate_root_at(app_root, staging)?;
    let published = published
        || pending_requests(app_root, account.owner)?
            .iter()
            .any(|request| request.key_hex == key_hex && request.published);
    let request = CleanupRequest {
        version: 1,
        owner_id: account.owner,
        app_root: app_root.into(),
        directory: directory.into(),
        key_hex: key_hex.into(),
        published,
        code: String::new(),
    };
    let references = references(app_root, account.owner)?;
    let mut result = CleanupResult::default();
    let candidates = fs::read_dir(staging)
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|item| item.file_name().to_str().and_then(directory_key) == Some(&key_hex[..32]))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        retire_request(account, &request)?;
        return Ok(result);
    }
    for item in candidates {
        let Some(mut entry) = inspect_entry(
            item.path(),
            item.file_name().to_string_lossy().into(),
            app_root,
            account,
            &references,
        )?
        else {
            continue;
        };
        if entry.owner.as_ref().is_none_or(|owner| {
            owner.owner_id != account.owner
                || owner.key_hex != key_hex
                || owner.app_root != account.root
        }) {
            result.skipped_entries += 1;
            result.errors.push(EntryError {
                entry: entry.name,
                code: "UNKNOWN_OWNER".into(),
            });
            continue;
        }
        let has_receipt = references.receipts.contains_key(&key_hex[..32]);
        let safe = !published
            && regeneration_safe
            && crate::media_split::can_regenerate_cache_at(account, key_hex, &entry.path)?;
        if matches!(entry.retained.as_deref(), Some("TASK_IN_USE"))
            && (published || safe || !has_receipt)
        {
            entry.retained = None;
        }
        if published
            && matches!(
                entry.retained.as_deref(),
                Some("RESUME_DATA" | "RECOVERY_METADATA" | "SOURCE_MISSING")
            )
        {
            entry.retained = None;
        }
        if !published && has_receipt && !safe {
            entry.retained = Some("RESUME_DATA".into());
        }
        if let Some(code) = entry.retained {
            result.skipped_entries += 1;
            result.remaining_bytes = result
                .remaining_bytes
                .saturating_add(payload_bytes(&entry.path)?);
            result.errors.push(EntryError {
                entry: entry.name,
                code,
            });
            continue;
        }
        entry.keep_metadata = has_receipt && !published;
        if entry.keep_metadata {
            entry.bytes = payload_bytes(&entry.path)?;
        } else {
            entry.bytes = size_and_payloads(&entry.path)?.0;
        }
        match remove_disposable(&entry, account, staging) {
            Ok(()) => {
                result.removed_entries += 1;
                result.freed_bytes = result.freed_bytes.saturating_add(entry.bytes);
            }
            Err(error) => {
                let remaining = (|| -> Result<u64, String> {
                    let mut remaining = 0u64;
                    for item in fs::read_dir(staging).map_err(|error| error.to_string())? {
                        let item = item.map_err(|error| error.to_string())?;
                        if item.file_name().to_str().and_then(directory_key) == Some(&key_hex[..32])
                        {
                            let bytes = if entry.keep_metadata {
                                payload_bytes(&item.path())?
                            } else {
                                size_and_payloads(&item.path())?.0
                            };
                            remaining = remaining.saturating_add(bytes);
                        }
                    }
                    Ok(remaining)
                })()
                .unwrap_or(entry.bytes);
                result.freed_bytes = result
                    .freed_bytes
                    .saturating_add(entry.bytes.saturating_sub(remaining));
                result.failed_entries += 1;
                result.remaining_bytes = result.remaining_bytes.saturating_add(remaining);
                result.errors.push(EntryError {
                    entry: entry.name,
                    code: format!("DELETE_FAILED: {error}"),
                });
                let mut deferred = request.clone();
                deferred.code = error;
                queue_request(account, &deferred)?;
            }
        }
    }
    if result.failed_entries == 0 && (!published || result.skipped_entries == 0) {
        retire_request(account, &request)?;
    }
    account.validate()?;
    Ok(result)
}

/// Caller owns the cache lease and has already killed and reaped all writers.
pub(crate) async fn finish_upload_at(
    app_root: &Path,
    account: &AccountGuard,
    directory: &Path,
    key_hex: &str,
    regeneration_safe: bool,
) -> Result<CleanupResult, String> {
    // Do not suspend or detach deletion from the caller-owned lease. An outer
    // future abort must not release that lease while a cleaner is still running.
    let mut request = CleanupRequest {
        version: 1,
        owner_id: account.owner,
        app_root: app_root.into(),
        directory: directory.into(),
        key_hex: key_hex.into(),
        published: false,
        code: String::new(),
    };
    queue_request(account, &request)?;
    let result = finish_locked(
        app_root,
        account,
        directory,
        key_hex,
        regeneration_safe,
        false,
    );
    if let Err(error) = &result {
        request.code = error.clone();
        queue_request(account, &request)?;
    }
    result
}

/// Remote publication is durably confirmed; the caller retires the receipt
/// only after this returns without deletion failures.
pub(crate) async fn finish_success_at(
    app_root: &Path,
    account: &AccountGuard,
    directory: &Path,
    key_hex: &str,
) -> Result<CleanupResult, String> {
    // The caller owns the lease until this bounded, flat cleanup completes.
    let mut request = CleanupRequest {
        version: 1,
        owner_id: account.owner,
        app_root: app_root.into(),
        directory: directory.into(),
        key_hex: key_hex.into(),
        published: true,
        code: String::new(),
    };
    queue_request(account, &request)?;
    let result = finish_locked(app_root, account, directory, key_hex, true, true);
    if let Err(error) = &result {
        request.code = error.clone();
        queue_request(account, &request)?;
    }
    result
}

pub(crate) async fn scan_all_at(
    app_root: &Path,
    account: &AccountGuard,
) -> Result<TempStatus, String> {
    validate_account_root(app_root, account)?;
    let config = crate::media_split_storage::config_at(app_root)?;
    let mut result = TempStatus {
        directory: config.directory.to_string_lossy().into(),
        ..TempStatus::default()
    };
    for root in crate::media_split_storage::known_roots(app_root)? {
        let status = async {
            if !root.try_exists().map_err(|error| error.to_string())? {
                return Ok(None);
            }
            crate::media_split_storage::validate_root_at(app_root, &root)?;
            scan_at(app_root, account, &root).await.map(Some)
        }
        .await;
        let status = match status {
            Ok(Some(status)) => status,
            Ok(None) => continue,
            Err(error) => {
                account.validate()?;
                result.errors.push(EntryError {
                    entry: root.to_string_lossy().into(),
                    code: format!("SCAN_FAILED: {error}"),
                });
                continue;
            }
        };
        result.total_bytes = result.total_bytes.saturating_add(status.total_bytes);
        result.reclaimable_bytes = result
            .reclaimable_bytes
            .saturating_add(status.reclaimable_bytes);
        result.retained_bytes = result.retained_bytes.saturating_add(status.retained_bytes);
        result.entry_count += status.entry_count;
        result.reclaimable_entries += status.reclaimable_entries;
        result.retained_entries += status.retained_entries;
        result.errors.extend(
            status
                .errors
                .into_iter()
                .filter(|error| !error.code.starts_with("CLEANUP_PENDING: ")),
        );
    }
    let pending = pending_requests(app_root, account.owner)?;
    result.pending_cleanup_entries = pending.len();
    result.errors.extend(
        pending
            .into_iter()
            .filter(|request| !request.code.is_empty())
            .map(|request| EntryError {
                entry: request
                    .directory
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                code: format!("CLEANUP_PENDING: {}", request.code),
            }),
    );
    account.validate()?;
    Ok(result)
}

pub(crate) async fn clear_all_at(
    app_root: &Path,
    account: &AccountGuard,
) -> Result<CleanupResult, String> {
    validate_account_root(app_root, account)?;
    let mut result = CleanupResult::default();
    for root in crate::media_split_storage::known_roots(app_root)? {
        let addition = async {
            if !root.try_exists().map_err(|error| error.to_string())? {
                return Ok(None);
            }
            crate::media_split_storage::validate_root_at(app_root, &root)?;
            clear_at(app_root, account, &root).await.map(Some)
        }
        .await;
        match addition {
            Ok(Some(addition)) => add_result(&mut result, addition),
            Ok(None) => {}
            Err(error) => {
                account.validate()?;
                result.failed_entries += 1;
                result.errors.push(EntryError {
                    entry: root.to_string_lossy().into(),
                    code: format!("CLEANUP_FAILED: {error}"),
                });
            }
        }
    }
    account.validate()?;
    Ok(result)
}

/// This is also the restart path for a guard dropped during cancellation.
/// It never touches another account, unknown roots, or a live writer's lease.
pub(crate) async fn maintenance_at(
    app_root: &Path,
    account: &AccountGuard,
) -> Result<CleanupResult, String> {
    validate_account_root(app_root, account)?;
    let requests = pending_requests(app_root, account.owner)?;
    let mut result = CleanupResult::default();
    for request in requests {
        let _lease = match acquire_lease(app_root, &request.key_hex) {
            Ok(lease) => lease,
            Err(error) => {
                if error == "MEDIA_SPLIT_TEMP_BUSY" {
                    result.skipped_entries += 1;
                } else {
                    result.failed_entries += 1;
                    let mut deferred = request.clone();
                    deferred.code = error.clone();
                    queue_request(account, &deferred)?;
                }
                result.errors.push(EntryError {
                    entry: request.directory.to_string_lossy().into(),
                    code: error,
                });
                continue;
            }
        };
        let addition = if request.published {
            finish_success_at(app_root, account, &request.directory, &request.key_hex).await
        } else {
            match crate::media_split::can_regenerate_cache_at(
                account,
                &request.key_hex,
                &request.directory,
            ) {
                Ok(safe) => {
                    finish_upload_at(
                        app_root,
                        account,
                        &request.directory,
                        &request.key_hex,
                        safe,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        };
        match addition {
            Ok(addition) => add_result(&mut result, addition),
            Err(error) => {
                let mut request = request;
                request.code = error.clone();
                queue_request(account, &request)?;
                result.failed_entries += 1;
                result.errors.push(EntryError {
                    entry: request.directory.to_string_lossy().into(),
                    code: error,
                });
            }
        }
    }
    add_result(&mut result, clear_all_at(app_root, account).await?);
    account.validate()?;
    Ok(result)
}

/// Terminal queue cleanup may encounter an uploader still releasing its lease.
/// In that case persist a retry rather than deleting under its child process.
pub(crate) async fn cleanup_job_at(
    app_root: &Path,
    account: &AccountGuard,
    job: &TransferJob,
) -> Result<CleanupResult, String> {
    validate_account_root(app_root, account)?;
    let Some(key) = crate::media_split::cache_key_for_job(app_root, account.owner, job)? else {
        return Ok(CleanupResult::default());
    };
    let published = pending_requests(app_root, account.owner)?
        .iter()
        .any(|request| request.key_hex == key && request.published);
    let mut result = CleanupResult::default();
    for root in crate::media_split_storage::known_roots(app_root)? {
        let directory = root.join(format!("{CACHE_PREFIX}{}", &key[..32]));
        if !directory.try_exists().map_err(|error| error.to_string())? {
            continue;
        }
        let mut request = CleanupRequest {
            version: 1,
            owner_id: account.owner,
            app_root: app_root.into(),
            directory: directory.clone(),
            key_hex: key.clone(),
            published,
            code: String::new(),
        };
        let _lease = match acquire_lease(app_root, &key) {
            Ok(lease) => lease,
            Err(error) if error == "MEDIA_SPLIT_TEMP_BUSY" => {
                request.code = error.clone();
                queue_request(account, &request)?;
                result.skipped_entries += 1;
                result.errors.push(EntryError {
                    entry: directory.to_string_lossy().into(),
                    code: error,
                });
                continue;
            }
            Err(error) => return Err(error),
        };
        let addition = if published {
            finish_success_at(app_root, account, &directory, &key).await?
        } else {
            let safe = crate::media_split::can_regenerate_cache_at(account, &key, &directory)?;
            finish_upload_at(app_root, account, &directory, &key, safe).await?
        };
        add_result(&mut result, addition);
    }
    account.validate()?;
    Ok(result)
}
