//! Cached-preview lookup, pins and deletion retain account and category ownership.
#[cfg(desktop)]
use super::heic::{heic_association_key, HeicRendition};
use super::{
    admission::{cache_entries, kept, private_directory, temporary},
    coordination::{category_lock, file_lock},
};
use crate::workspace::{
    cache_core::{self, state as cache_state},
    store::Store,
    AccountGuard,
};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) fn cached_preview_at(
    cache: &Path,
    account: &AccountGuard,
    key: &str,
) -> Result<Option<PathBuf>, String> {
    account.validate()?;
    let Some(identity) =
        Store::open(&account.root, account.owner)?.record::<String>("asset-identity-v1", key)?
    else {
        return crate::legacy_external::historical_preview(account, cache, key);
    };
    let directory = private_directory(
        cache,
        &[
            "previews",
            "workspace",
            &account.owner.to_string(),
            "previews",
        ],
        false,
    )?;
    let prefix = format!(
        "{:x}.",
        Sha256::digest(format!("raster-v2:{key}:{identity}:false").as_bytes())
    );
    let newest = cache_entries(&directory)?
        .into_iter()
        .filter(|(path, meta)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
                && meta.len() > 0
                && !temporary(path)
                && path.extension().is_none_or(|extension| extension != "pin")
        })
        .max_by_key(|(_, meta)| meta.modified().unwrap_or(SystemTime::UNIX_EPOCH))
        .map(|(path, _)| path);
    account.validate()?;
    Ok(newest)
}
pub(crate) async fn set_pinned_at(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    pinned: bool,
) -> Result<bool, String> {
    account.validate()?;
    let cache = cache.canonicalize().unwrap_or(cache);
    let directory = private_directory(
        &cache,
        &[
            "previews",
            "workspace",
            &account.owner.to_string(),
            "previews",
        ],
        false,
    )?;
    let _category = category_lock(&directory).read_owned().await;
    tokio::task::spawn_blocking(move || {
        let Some(path) = cached_preview_at(&cache, &account, &key)? else {
            return Ok(false);
        };
        account.validate()?;
        #[cfg(desktop)]
        let store = Store::open(&account.root, account.owner)?;
        let _mutation = cache_state();
        if !std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.file_type().is_file() && meta.len() > 0)
        {
            return Ok(false);
        }
        let paired = vec![path.clone()];
        #[cfg(desktop)]
        let mut paired = paired;
        #[cfg(desktop)]
        if let Some(saved) = store.record::<HeicRendition>(
            "heic-rendition-v1",
            &heic_association_key(&key, &path.canonicalize().map_err(|e| e.to_string())?),
        )? {
            if saved.source == path
                && saved.rendition.parent() == Some(directory.as_path())
                && std::fs::symlink_metadata(&saved.rendition)
                    .is_ok_and(|meta| meta.file_type().is_file())
            {
                paired.push(saved.rendition);
            }
        }
        for path in &paired {
            let marker = path.with_extension("pin");
            if pinned {
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                use std::io::Write;
                let mut file = options.open(&marker).map_err(|e| e.to_string())?;
                file.write_all(b"pinned").map_err(|e| e.to_string())?;
                file.sync_all().map_err(|e| e.to_string())?;
            } else if let Err(error) = std::fs::remove_file(&marker) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(error.to_string());
                }
            }
        }
        drop(_mutation);
        if let Err(error) = account.validate() {
            if pinned {
                for path in paired {
                    let _ = std::fs::remove_file(path.with_extension("pin"));
                }
            }
            return Err(error);
        }
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn delete_cached_at(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    thumbnail: bool,
) -> Result<(), String> {
    account.validate()?;
    cache_core::register(&cache, Some(&account.root))?;
    let owner = account.owner.to_string();
    let _file = file_lock(format!(
        "{}:{owner}:{key}",
        cache
            .canonicalize()
            .unwrap_or_else(|_| cache.clone())
            .to_string_lossy()
    ))
    .await
    .lock_owned()
    .await;
    let directory = private_directory(
        &cache,
        &[
            "previews",
            "workspace",
            &owner,
            if thumbnail { "thumbnails" } else { "previews" },
        ],
        false,
    )?;
    let _category = category_lock(&directory).read_owned().await;
    tokio::task::spawn_blocking(move || {
        account.validate()?;
        let Some(identity) = Store::open(&account.root, account.owner)?
            .record::<String>("asset-identity-v1", &key)?
        else {
            return Ok(());
        };
        let prefix = format!(
            "{:x}.",
            Sha256::digest(format!("raster-v2:{key}:{identity}:{thumbnail}").as_bytes())
        );
        let state = cache_state();
        for (path, _) in cache_entries(&directory)? {
            account.validate()?;
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
                && !kept(&path)
                && !state.paths.contains_key(&path)
            {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
            }
        }
        account.validate()
    })
    .await
    .map_err(|e| e.to_string())?
}
