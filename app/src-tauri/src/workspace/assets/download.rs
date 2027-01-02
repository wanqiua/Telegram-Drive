//! Exact-length downloads share bandwidth, account and private publication boundaries.
use super::coordination::{ActivePath, Request, READERS};
use crate::{
    bandwidth::{BandwidthManager, BandwidthReservation},
    vpn_optimizer::NetworkConfig,
    workspace::{cache_core::state as cache_state, store::WorkspaceFile, AccountGuard},
};
use grammers_client::{
    types::{Downloadable, Media},
    Client,
};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use tauri::Manager;
use tokio::{io::AsyncWriteExt, sync::Semaphore};

pub struct DownloadSource<'a> {
    pub app: &'a tauri::AppHandle,
    pub account: &'a AccountGuard,
    pub client: &'a Client,
}

pub(super) struct ConfiguredDownloadSource<'a> {
    pub(super) account: &'a AccountGuard,
    pub(super) client: &'a Client,
    pub(super) bandwidth: Arc<BandwidthManager>,
    pub(super) config: Arc<NetworkConfig>,
}
/// Private temporary file, bounded streaming and exact-length publication.
impl<'a> From<DownloadSource<'a>> for ConfiguredDownloadSource<'a> {
    fn from(source: DownloadSource<'a>) -> Self {
        Self {
            account: source.account,
            client: source.client,
            bandwidth: source.app.state::<Arc<BandwidthManager>>().inner().clone(),
            config: source.app.state::<Arc<NetworkConfig>>().inner().clone(),
        }
    }
}

/// Record the wire bytes independently, before reading the completed staging file for verification.
pub(crate) async fn download_export(
    source: DownloadSource<'_>,
    media: &Media,
    expected: u64,
    target: &Path,
    output: std::fs::File,
    cancelled: impl Fn() -> bool,
) -> Result<String, String> {
    let mut digest = Sha256::new();
    download_inner(
        source.into(),
        media,
        expected,
        DownloadTarget::Stage(target, output),
        cancelled,
        |_, chunk| digest.update(chunk),
        None,
    )
    .await?;
    Ok(format!("{:x}", digest.finalize()))
}

/// Used by both disposable previews and durable offline-pack downloads.
pub async fn download<D: Downloadable>(
    source: DownloadSource<'_>,
    media: &D,
    expected: u64,
    target: &Path,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(u64),
) -> Result<(), String> {
    download_inner(
        source.into(),
        media,
        expected,
        DownloadTarget::Publish(target),
        cancelled,
        |bytes, _| progress(bytes),
        None,
    )
    .await
}

fn telegram_chunk_size(configured: usize) -> u32 {
    let clamped = configured.clamp(4096, 512 * 1024);
    let mut size = 512 * 1024;
    while size > clamped && size > 4096 {
        size /= 2;
    }
    size as u32
}

/// Offline packs can retain chunks from a Telegram document or photo with a stable media ID.
pub async fn download_pack(
    source: DownloadSource<'_>,
    file: &WorkspaceFile,
    media: &Media,
    target: &Path,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(u64),
) -> Result<(), String> {
    let media_key = match media {
        Media::Document(doc) => format!("document:{}", doc.id()),
        Media::Photo(photo) => format!("photo:{}", photo.id()),
        _ => return download(source, media, file.file.size, target, cancelled, progress).await,
    };
    let _permit = READERS
        .get_or_init(|| Semaphore::new(3))
        .acquire()
        .await
        .map_err(|_| "Download service stopped")?;
    let config = source.app.state::<Arc<NetworkConfig>>().inner().clone();
    let bandwidth = source.app.state::<Arc<BandwidthManager>>().inner().clone();
    let chunk = telegram_chunk_size(config.chunk_size_bytes());
    let current = || {
        if cancelled() {
            return Err("CANCELLED".into());
        }
        source.account.validate()
    };
    let version = crate::workspace::pack_resume::Source {
        owner: source.account.owner,
        folder: file.file.folder_id,
        message: file.file.id,
        media: media_key,
        bytes: file.file.size,
        chunk,
    };
    let mut output =
        crate::workspace::pack_resume::Download::begin(target, version, &current).await?;
    let parent = target.parent().ok_or("Invalid pack destination")?;
    crate::workspace::device_cache::ensure_free_space(parent, file.file.size - output.offset)
        .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
    let mut reservation = BandwidthReservation::download(bandwidth, file.file.size)?;
    let skip =
        i32::try_from(output.offset / u64::from(chunk)).map_err(|_| "Invalid download offset")?;
    let mut stream = source
        .client
        .iter_download(media)
        .chunk_size(chunk as i32)
        .skip_chunks(skip);
    progress(output.offset);
    while output.offset < file.file.size {
        current()?;
        let bytes = stream
            .next()
            .await
            .map_err(|_| "NETWORK_UNAVAILABLE: Download interrupted")?
            .ok_or("FILE_CHANGED: Incomplete download")?;
        if bytes.is_empty() {
            return Err("FILE_CHANGED: Empty download chunk".into());
        }
        crate::workspace::device_cache::ensure_free_space(parent, bytes.len() as u64)
            .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
        config
            .pacer
            .wait(
                &config,
                crate::traffic::Direction::Download,
                bytes.len(),
                &current,
            )
            .await?;
        current()?;
        output.append(&bytes).await?;
        progress(output.offset);
    }
    current()?;
    output.finish(target, source.account).await?;
    reservation.commit();
    Ok(())
}

pub(super) enum DownloadTarget<'a> {
    Publish(&'a Path),
    Stage(&'a Path, std::fs::File),
}

pub(super) async fn download_inner<D: Downloadable>(
    source: ConfiguredDownloadSource<'_>,
    media: &D,
    expected: u64,
    destination: DownloadTarget<'_>,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(u64, &[u8]),
    request: Option<&Request>,
) -> Result<(), String> {
    let ConfiguredDownloadSource {
        bandwidth,
        config,
        account,
        client,
    } = source;
    let _permit = READERS
        .get_or_init(|| Semaphore::new(3))
        .acquire()
        .await
        .map_err(|_| "Download service stopped")?;
    if cancelled() {
        return Err("CANCELLED".into());
    }
    account.validate()?;
    let (target, staged) = match destination {
        DownloadTarget::Publish(target) => (target, None),
        DownloadTarget::Stage(target, file) => (target, Some(file)),
    };
    let parent = target.parent().ok_or("Invalid media destination")?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| e.to_string())?;
    let temporary = staged
        .is_none()
        .then(|| target.with_extension(format!("{}.part", uuid::Uuid::new_v4())));
    let _temporary = temporary.as_ref().map(|path| {
        ActivePath::new(
            path.clone(),
            request
                .map(|request| request.token.clone())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            true,
        )
    });
    crate::workspace::device_cache::ensure_free_space(parent, expected)
        .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
    let mut reservation = BandwidthReservation::download(bandwidth, expected)?;
    let result = async {
        let mut output = match (staged, &temporary) {
            (Some(file), None) => tokio::fs::File::from_std(file),
            (None, Some(path)) => {
                let mut options = tokio::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o600);
                options
                    .open(path)
                    .await
                    .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?
            }
            _ => return Err("Invalid download state".into()),
        };
        let chunk_size = telegram_chunk_size(config.chunk_size_bytes()) as i32;
        let mut stream = client.iter_download(media).chunk_size(chunk_size);
        let mut count = 0u64;
        while let Some(chunk) = stream
            .next()
            .await
            .map_err(|_| "NETWORK_UNAVAILABLE: Download interrupted; retry to continue")?
        {
            if cancelled() {
                return Err("CANCELLED: Download paused".into());
            }
            account.validate()?;
            count = count
                .checked_add(chunk.len() as u64)
                .ok_or("FILE_CHANGED: Download exceeded expected size")?;
            verify_length(count, expected, false)?;
            crate::workspace::device_cache::ensure_free_space(parent, chunk.len() as u64)
                .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
            config
                .pacer
                .wait(
                    &config,
                    crate::traffic::Direction::Download,
                    chunk.len(),
                    || {
                        if cancelled() {
                            return Err("CANCELLED: Download paused".into());
                        }
                        account.validate()
                    },
                )
                .await?;
            output
                .write_all(&chunk)
                .await
                .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
            progress(count, &chunk);
        }
        verify_length(count, expected, true)?;
        output
            .sync_all()
            .await
            .map_err(|e| format!("STORAGE_UNAVAILABLE: {e}"))?;
        drop(output);
        if cancelled() {
            return Err("CANCELLED: Download paused".into());
        }
        account.validate()?;
        if let Some(path) = &temporary {
            tokio::fs::rename(path, target)
                .await
                .map_err(|e| e.to_string())?;
        }
        reservation.commit();
        Ok(())
    }
    .await;
    if let (Err(_), Some(path)) = (&result, &temporary) {
        let _ = tokio::fs::remove_file(path).await;
    }
    result
}

pub fn verify_length(actual: u64, expected: u64, complete: bool) -> Result<(), String> {
    if actual > expected || (complete && actual != expected) {
        Err("INCOMPLETE_DOWNLOAD: File length could not be verified".into())
    } else {
        Ok(())
    }
}

pub fn tree_size(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

pub fn prune_directory(root: &Path, limit: u64, preserve: Option<&Path>) -> Result<u64, String> {
    cache_state().prune(root, limit, 0, preserve)
}
