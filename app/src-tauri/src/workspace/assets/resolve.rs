//! Stable command and legacy lookup paths preserve owner and protection validation.
#[cfg(desktop)]
use super::heic::display_rendition_at;
#[cfg(feature = "native-e2e")]
use super::native_fixture::{FixtureThumbnailSource, THUMBNAIL_FIXTURES};
use super::{
    admission::asset_at,
    asset_at_inner,
    identity::{remote_media, stored_file},
    source::{chosen_thumbnail, AssetSource, TelegramAssetSource},
    thumbnail::video_format,
};
use crate::{
    bandwidth::BandwidthManager,
    commands::{
        utils::{media_size, resolve_peer},
        TelegramState,
    },
    vpn_optimizer::NetworkConfig,
    workspace::{store::WorkspaceFile, AccountGuard},
};
use grammers_client::{types::Media, Client};
#[cfg(feature = "native-e2e")]
use std::collections::HashMap;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tauri::Manager;

#[tauri::command]
pub async fn cmd_workspace_asset(
    app: tauri::AppHandle,
    owner_id: String,
    key: String,
    thumbnail: bool,
    request_id: Option<String>,
    display: Option<bool>,
) -> Result<String, String> {
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let cache = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    #[cfg(feature = "native-e2e")]
    let (root, cache) = match crate::workspace::operation_account()? {
        Some(account) => (account.root.clone(), account.root.join("asset-cache")),
        None => (root, cache),
    };
    let account = AccountGuard::open(&root, Some(&owner_id))?;
    let scope = account.clone();
    let lookup_key = key.clone();
    let display_scope = (
        cache.clone(),
        account.clone(),
        key.clone(),
        request_id.clone(),
    );
    #[cfg(desktop)]
    let tools = crate::heic::Tools::platform(app.path().resource_dir().ok().as_deref());
    let original = asset_at(
        cache,
        account,
        key,
        thumbnail,
        request_id,
        move || async move {
            #[cfg(feature = "native-e2e")]
            {
                let fixture = THUMBNAIL_FIXTURES
                    .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&(scope.root.clone(), scope.owner, lookup_key.clone()))
                    .cloned();
                if let Some((file, source)) = fixture {
                    return Ok((
                        file,
                        Some(Box::new(FixtureThumbnailSource(source)) as Box<dyn AssetSource>),
                    ));
                }
            }
            match lookup_file_at(&scope, &lookup_key).await? {
                AssetLookup::Indexed(file) => {
                    resolve_asset(app, scope, *file, thumbnail, None).await
                }
                AssetLookup::Unindexed(folder, message) => {
                    resolve_unindexed(app, scope, folder, message, thumbnail).await
                }
            }
        },
    )
    .await?;
    #[cfg(desktop)]
    if display == Some(true) && !thumbnail && crate::heic::is_name(&original) {
        return display_rendition_at(
            display_scope.0,
            display_scope.1,
            display_scope.2,
            original.into(),
            tools,
            display_scope.3,
        )
        .await;
    }
    #[cfg(not(desktop))]
    let _ = (display, display_scope);
    Ok(original)
}
pub(crate) enum AssetLookup {
    Indexed(Box<WorkspaceFile>),
    Unindexed(Option<i64>, i32),
}
pub(crate) async fn lookup_file_at(
    account: &AccountGuard,
    key: &str,
) -> Result<AssetLookup, String> {
    account.validate()?;
    match indexed_file_at(account, key).await {
        Ok(file) => Ok(AssetLookup::Indexed(Box::new(file))),
        Err(error) if error.starts_with("FILE_NOT_INDEXED") => {
            let (folder, message) = key.split_once(':').ok_or("INVALID_FILE_KEY")?;
            let folder = if folder == "saved" {
                None
            } else {
                Some(
                    folder
                        .parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or("INVALID_FILE_KEY")?,
                )
            };
            let message = message
                .parse::<i32>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or("INVALID_FILE_KEY")?;
            if crate::workspace::store::file_key(folder, i64::from(message)) != key {
                return Err("INVALID_FILE_KEY".into());
            }
            account.validate()?;
            Ok(AssetLookup::Unindexed(folder, message))
        }
        Err(error) => Err(error),
    }
}
async fn indexed_file_at(account: &AccountGuard, key: &str) -> Result<WorkspaceFile, String> {
    let account = account.clone();
    let key = key.to_string();
    tokio::task::spawn_blocking(move || stored_file(&account, &key))
        .await
        .map_err(|e| e.to_string())?
}
async fn resolve_asset(
    app: tauri::AppHandle,
    account: AccountGuard,
    file: WorkspaceFile,
    thumbnail: bool,
    resolved: Option<(Client, Media)>,
) -> Result<(WorkspaceFile, Option<Box<dyn AssetSource>>), String> {
    if file.file.reserved_multipart() {
        return Err(crate::multipart::presentation::UNAVAILABLE.into());
    }
    if file.file.encryption_state != "plain" {
        return Err("ENCRYPTED_PREVIEW_UNAVAILABLE".into());
    }
    let remote = match resolved {
        Some(value) => Ok(value),
        None => tokio::time::timeout(Duration::from_secs(60), remote_media(&app, &account, &file))
            .await
            .map_err(|_| "NETWORK_UNAVAILABLE: Preview lookup timed out".to_string())
            .and_then(|value| value),
    };
    let source = match remote {
        Ok((client, media)) => Some(
            TelegramAssetSource::new(app.clone(), account.clone(), client, media, thumbnail)
                .await?,
        ),
        Err(error) if error.starts_with("NETWORK_UNAVAILABLE") => None,
        Err(error) => return Err(error),
    };
    Ok((
        file,
        source.map(|source| Box::new(source) as Box<dyn AssetSource>),
    ))
}
/// Compatibility entry point also accepts messages which have not been indexed.
/// It uses current Telegram media without adding that message to the inventory.
pub(crate) async fn legacy_asset(
    app: tauri::AppHandle,
    folder: Option<i64>,
    message: i32,
    thumbnail: bool,
) -> Result<String, String> {
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let account = AccountGuard::open(&root, None)?;
    let key = crate::workspace::store::file_key(folder, i64::from(message));
    let cache = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let lookup_key = key.clone();
    let scope = account.clone();
    legacy_asset_at(cache, account, key, thumbnail, move || async move {
        let account = scope;
        let key = lookup_key;
        match lookup_file_at(&account, &key).await? {
            AssetLookup::Indexed(file) => resolve_asset(app, account, *file, thumbnail, None).await,
            AssetLookup::Unindexed(folder, message) => {
                resolve_unindexed(app, account, folder, message, thumbnail).await
            }
        }
    })
    .await
}
/// Shared command path, with the Telegram lookup supplied by the caller.
pub(crate) async fn legacy_asset_at<F, Fut>(
    cache: PathBuf,
    account: AccountGuard,
    key: String,
    thumbnail: bool,
    resolve: F,
) -> Result<String, String>
where
    F: FnOnce() -> Fut,
    Fut:
        std::future::Future<Output = Result<(WorkspaceFile, Option<Box<dyn AssetSource>>), String>>,
{
    asset_at_inner(cache, account, key, thumbnail, None, true, resolve).await
}

async fn resolve_unindexed(
    app: tauri::AppHandle,
    account: AccountGuard,
    folder: Option<i64>,
    message: i32,
    thumbnail: bool,
) -> Result<(WorkspaceFile, Option<Box<dyn AssetSource>>), String> {
    let key = crate::workspace::store::file_key(folder, i64::from(message));
    let state = app.state::<TelegramState>();
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("NETWORK_UNAVAILABLE: Reconnect to Telegram")?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, folder, &state.peer_cache).await?;
    let message = crate::commands::fs::mutation_messages(&client, &peer, &[message])
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .flatten()
        .next()
        .ok_or("FILE_NOT_FOUND")?;
    let media = message.media().ok_or("FILE_NOT_FOUND")?;
    crate::crypto::policy::ensure_plaintext_media(
        &account,
        &client,
        folder,
        message.id(),
        &media,
        message.text(),
        crate::crypto::policy::PlaintextUse::Preview,
    )
    .await?;
    let (name, mime) = match &media {
        Media::Document(d) => (d.name().to_string(), d.mime_type().map(str::to_string)),
        Media::Photo(_) => ("Photo.jpg".into(), Some("image/jpeg".into())),
        _ => return Err("THUMBNAIL_UNAVAILABLE".into()),
    };
    let extension = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().into_owned());
    let file = WorkspaceFile {
        key,
        folder_name: String::new(),
        tags: Vec::new(),
        collection_ids: Vec::new(),
        file: crate::models::FileMetadata {
            is_multipart: false,
            part_count: None,
            split_media: None,
            document_id: None,
            id: i64::from(message.id()),
            folder_id: folder,
            name,
            size: media_size(&media),
            mime_type: mime,
            file_ext: extension,
            created_at: message.date().to_rfc3339(),
            icon_type: "file".into(),
            encryption_state: "plain".into(),
            is_favorite: false,
            is_pinned: false,
        },
    };
    resolve_asset(app, account, file, thumbnail, Some((client, media))).await
}
pub(crate) async fn remote_thumbnail_at(
    cache: PathBuf,
    account: AccountGuard,
    state: Arc<TelegramState>,
    transport: (Arc<BandwidthManager>, Arc<NetworkConfig>),
    folder: Option<i64>,
    message: i32,
) -> Result<String, String> {
    let (bandwidth, network) = transport;
    let key = crate::workspace::store::file_key(folder, i64::from(message));
    #[cfg(feature = "native-e2e")]
    {
        let fixture = THUMBNAIL_FIXTURES
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(account.root.clone(), account.owner, key.clone()))
            .cloned();
        if let Some((file, source)) = fixture {
            return asset_at(cache, account, key, true, None, move || async move {
                Ok((
                    file,
                    Some(Box::new(FixtureThumbnailSource(source)) as Box<dyn AssetSource>),
                ))
            })
            .await;
        }
    }
    let scope = account.clone();
    let lookup_key = key.clone();
    asset_at(cache, account, key, true, None, move || async move {
        let client = state
            .client
            .lock()
            .await
            .clone()
            .ok_or("NETWORK_UNAVAILABLE")?;
        scope.validate_client(&client).await?;
        let peer = resolve_peer(&client, folder, &state.peer_cache).await?;
        let message = crate::commands::fs::mutation_messages(&client, &peer, &[message])
            .await
            .map_err(|e| format!("NETWORK_UNAVAILABLE: {e}"))?
            .into_iter()
            .flatten()
            .next()
            .ok_or("FILE_NOT_FOUND")?;
        let media = message.media().ok_or("FILE_NOT_FOUND")?;
        crate::crypto::policy::ensure_plaintext_media(
            &scope,
            &client,
            folder,
            message.id(),
            &media,
            message.text(),
            crate::crypto::policy::PlaintextUse::Preview,
        )
        .await?;
        let (name, mime) = match &media {
            Media::Document(d) => (d.name().to_string(), d.mime_type().map(str::to_string)),
            Media::Photo(_) => ("Photo.jpg".into(), Some("image/jpeg".into())),
            _ => return Err("THUMBNAIL_UNAVAILABLE".into()),
        };
        let extension = Path::new(&name)
            .extension()
            .map(|e| e.to_string_lossy().into_owned());
        let file = WorkspaceFile {
            key: lookup_key,
            folder_name: String::new(),
            tags: Vec::new(),
            collection_ids: Vec::new(),
            file: crate::models::FileMetadata {
                is_multipart: false,
                part_count: None,
                split_media: None,
                document_id: None,
                id: i64::from(message.id()),
                folder_id: folder,
                name,
                size: media_size(&media),
                mime_type: mime,
                file_ext: extension,
                created_at: message.date().to_rfc3339(),
                icon_type: "file".into(),
                encryption_state: "plain".into(),
                is_favorite: false,
                is_pinned: false,
            },
        };
        let needs_video =
            matches!(&media, Media::Document(d) if d.mime_type().and_then(video_format).is_some());
        let executable = if chosen_thumbnail(&media).is_none() && needs_video {
            crate::transcode::detect_path_ffmpeg().await
        } else {
            None
        };
        let source = TelegramAssetSource::configured(
            scope, client, media, true, bandwidth, network, executable,
        )?;
        Ok((file, Some(Box::new(source) as Box<dyn AssetSource>)))
    })
    .await
}
