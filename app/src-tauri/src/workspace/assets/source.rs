//! Telegram asset descriptions and controlled download trait without cache ownership.
use super::{
    coordination::Request,
    download::{download_inner, ConfiguredDownloadSource, DownloadTarget},
    identity::file_name,
    thumbnail::{video_format, ThumbnailInput},
    THUMB_SOURCE_LIMIT,
};
use crate::{
    bandwidth::BandwidthManager,
    commands::utils::media_size,
    vpn_optimizer::NetworkConfig,
    workspace::{store::WorkspaceFile, AccountGuard},
};
use grammers_client::{types::Media, Client};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::Manager;

#[derive(Clone)]
pub(crate) struct AssetInfo {
    pub owner: i64,
    pub identity: String,
    pub size: u64,
    pub thumbnail_size: Option<u64>,
    pub fallback: Option<ThumbnailInput>,
}
pub(crate) trait AssetSource: Send + Sync {
    fn info(&self) -> &AssetInfo;
    fn download<'a>(
        &'a self,
        target: &'a Path,
        thumbnail: bool,
        request: &'a Request,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> futures::future::BoxFuture<'a, Result<(), String>>;
}
pub(super) struct TelegramAssetSource {
    bandwidth: Arc<BandwidthManager>,
    network: Arc<NetworkConfig>,
    account: AccountGuard,
    client: Client,
    media: Media,
    info: AssetInfo,
}
pub(super) fn chosen_thumbnail(
    media: &Media,
) -> Option<grammers_client::types::photo_sizes::PhotoSize> {
    let thumbs = match media {
        Media::Photo(p) => p.thumbs(),
        Media::Document(d) => d.thumbs(),
        _ => Vec::new(),
    };
    thumbs
        .into_iter()
        .filter(|t| t.size() > 0 && t.size() as u64 <= THUMB_SOURCE_LIMIT)
        .min_by_key(|t| t.size().abs_diff(60_000))
}
impl TelegramAssetSource {
    pub(super) async fn new(
        app: tauri::AppHandle,
        account: AccountGuard,
        client: Client,
        media: Media,
        thumbnail: bool,
    ) -> Result<Self, String> {
        let needs_video =
            matches!(&media, Media::Document(d) if d.mime_type().and_then(video_format).is_some());
        let executable = if thumbnail && chosen_thumbnail(&media).is_none() && needs_video {
            crate::transcode::detect_ffmpeg(&app).await
        } else {
            None
        };
        let source = Self::configured(
            account,
            client,
            media,
            thumbnail,
            app.state::<Arc<BandwidthManager>>().inner().clone(),
            app.state::<Arc<NetworkConfig>>().inner().clone(),
            executable,
        )?;
        #[cfg(desktop)]
        let mut source = source;
        #[cfg(desktop)]
        if matches!(source.info.fallback, Some(ThumbnailInput::Heic(_))) {
            source.info.fallback = Some(ThumbnailInput::Heic(crate::heic::Tools::platform(
                app.path().resource_dir().ok().as_deref(),
            )));
        }
        Ok(source)
    }
    pub(super) fn configured(
        account: AccountGuard,
        client: Client,
        media: Media,
        thumbnail: bool,
        bandwidth: Arc<BandwidthManager>,
        network: Arc<NetworkConfig>,
        executable: Option<PathBuf>,
    ) -> Result<Self, String> {
        let identity = match &media {
            Media::Document(d) => format!("document:{}", d.id()),
            Media::Photo(p) => format!("photo:{}", p.id()),
            _ => return Err("THUMBNAIL_UNAVAILABLE".into()),
        };
        let size = media_size(&media);
        let thumbnail_size = chosen_thumbnail(&media).map(|t| t.size() as u64);
        let mime = match &media {
            Media::Photo(_) => Some("image/jpeg"),
            Media::Document(d) => d.mime_type(),
            _ => None,
        };
        #[cfg(desktop)]
        let heic = crate::heic::is_mime(mime)
            || matches!(&media, Media::Document(d) if crate::heic::is_name(d.name()));
        #[cfg(not(desktop))]
        let heic = false;
        let fallback = if heic {
            #[cfg(desktop)]
            {
                Some(ThumbnailInput::Heic(crate::heic::Tools::platform(None)))
            }
            #[cfg(not(desktop))]
            {
                None
            }
        } else if mime.is_some_and(|m| m.starts_with("image/")) {
            Some(ThumbnailInput::Image)
        } else if thumbnail && thumbnail_size.is_none() && size <= THUMB_SOURCE_LIMIT {
            match mime.and_then(video_format) {
                Some(format) => executable.map(|executable| ThumbnailInput::Video {
                    executable,
                    format,
                    #[cfg(feature = "native-e2e")]
                    fixture: None,
                }),
                None => None,
            }
        } else {
            None
        };
        let info = AssetInfo {
            owner: account.owner,
            identity,
            size,
            thumbnail_size,
            fallback,
        };
        Ok(Self {
            bandwidth,
            network,
            account,
            client,
            media,
            info,
        })
    }
}
impl AssetSource for TelegramAssetSource {
    fn info(&self) -> &AssetInfo {
        &self.info
    }
    fn download<'a>(
        &'a self,
        target: &'a Path,
        thumbnail: bool,
        request: &'a Request,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> futures::future::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let source = ConfiguredDownloadSource {
                bandwidth: self.bandwidth.clone(),
                config: self.network.clone(),
                account: &self.account,
                client: &self.client,
            };
            if thumbnail {
                let thumb = chosen_thumbnail(&self.media).ok_or("THUMBNAIL_UNAVAILABLE")?;
                download_inner(
                    source,
                    &thumb,
                    thumb.size() as u64,
                    DownloadTarget::Publish(target),
                    || cancelled(),
                    |_, _| {},
                    Some(request),
                )
                .await
            } else {
                download_inner(
                    source,
                    &self.media,
                    self.info.size,
                    DownloadTarget::Publish(target),
                    || cancelled(),
                    |_, _| {},
                    Some(request),
                )
                .await
            }
        })
    }
}
pub(crate) fn disposable_name(file: &WorkspaceFile, identity: &str, thumbnail: bool) -> String {
    let mut disposable = file.clone();
    disposable.key = format!("raster-v2:{}:{identity}:{thumbnail}", file.key);
    if thumbnail {
        format!("{:x}.jpg", Sha256::digest(disposable.key.as_bytes()))
    } else {
        file_name(&disposable)
    }
}
