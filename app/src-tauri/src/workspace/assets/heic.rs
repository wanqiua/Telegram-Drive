//! Verified HEIC rendition publication retains source, pin and decoder relationships.
#[cfg(feature = "native-e2e")]
use super::native_fixture::wait_heic_pin_gate;
use super::{
    admission::{kept, private_directory, CacheReservation},
    coordination::{category_lock, file_lock, ActivePath, Request, ASSET_READERS},
};
use crate::workspace::{
    cache_core::{self, state as cache_state},
    store::Store,
    AccountGuard,
};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};
use tokio::sync::Semaphore;

#[cfg(desktop)]
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct HeicRendition {
    pub(super) source: PathBuf,
    pub(super) fingerprint: String,
    pub(super) rendition: PathBuf,
}
#[cfg(desktop)]
pub(super) fn heic_association_key(key: &str, source: &Path) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            format!("heic-source-pair-v1:{key}:{}", source.to_string_lossy()).as_bytes()
        )
    )
}
#[cfg(desktop)]
fn heic_source_allowed(
    account: &AccountGuard,
    cache: &Path,
    key: &str,
    original: &Path,
) -> Result<(), String> {
    account.validate()?;
    let store = Store::open(&account.root, account.owner)?;
    if !crate::legacy_external::current_allows(&store, key)? {
        return Err("ENCRYPTED_PREVIEW_UNAVAILABLE".into());
    }
    // Fresh previews need not create a plaintext inventory record. Their exact
    // raster identity and private account directory bind them to this file.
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
    if let Some(identity) = store.record::<String>("asset-identity-v1", key)? {
        let prefix = format!(
            "{:x}.",
            Sha256::digest(format!("raster-v2:{key}:{identity}:false").as_bytes())
        );
        if original.parent() == Some(directory.as_path())
            && original
                .file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        {
            return Ok(());
        }
    }
    if let Some(proof) = crate::legacy_external::identify(account, cache, original)? {
        if proof.matches_key(key) && proof.check(account, cache, original)? {
            return Ok(());
        }
    }
    Err("HEIC_SOURCE_REFUSED".into())
}
#[cfg(desktop)]
pub(crate) async fn display_rendition_at(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    original: PathBuf,
    tools: crate::heic::Tools,
    request_id: Option<String>,
) -> Result<String, String> {
    if !crate::heic::is_name(original.to_str().unwrap_or_default()) {
        return Ok(original.to_string_lossy().into_owned());
    }
    account.validate()?;
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let cache = cache.canonicalize().map_err(|e| e.to_string())?;
    cache_core::register(&cache, Some(&account.root))?;
    let owner = account.owner.to_string();
    let directory =
        private_directory(&cache, &["previews", "workspace", &owner, "previews"], true)?;
    let request = Request::new(&owner, request_id, directory.clone())?;
    let capacity = ASSET_READERS
        .get_or_init(|| Arc::new(Semaphore::new(3)))
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "Preview stopped")?;
    let file_guard = file_lock(format!("{}:{owner}:{key}", cache.to_string_lossy()))
        .await
        .lock_owned()
        .await;
    let category = category_lock(&directory).read_owned().await;
    let source_guard = ActivePath::new(
        original.clone(),
        format!("heic-source:{}", request.token),
        false,
    );
    let legacy_guard = crate::commands::preview::LegacyPreviewUse::new(&original);
    // Clear must see both source markers released once the category lock opens,
    // including when only a detached blocking worker still owns this lease.
    let holds = Arc::new((legacy_guard, source_guard, capacity, file_guard, category));
    let scope = account.clone();
    let base = cache.clone();
    let source = original.clone();
    let record_key = key.clone();
    let flag = request.cancelled.clone();
    let validated = crate::external_files::verify_retained(
        account.clone(),
        cache.clone(),
        original.clone(),
        holds.clone(),
        move || {
            scope.validate()?;
            if flag.load(Ordering::SeqCst) {
                return Err("CANCELLED".into());
            }
            let metadata = std::fs::symlink_metadata(&source).map_err(|e| e.to_string())?;
            if !metadata.file_type().is_file()
                || metadata.len() == 0
                || metadata.len() > crate::heic::SOURCE_LIMIT
            {
                return Err("HEIC_PREVIEW_UNAVAILABLE: Invalid or oversized source".into());
            }
            heic_source_allowed(&scope, &base, &record_key, &source)
        },
    )
    .await?;
    let fingerprint = validated.fingerprint.clone();
    let original = validated.checked(&account)?;
    let name = format!(
        "{:x}.jpg",
        Sha256::digest(
            format!(
                "heic-display-v1:{key}:{}:{fingerprint}",
                original.to_string_lossy()
            )
            .as_bytes()
        )
    );
    let target = directory.join(name);
    let target_guard = ActivePath::new(target.clone(), request.token.clone(), false);
    target_guard.cleanup_pin.store(true, Ordering::SeqCst);
    let reservation = if target.exists() {
        None
    } else {
        Some(Arc::new(
            CacheReservation::reserve(
                &directory,
                &request.token,
                crate::heic::OUTPUT_LIMIT * 2,
                false,
            )
            .await?,
        ))
    };
    let permit = if reservation.is_some() {
        Some(
            crate::heic::DECODERS
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "Decoder stopped")?,
        )
    } else {
        None
    };
    let flag = request.cancelled.clone();
    let epoch = request.epoch;
    // Every lease is retained by the worker even when its awaiting caller aborts.
    tokio::task::spawn_blocking(move || {
        // Tuple fields drop in order: clean target/marker before releasing
        // the source, file and category leases, including error/unwind paths.
        let leases = (target_guard, holds, permit);
        let check = || -> Result<(), String> {
            account.validate()?;
            if flag.load(Ordering::SeqCst)
                || !cache_state().valid(&directory, epoch)
                || reservation.as_ref().is_some_and(|lease| lease.cancelled())
            {
                return Err("CANCELLED".into());
            }
            heic_source_allowed(&account, &cache, &key, &original)
        };
        check()?;
        if target.is_file() {
            crate::external_files::validate_lease(&account, &target)?.checked(&account)?;
            let after = crate::external_files::validate_lease(&account, &original)?;
            if after.fingerprint != fingerprint {
                return Err("FILE_CHANGED: Preview source changed".into());
            }
            after.checked(&account)?;
            check()?;
            return Ok(target.to_string_lossy().into_owned());
        }
        leases.0.disposable.store(true, Ordering::SeqCst);
        crate::heic::decode(&original, &target, &tools, (4096, 4096), check)?;
        let after = crate::external_files::validate_lease(&account, &original)?;
        if after.fingerprint != fingerprint {
            return Err("FILE_CHANGED: Preview source changed".into());
        }
        after.checked(&account)?;
        check()?;
        crate::external_files::register(&account, &target)?;
        let store = Store::open(&account.root, account.owner)?;
        store.transaction(|| {
            check()?;
            store.put_record(
                "heic-rendition-v1",
                &heic_association_key(&key, &original),
                &HeicRendition {
                    source: original.clone(),
                    fingerprint,
                    rendition: target.clone(),
                },
            )?;
            check()
        })?;
        {
            let _mutation = cache_state();
            let inherit_pin = kept(&original);
            #[cfg(feature = "native-e2e")]
            wait_heic_pin_gate()?;
            if inherit_pin {
                // Replace a marker entry rather than following a planted link.
                let marker = target.with_extension("pin");
                if let Err(error) = std::fs::remove_file(&marker) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        return Err(error.to_string());
                    }
                }
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                use std::io::Write;
                let mut file = options.open(&marker).map_err(|e| e.to_string())?;
                file.write_all(b"pinned").map_err(|e| e.to_string())?;
            }
        }
        check()?;
        leases.0.disposable.store(false, Ordering::SeqCst);
        Ok(target.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(desktop)]
pub(crate) fn track_decoder_partial(path: &Path, destination: &Path) -> Option<ActivePath> {
    let token = cache_state().paths.get(destination).cloned()?;
    Some(ActivePath::new(path.to_path_buf(), token, true))
}
