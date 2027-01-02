//! Real local scans preserve canonical paths, recorded hashes and racy timestamp checks.
use super::{
    planner::{FileTree, SyncedTree, TreeEntry},
    policy, RACY_MTIME_WINDOW_SECS,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// Comparisons use NFC and Telegram's separator. TreeEntry retains the
/// spelling from the local filesystem for I/O and collision detection.
pub(crate) fn canonical_sync_key(rel: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    rel.nfc()
        .map(|ch| if ch == '\\' { '/' } else { ch })
        .collect()
}

pub(super) fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Whether a local scan may trust hashes recorded by an earlier cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalScanMode {
    /// Read and hash every file.
    HashEveryFile,
    /// Reuse the recorded hash of a file whose size and modification time
    /// still match what was recorded when it was last in sync.
    ReuseRecordedHashes,
}

/// Result of walking a mapped local folder.
#[derive(Debug, Default)]
pub(crate) struct LocalScan {
    pub tree: FileTree,
    /// Files whose content was read and hashed in this scan.
    pub hashed: usize,
    /// Files whose recorded hash was reused.
    pub reused: usize,
    /// Unchanged files whose recorded size or modification time is out of date
    /// (for example after a download), so later scans can reuse their hash.
    pub refresh_metadata: Vec<TreeEntry>,
}

#[derive(Clone)]
struct RecordedLocalFile {
    file_size: u64,
    modified_at: Option<i64>,
    hash: String,
}

fn recorded_local_files(synced: &SyncedTree) -> HashMap<String, RecordedLocalFile> {
    synced
        .values()
        .filter(|entry| entry.sync_status == "synced")
        .filter_map(|entry| {
            let hash = entry.local_hash.clone().filter(|hash| !hash.is_empty())?;
            Some((
                canonical_sync_key(&entry.relative_path),
                RecordedLocalFile {
                    file_size: entry.file_size,
                    modified_at: entry.local_mtime,
                    hash,
                },
            ))
        })
        .collect()
}

/// A timestamp is trustworthy only once it is old enough that another write
/// could not share the same second.
pub(super) fn settled_mtime(modified_at: Option<i64>, now: i64) -> Option<i64> {
    modified_at.filter(|modified_at| now - *modified_at >= RACY_MTIME_WINDOW_SECS)
}

pub(crate) async fn scan_local(
    root: &str,
    preferences: &policy::SyncPreferences,
    mode: LocalScanMode,
    synced: Option<&SyncedTree>,
) -> Result<LocalScan, String> {
    let root = PathBuf::from(root);
    let preferences = preferences.clone();
    // Recorded hashes are needed in both modes: to reuse them, or to notice
    // that an unchanged file's recorded metadata has gone stale.
    let recorded = synced.map(recorded_local_files).unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let canonical_root = root.canonicalize().map_err(|error| error.to_string())?;
        let now = crate::app_time::unix_seconds();
        let mut scan = LocalScan::default();
        let entries = walkdir::WalkDir::new(&canonical_root).follow_links(false).into_iter().filter_entry(|entry| {
            if entry.depth() == 0 { return true; }
            let relative = entry.path().strip_prefix(&canonical_root).unwrap_or(entry.path()).components().map(|component| component.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            if relative.contains('\\') { return true; }
            let relative = canonical_sync_key(&relative);
            !(preferences.ignores(&relative) || (entry.file_type().is_dir() && preferences.ignores(&format!("{relative}/"))))
        });
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry.file_type().is_file() {
                continue;
            }
            if entry
                .file_name()
                .to_string_lossy()
                .ends_with(".td-sync-tmp")
            {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(&canonical_root)
                .map_err(|error| error.to_string())?;
            let relative_path = relative
                .components()
                .map(|part| {
                    part.as_os_str().to_str().ok_or_else(|| {
                        format!(
                            "Folder contains a non-UTF-8 filename that cannot be represented safely: {}",
                            entry.path().display()
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("/");
            let metadata = entry.metadata().map_err(|error| error.to_string())?;
            let modified_at = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|value| value.as_secs() as i64);
            if relative_path.contains('\\') {
                return Err("A local filename contains a reserved sync path separator".into());
            }
            let key = canonical_sync_key(&relative_path);
            if let Some(existing) = scan.tree.get_mut(&key) {
                existing.ambiguous = true;
                continue;
            }
            let previous = recorded.get(&key);
            let metadata_matches = previous.is_some_and(|previous| {
                previous.file_size == metadata.len()
                    && previous.modified_at.is_some()
                    && previous.modified_at == settled_mtime(modified_at, now)
            });
            let hash = match previous {
                Some(previous)
                    if mode == LocalScanMode::ReuseRecordedHashes && metadata_matches =>
                {
                    scan.reused += 1;
                    previous.hash.clone()
                }
                _ => {
                    scan.hashed += 1;
                    hash_file(entry.path())?
                }
            };
            let tree_entry = TreeEntry {
                ambiguous: false,
                relative_path,
                hash,
                file_size: metadata.len(),
                modified_at,
                message_id: None,
                publication_identity: None,
            };
            if previous.is_some_and(|previous| previous.hash == tree_entry.hash)
                && !metadata_matches
                && settled_mtime(modified_at, now).is_some()
            {
                scan.refresh_metadata.push(TreeEntry {
                    relative_path: key.clone(),
                    ..tree_entry.clone()
                });
            }
            scan.tree.insert(key, tree_entry);
        }
        Ok(scan)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
}
