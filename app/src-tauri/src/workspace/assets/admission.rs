//! Asset admission retains request, capacity and publication leases through all workers.
#[cfg(feature = "native-e2e")]
use super::native_fixture::MetadataWriteObservation;
use super::{
    coordination::{category_lock, file_lock, ActivePath, Request, ASSET_READERS},
    download::{prune_directory, verify_length},
    source::{disposable_name, AssetSource},
    thumbnail::{render_thumbnail, ThumbnailInput},
    THUMB_OUTPUT_LIMIT, THUMB_SOURCE_LIMIT,
};
use crate::workspace::{
    cache_core::{self, state as cache_state},
    store::{Store, WorkspaceFile},
    AccountGuard,
};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{Duration, SystemTime},
};
use tokio::sync::Semaphore;

const ORPHAN_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(super) struct CacheReservation {
    token: String,
    directory: PathBuf,
    epoch: u64,
}
impl CacheReservation {
    pub(super) async fn reserve(
        directory: &Path,
        token: &str,
        bytes: u64,
        _thumbnail: bool,
    ) -> Result<Self, String> {
        let directory = directory.to_path_buf();
        let token = token.to_string();
        tokio::task::spawn_blocking(move || {
            let epoch = cache_state().reserve(&directory, &token, bytes)?;
            Ok(Self {
                token,
                directory,
                epoch,
            })
        })
        .await
        .map_err(|e| e.to_string())?
    }
    pub(super) fn cancelled(&self) -> bool {
        cache_state()
            .check(&self.directory, &self.token, self.epoch)
            .is_err()
    }
}
impl Drop for CacheReservation {
    fn drop(&mut self) {
        cache_state().reservations.remove(&self.token);
    }
}
pub(super) fn kept(path: &Path) -> bool {
    cache_core::kept(path)
}

pub(super) fn temporary(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext == "part" || ext == "source")
}
pub(super) fn orphan_age(meta: &std::fs::Metadata) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age >= ORPHAN_AGE)
}

pub(super) fn private_directory(
    base: &Path,
    components: &[&str],
    create: bool,
) -> Result<PathBuf, String> {
    if create {
        std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    }
    let mut path = base.to_path_buf();
    for component in components {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Err("STORAGE_UNAVAILABLE: Unexpected cache directory".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    std::fs::create_dir(&path).map_err(|e| e.to_string())?;
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(path)
}
pub(super) fn cache_entries(directory: &Path) -> Result<Vec<(PathBuf, std::fs::Metadata)>, String> {
    cache_core::entries(directory)
}
pub fn configure_limits(previews: u64, thumbnails: u64) {
    cache_core::configure(previews, thumbnails);
}
pub fn limits() -> (u64, u64) {
    cache_core::limits()
}
pub(crate) async fn asset_at<F, Fut>(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    thumbnail: bool,
    request_id: Option<String>,
    resolve: F,
) -> Result<String, String>
where
    F: FnOnce() -> Fut,
    Fut:
        std::future::Future<Output = Result<(WorkspaceFile, Option<Box<dyn AssetSource>>), String>>,
{
    asset_at_inner(cache, account, key, thumbnail, request_id, false, resolve).await
}

pub(crate) async fn asset_at_inner<F, Fut>(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    thumbnail: bool,
    request_id: Option<String>,
    historical: bool,
    resolve: F,
) -> Result<String, String>
where
    F: FnOnce() -> Fut,
    Fut:
        std::future::Future<Output = Result<(WorkspaceFile, Option<Box<dyn AssetSource>>), String>>,
{
    account.validate()?;
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let cache = cache.canonicalize().map_err(|e| e.to_string())?;
    cache_core::register(&cache, Some(&account.root))?;
    let owner_id = account.owner.to_string();
    let category = if thumbnail { "thumbnails" } else { "previews" };
    let directory = private_directory(
        &cache,
        &["previews", "workspace", &owner_id, category],
        false,
    )?;
    let request = Request::new(&owner_id, request_id, directory.clone())?;
    let semaphore = ASSET_READERS
        .get_or_init(|| Arc::new(Semaphore::new(3)))
        .clone();
    let capacity = Arc::new(tokio::select! {
        value=semaphore.acquire_owned()=>value.map_err(|_|"Preview service stopped")?,
        error=request.interrupted(&account)=>return Err(error),
    });
    let lock = file_lock(format!("{}:{owner_id}:{key}", cache.to_string_lossy())).await;
    let file_guard = Arc::new(
        tokio::select! {value=lock.lock_owned()=>value,error=request.interrupted(&account)=>return Err(error)},
    );
    let category_guard = Arc::new(category_lock(&directory).read_owned().await);
    if request.cancelled() || cache_state().clearing.contains_key(&directory) {
        return Err("CANCELLED".into());
    }
    account.validate()?;
    private_directory(
        &cache,
        &["previews", "workspace", &owner_id, category],
        true,
    )?;
    if historical {
        let scope = account.clone();
        let base = cache.clone();
        let record_key = key.clone();
        let legacy = tokio::task::spawn_blocking(move || {
            crate::legacy_external::historical_asset(&scope, &base, &record_key, thumbnail)
        })
        .await
        .map_err(|e| e.to_string())??;
        if let Some((path, proof)) = legacy {
            // Retain admission/category guards through the full digest. Clear
            // invalidates the request before it waits for the same category.
            let legacy = Arc::new(crate::commands::preview::LegacyPreviewUse::new(&path));
            // Tuple fields drop in order. Unregister the active legacy path
            // before releasing the category lock that lets clear proceed.
            let lease = (
                legacy.clone(),
                capacity.clone(),
                file_guard.clone(),
                category_guard.clone(),
            );
            crate::external_files::reuse_cached_retained(account.clone(), path.clone(), lease)
                .await?;
            let scope = account.clone();
            let base = cache.clone();
            let candidate = path.clone();
            let holds = (capacity.clone(), file_guard.clone(), category_guard.clone());
            let valid = tokio::task::spawn_blocking(move || {
                let _holds = holds;
                proof.check(&scope, &base, &candidate)
            })
            .await
            .map_err(|e| e.to_string())??;
            account.validate()?;
            if request.cancelled() || !cache_state().valid(&directory, request.epoch) {
                return Err("CANCELLED".into());
            }
            if !valid {
                return Err("FILE_OPEN_REFUSED: Legacy cache record changed".into());
            }
            return Ok(path.to_string_lossy().into_owned());
        }
    }
    let (file, source) = tokio::select! {
        result=tokio::time::timeout(Duration::from_secs(60),resolve())=>result.map_err(|_|"NETWORK_UNAVAILABLE: Preview lookup timed out")??,
        error=request.interrupted(&account)=>return Err(error),
    };
    account.validate()?;
    if file.key != key || file.file.encryption_state != "plain" {
        return Err("ENCRYPTED_PREVIEW_UNAVAILABLE".into());
    }
    if source
        .as_ref()
        .is_some_and(|source| source.info().owner != account.owner)
    {
        return Err("ACCOUNT_CHANGED".into());
    }
    if source
        .as_ref()
        .is_some_and(|source| source.info().size != file.file.size)
    {
        return Err("FILE_CHANGED: Refresh this file".into());
    }
    let scope = account.clone();
    let record_key = key.clone();
    let identity = source.as_ref().map(|source| source.info().identity.clone());
    let flag = request.cancelled.clone();
    let epoch = request.epoch;
    let metadata_directory = directory.clone();
    let holds = (capacity.clone(), file_guard.clone(), category_guard.clone());
    let metadata = tokio::task::spawn_blocking(move || {
        let _holds = holds;
        let check = || -> Result<(), String> {
            scope.validate()?;
            if flag.load(Ordering::SeqCst) || !cache_state().valid(&metadata_directory, epoch) {
                return Err("CANCELLED".into());
            }
            Ok(())
        };
        check()?;
        let store = Store::open(&scope.root, scope.owner)?;
        match identity {
            Some(identity) => {
                #[cfg(feature = "native-e2e")]
                let _metadata = MetadataWriteObservation::new();
                store.transaction(|| {
                    check()?;
                    store.put_record("asset-identity-v1", &record_key, &identity)?;
                    check()?;
                    Ok(identity)
                })
            }
            None => {
                let identity = store
                    .record::<String>("asset-identity-v1", &record_key)?
                    .ok_or_else(|| "NETWORK_UNAVAILABLE: No verified cached media".to_string())?;
                check()?;
                Ok(identity)
            }
        }
    });
    let identity = tokio::select! {result=metadata=>result.map_err(|e|e.to_string())??,error=request.interrupted(&account)=>return Err(error)};
    let target = directory.join(disposable_name(&file, &identity, thumbnail));
    let target_guard = Arc::new(ActivePath::new(
        target.clone(),
        request.token.clone(),
        false,
    ));
    let cap = if thumbnail { limits().1 } else { limits().0 };
    match std::fs::symlink_metadata(&target) {
        Ok(metadata)
            if metadata.file_type().is_file()
                && (metadata.len() <= cap || kept(&target))
                && (if thumbnail {
                    metadata.len() > 0
                } else {
                    metadata.len() == file.file.size
                }) =>
        {
            let reusable = if thumbnail {
                let handle = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&target)
                    .map_err(|e| e.to_string())?;
                handle
                    .set_times(std::fs::FileTimes::new().set_modified(SystemTime::now()))
                    .map_err(|e| e.to_string())?;
                true
            } else {
                crate::external_files::reuse_cached(account.clone(), target.clone()).await?
            };
            account.validate()?;
            if request.cancelled() {
                return Err("CANCELLED".into());
            }
            // Preserve legacy internal availability without granting external
            // opening. Rejected registered files are never deleted here.
            if reusable || !thumbnail {
                return Ok(target.to_string_lossy().into_owned());
            }
        }
        Ok(metadata) if metadata.file_type().is_file() => {
            std::fs::remove_file(&target).map_err(|e| e.to_string())?
        }
        Ok(_) => return Err("STORAGE_UNAVAILABLE: Invalid preview file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    target_guard.disposable.store(true, Ordering::SeqCst);
    let source = source.ok_or("NETWORK_UNAVAILABLE: Reconnect to Telegram")?;
    if !thumbnail && file.file.size > cap {
        return Err("PREVIEW_TOO_LARGE: Keep this file offline or increase the cache limit".into());
    }
    let operation = async {
        if thumbnail {
            let input = target.with_extension(format!("{}.source", uuid::Uuid::new_v4()));
            let source_guard =
                Arc::new(ActivePath::new(input.clone(), request.token.clone(), true));
            let small = source.info().thumbnail_size.is_some();
            let size = source.info().thumbnail_size.unwrap_or(source.info().size);
            let kind = if small {
                ThumbnailInput::Image
            } else {
                source
                    .info()
                    .fallback
                    .clone()
                    .ok_or("THUMBNAIL_UNAVAILABLE")?
            };
            if size > THUMB_SOURCE_LIMIT {
                return Err("THUMBNAIL_UNAVAILABLE".into());
            }
            let reservation = Arc::new(
                CacheReservation::reserve(
                    &directory,
                    &request.token,
                    size + THUMB_OUTPUT_LIMIT,
                    true,
                )
                .await?,
            );
            let flag = request.cancelled.clone();
            let lease = reservation.clone();
            source
                .download(
                    &input,
                    small,
                    &request,
                    Arc::new(move || flag.load(Ordering::SeqCst) || lease.cancelled()),
                )
                .await?;
            verify_length(
                std::fs::metadata(&input).map_err(|e| e.to_string())?.len(),
                size,
                true,
            )?;
            // Tuple fields drop in order. Complete path cleanup and release
            // its reservation before letting clear or another request enter.
            let holds = (
                source_guard,
                target_guard.clone(),
                reservation.clone(),
                file_guard.clone(),
                category_guard.clone(),
                capacity.clone(),
            );
            let flag = request.cancelled.clone();
            render_thumbnail(
                input,
                target.clone(),
                Some(account.clone()),
                kind,
                Arc::new(move || flag.load(Ordering::SeqCst) || reservation.cancelled()),
                holds,
                Some(request.token.clone()),
            )
            .await?;
        } else {
            let reservation = Arc::new(
                CacheReservation::reserve(&directory, &request.token, file.file.size, false)
                    .await?,
            );
            let flag = request.cancelled.clone();
            let lease = reservation.clone();
            source
                .download(
                    &target,
                    false,
                    &request,
                    Arc::new(move || flag.load(Ordering::SeqCst) || lease.cancelled()),
                )
                .await?;
            verify_length(
                std::fs::metadata(&target).map_err(|e| e.to_string())?.len(),
                file.file.size,
                true,
            )?;
        }
        account.validate()?;
        if request.cancelled() {
            let _ = tokio::fs::remove_file(&target).await;
            return Err("CANCELLED".into());
        }
        let cap = if thumbnail { limits().1 } else { limits().0 };
        if std::fs::metadata(&target).map_err(|e| e.to_string())?.len() > cap {
            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
            return Err("PREVIEW_TOO_LARGE".into());
        }
        let prune_root = directory.clone();
        let preserve = target.clone();
        tokio::task::spawn_blocking(move || prune_directory(&prune_root, cap, Some(&preserve)))
            .await
            .map_err(|e| e.to_string())??;
        if !thumbnail {
            crate::external_files::register_cache_async(
                account.clone(),
                target.clone(),
                cache.clone(),
                file.key.clone(),
                identity.clone(),
            )
            .await?;
        }
        Ok(target.to_string_lossy().into_owned())
    };
    let result =
        tokio::select! {result=operation=>result,error=request.interrupted(&account)=>Err(error)};
    if result.is_ok() {
        let mutation = cache_state();
        if !mutation.valid(&request.directory, request.epoch)
            || request.cancelled.load(Ordering::SeqCst)
        {
            return Err("CANCELLED".into());
        }
        account.validate()?;
        target_guard.disposable.store(false, Ordering::SeqCst);
    }
    result
}
