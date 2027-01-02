//! Controlled Telegram sources drive real asset/cache/decoder process lifecycles.
use super::*;

#[derive(Clone)]
struct FileAssetSource {
    info: crate::workspace::assets::AssetInfo,
    body: PathBuf,
    thumbnail: Option<PathBuf>,
    downloads: Arc<AtomicU64>,
    fail: bool,
    delay: u64,
}

impl crate::workspace::assets::AssetSource for FileAssetSource {
    fn info(&self) -> &crate::workspace::assets::AssetInfo {
        &self.info
    }
    fn download<'a>(
        &'a self,
        target: &'a Path,
        thumbnail: bool,
        _request: &'a crate::workspace::assets::Request,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> futures::future::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            self.downloads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let input = if thumbnail {
                self.thumbnail.as_ref().ok_or("Missing fixture thumbnail")?
            } else {
                &self.body
            };
            let mut input = tokio::fs::File::open(input).await.map_err(error)?;
            let mut options = tokio::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                options.mode(0o600);
            }
            let mut output = options.open(target).await.map_err(error)?;
            let mut bytes = vec![0; 64 * 1024];
            loop {
                if cancelled() {
                    return Err("CANCELLED".into());
                }
                let count = input.read(&mut bytes).await.map_err(error)?;
                if count == 0 {
                    break;
                }
                output.write_all(&bytes[..count]).await.map_err(error)?;
                tokio::time::sleep(std::time::Duration::from_millis(self.delay)).await;
            }
            output.sync_all().await.map_err(error)?;
            if self.fail {
                return Err("NETWORK_UNAVAILABLE: Fixture transport failed at completion".into());
            }
            Ok(())
        })
    }
}

fn fixture_asset(
    root: &Path,
    account: &AccountGuard,
    request: &Value,
    downloads: Arc<AtomicU64>,
) -> Result<
    (
        crate::workspace::store::WorkspaceFile,
        Option<Box<dyn crate::workspace::assets::AssetSource>>,
    ),
    String,
> {
    use sha2::{Digest, Sha256};
    let body = child(root, text(request, "source")?)?;
    let bytes = std::fs::read(&body).map_err(error)?;
    let thumbnail = request["thumbnailSource"]
        .as_str()
        .map(|path| child(root, path))
        .transpose()?;
    let thumbnail_size = thumbnail
        .as_ref()
        .map(|path| {
            std::fs::metadata(path)
                .map(|meta| meta.len())
                .map_err(error)
        })
        .transpose()?;
    let fallback = if request["mime"] == "image/heic" || request["mime"] == "image/heif" {
        Some(crate::workspace::assets::ThumbnailInput::Heic(
            heic_fixture_tools(root, request)?,
        ))
    } else if request["video"].as_bool().unwrap_or(false) {
        Some(crate::workspace::assets::ThumbnailInput::Video {
            executable: child(root, text(request, "ffmpeg")?)?,
            format: "mov",
            fixture: request["fixtureVideoClock"]
                .as_bool()
                .unwrap_or(false)
                .then(|| crate::workspace::assets::VideoFixtureClock {
                    ready: root.join(format!("video-{}.ready", uuid::Uuid::new_v4())),
                    delay_ms: request["fixtureVideoReadyDelayMs"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(30_000),
                }),
        })
    } else {
        Some(crate::workspace::assets::ThumbnailInput::Image)
    };
    let size = bytes.len() as u64;
    let info = crate::workspace::assets::AssetInfo {
        owner: request["sourceOwner"].as_i64().unwrap_or(account.owner),
        identity: request["sourceIdentity"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("file:{:x}", Sha256::digest(&bytes))),
        size,
        thumbnail_size,
        fallback,
    };
    let id = request["id"].as_i64().unwrap_or(1);
    let folder = request["folder"].as_i64();
    let file = crate::workspace::store::WorkspaceFile {
        key: crate::workspace::store::file_key(folder, id),
        folder_name: "Fixture folder".into(),
        tags: Vec::new(),
        collection_ids: Vec::new(),
        file: crate::models::FileMetadata {
            is_multipart: false,
            part_count: None,
            split_media: None,
            document_id: None,
            id,
            folder_id: folder,
            name: request["filename"]
                .as_str()
                .unwrap_or("Unindexed fixture file.png")
                .into(),
            size,
            mime_type: Some(request["mime"].as_str().unwrap_or("image/png").into()),
            file_ext: Some(request["extension"].as_str().unwrap_or("png").into()),
            created_at: "2026-10-01T00:00:00Z".into(),
            icon_type: "file".into(),
            encryption_state: request["protection"].as_str().unwrap_or("plain").into(),
            is_favorite: false,
            is_pinned: false,
        },
    };
    let source = FileAssetSource {
        info,
        body,
        thumbnail,
        downloads,
        fail: request["fail"].as_bool().unwrap_or(false),
        delay: request["delayMs"].as_u64().unwrap_or(0),
    };
    Ok((
        file,
        if request["noSource"] == true {
            None
        } else {
            Some(Box::new(source))
        },
    ))
}

impl Driver {
    pub(super) async fn dispatch_assets(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "heic_pin_gate" => {
                crate::workspace::assets::test_heic_pin_gate(
                    self.root.join("heic-pin.checked"),
                    self.root.join("heic-pin.release"),
                );
                Ok(json!(true))
            }
            "heic_pin_start" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let root = self.root.clone();
                let key = crate::workspace::store::file_key(None, 1);
                self.vault_tasks.insert(
                    "heic-pin".into(),
                    tokio::spawn(async move {
                        let result = crate::workspace::assets::set_pinned_at(
                            root.join("asset-cache"),
                            account,
                            key,
                            false,
                        )
                        .await?;
                        std::fs::write(root.join("heic-pin.done"), b"done").map_err(error)?;
                        Ok(json!(result))
                    }),
                );
                Ok(json!(true))
            }
            "heic_expected_pixels" => {
                let rendered =
                    image::open(produced_fixture_path(&self.root, text(&request, "path")?)?)
                        .map_err(error)?
                        .to_rgb8();
                let reference = image::open(produced_fixture_path(
                    &self.root,
                    text(&request, "reference")?,
                )?)
                .map_err(error)?;
                let expected = match request["transform"].as_str() {
                    Some("rotation") => reference.rotate270(),
                    Some("mirror") => reference.flipv(),
                    _ => reference,
                }
                .to_rgb8();
                if rendered.dimensions() != expected.dimensions() {
                    return Err("Orientation dimensions differ".into());
                }
                let total: u64 = rendered
                    .as_raw()
                    .iter()
                    .zip(expected.as_raw())
                    .map(|(a, b)| u64::from(a.abs_diff(*b)))
                    .sum();
                Ok(
                    json!({"dimensions":rendered.dimensions(), "meanAbsoluteChannelError":total as f64 / rendered.as_raw().len() as f64}),
                )
            }
            "asset_display_local" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let key = crate::workspace::store::file_key(
                    request["folder"].as_i64(),
                    request["id"].as_i64().unwrap_or(1),
                );
                Ok(json!(
                    crate::workspace::assets::display_rendition_at(
                        self.root.join("asset-cache"),
                        account,
                        key,
                        produced_fixture_path(&self.root, text(&request, "path")?)?,
                        heic_fixture_tools(&self.root, &request)?,
                        None
                    )
                    .await?
                ))
            }
            "heic_status" => Ok(
                json!({"decodes":crate::heic::reports(), "processes":crate::process_budget::observations(),"decoderEntered":self.root.join("heic-pid").is_file()}),
            ),
            "asset_read" | "asset_display_read" | "asset_start" | "workspace_asset_read" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let cache = self.root.join("asset-cache");
                let root = self.root.clone();
                let downloads = self.asset_downloads.clone();
                let key = crate::workspace::store::file_key(
                    request["folder"].as_i64(),
                    request["id"].as_i64().unwrap_or(1),
                );
                let thumbnail = request["thumbnail"].as_bool().unwrap_or(false);
                let request_id = request["requestId"].as_str().map(str::to_string);
                if request["command"] == "asset_start" {
                    if self.asset_task.is_some() {
                        return Err("Asset already running".into());
                    }
                    let (started, wait) = tokio::sync::oneshot::channel();
                    let scope = account.clone();
                    let display = request["display"].as_bool().unwrap_or(false);
                    let display_tools = if display {
                        heic_fixture_tools(&root, &request)?
                    } else {
                        crate::heic::Tools::default()
                    };
                    let display_scope = (
                        cache.clone(),
                        account.clone(),
                        key.clone(),
                        request_id.clone(),
                    );
                    self.asset_task = Some(tokio::spawn(async move {
                        let original = crate::workspace::assets::asset_at(
                            cache,
                            account,
                            key,
                            thumbnail,
                            request_id,
                            move || async move {
                                let _ = started.send(());
                                tokio::time::sleep(std::time::Duration::from_millis(
                                    request["lookupDelayMs"].as_u64().unwrap_or(0),
                                ))
                                .await;
                                fixture_asset(&root, &scope, &request, downloads)
                            },
                        )
                        .await?;
                        if display {
                            crate::workspace::assets::display_rendition_at(
                                display_scope.0,
                                display_scope.1,
                                display_scope.2,
                                original.into(),
                                display_tools,
                                display_scope.3,
                            )
                            .await
                        } else {
                            Ok(original)
                        }
                    }));
                    wait.await.map_err(error)?;
                    Ok(json!(true))
                } else {
                    let scope = account.clone();
                    let display = request["command"] == "asset_display_read";
                    let display_scope = (cache.clone(), account.clone(), key.clone());
                    let display_tools = if display {
                        heic_fixture_tools(&root, &request)?
                    } else {
                        crate::heic::Tools::default()
                    };
                    let path = crate::workspace::assets::asset_at(
                        cache,
                        account,
                        key,
                        thumbnail,
                        request_id,
                        move || async move {
                            let lookup = if request["command"] == "workspace_asset_read" {
                                Some(
                                    crate::workspace::assets::lookup_file_at(
                                        &scope,
                                        &crate::workspace::store::file_key(
                                            request["folder"].as_i64(),
                                            request["id"].as_i64().unwrap_or(1),
                                        ),
                                    )
                                    .await?,
                                )
                            } else {
                                None
                            };
                            let (file, source) = fixture_asset(&root, &scope, &request, downloads)?;
                            match lookup {
                                Some(crate::workspace::assets::AssetLookup::Indexed(file)) => {
                                    if file.file.encryption_state != "plain" {
                                        return Err("ENCRYPTED_PREVIEW_UNAVAILABLE".into());
                                    }
                                    Ok((*file, source))
                                }
                                _ => Ok((file, source)),
                            }
                        },
                    )
                    .await?;
                    let path = if display {
                        crate::workspace::assets::display_rendition_at(
                            display_scope.0,
                            display_scope.1,
                            display_scope.2,
                            path.into(),
                            display_tools,
                            None,
                        )
                        .await?
                    } else {
                        path
                    };
                    Ok(
                        json!({"path":path,"downloads":self.asset_downloads.load(std::sync::atomic::Ordering::SeqCst)}),
                    )
                }
            }
            "native_preview_prepare" => {
                crate::workspace::device_cache::set_limit_bytes(
                    request["limit"].as_u64().ok_or("Missing limit")?,
                );
                match crate::workspace::device_cache::prepare(
                    &self.root,
                    &self.root.join("asset-cache"),
                    101,
                    text(&request, "filename")?,
                    request["size"].as_u64().ok_or("Missing size")?,
                )? {
                    crate::workspace::device_cache::Prepared::Cached(path) => {
                        Ok(json!({"cached":path}))
                    }
                    crate::workspace::device_cache::Prepared::Download(lease) => {
                        let path = lease.partial.clone();
                        self.native_preview = Some(lease);
                        Ok(json!({"partial":path}))
                    }
                }
            }
            "native_preview_finish" => {
                let lease = self.native_preview.take().ok_or("No native preview")?;
                Ok(json!(lease.finish()?))
            }
            "native_preview_clear" => Ok(json!(crate::workspace::device_cache::clear(
                &self.root,
                &self.root.join("asset-cache")
            )?)),
            "asset_pin" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                Ok(json!(
                    crate::workspace::assets::set_pinned_at(
                        self.root.join("asset-cache"),
                        account,
                        crate::workspace::store::file_key(
                            request["folder"].as_i64(),
                            request["id"].as_i64().unwrap_or(1)
                        ),
                        request["pinned"].as_bool().unwrap_or(true)
                    )
                    .await?
                ))
            }
            "asset_cached" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                Ok(json!(crate::workspace::assets::cached_preview_at(
                    &self.root.join("asset-cache"),
                    &account,
                    &crate::workspace::store::file_key(
                        request["folder"].as_i64(),
                        request["id"].as_i64().unwrap_or(1)
                    )
                )?))
            }
            "asset_delete" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                crate::workspace::assets::delete_cached_at(
                    self.root.join("asset-cache"),
                    account,
                    crate::workspace::store::file_key(
                        request["folder"].as_i64(),
                        request["id"].as_i64().unwrap_or(1),
                    ),
                    request["thumbnail"].as_bool().unwrap_or(false),
                )
                .await?;
                Ok(json!(true))
            }
            "api_thumbnail_seed" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let (file, source) =
                    fixture_asset(&self.root, &account, &request, self.asset_downloads.clone())?;
                crate::workspace::assets::seed_thumbnail_fixture(
                    &account,
                    file,
                    source.ok_or("No source")?,
                );
                Ok(json!(true))
            }
            "asset_clear_all" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let cache = self.root.join("asset-cache");
                crate::workspace::assets::clear_at(&self.root, &cache, account.owner, "previews")
                    .await?;
                crate::workspace::storage::clear_legacy_previews(&cache)?;
                crate::workspace::device_cache::clear(&self.root, &cache)?;
                account.validate()?;
                Ok(json!(true))
            }
            "asset_status" => {
                if request["cleanupRace"].as_bool().unwrap_or(false) {
                    return Ok(crate::workspace::assets::cleanup_race_report());
                }
                serde_json::to_value(
                    crate::commands::preview::preview_cache_status(
                        &self.root.join("asset-cache/previews"),
                    )
                    .await?,
                )
                .map_err(error)
            }
            "legacy_external_status" => {
                let account = AccountGuard::open(&self.root, None)?;
                let values = Store::open(&account.root, account.owner)?
                    .records::<Value>("external-cache-migration-v1")?;
                Ok(json!({"migrated": values.len()}))
            }
            "legacy_external_resolve_start" => {
                let account = AccountGuard::open(&self.root, None)?;
                let id = text(&request, "task")?.to_string();
                let cache = self.root.join("asset-cache");
                let started = self.root.join(format!("file-{id}.started"));
                crate::external_files::test_hold(
                    started.clone(),
                    self.root.join(format!("file-{id}.release")),
                );
                self.vault_tasks.insert(
                    id,
                    tokio::spawn(async move {
                        crate::workspace::assets::legacy_asset_at(
                            cache,
                            account,
                            "saved:1".into(),
                            false,
                            || async {
                                Err("NETWORK_UNAVAILABLE: Telegram fixture is offline".into())
                            },
                        )
                        .await
                        .map(|path| json!(path))
                    }),
                );
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while !started.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("Legacy hash did not start".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(json!(true))
            }
            "legacy_external_clear_start" => {
                let account = AccountGuard::open(&self.root, None)?;
                let id = text(&request, "task")?.to_string();
                let root = self.root.clone();
                let started = root.join("legacy-clear.started");
                let signal = started.clone();
                self.vault_tasks.insert(
                    id,
                    tokio::spawn(async move {
                        std::fs::write(signal, b"ready").map_err(error)?;
                        let cache = root.join("asset-cache");
                        crate::workspace::assets::clear_at(
                            &root,
                            &cache,
                            account.owner,
                            "previews",
                        )
                        .await?;
                        crate::workspace::storage::clear_legacy_previews(&cache)?;
                        std::fs::write(root.join("legacy-clear.done"), b"done").map_err(error)?;
                        Ok(json!(true))
                    }),
                );
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while !started.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("Legacy clear did not start".into());
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(json!(true))
            }
            "legacy_external_resolve" => {
                let account = AccountGuard::open(&self.root, None)?;
                let key =
                    crate::workspace::store::file_key(None, request["id"].as_i64().unwrap_or(1));
                crate::workspace::assets::legacy_asset_at(
                    self.root.join("asset-cache"),
                    account,
                    key,
                    request["thumbnail"].as_bool().unwrap_or(false),
                    || async { Err("NETWORK_UNAVAILABLE: Telegram fixture is offline".into()) },
                )
                .await
                .map(|path| json!(path))
            }
            "legacy_external_seed" => {
                use sha2::{Digest, Sha256};
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = child(&self.root, text(&request, "source")?)?;
                let size = std::fs::metadata(&source).map_err(error)?.len();
                let id = request["id"].as_i64().unwrap_or(1);
                let file = crate::workspace::store::WorkspaceFile {
                    key: crate::workspace::store::file_key(None, id),
                    folder_name: "Historical fixture".into(),
                    tags: Vec::new(),
                    collection_ids: Vec::new(),
                    file: crate::models::FileMetadata {
                        is_multipart: false,
                        part_count: None,
                        split_media: None,
                        document_id: None,
                        id,
                        folder_id: None,
                        name: request["filename"].as_str().unwrap_or("fixture.png").into(),
                        size,
                        mime_type: Some(request["mime"].as_str().unwrap_or("image/png").into()),
                        file_ext: Some(request["extension"].as_str().unwrap_or("png").into()),
                        created_at: "2026-10-01T00:00:00Z".into(),
                        icon_type: "file".into(),
                        encryption_state: request["protection"].as_str().unwrap_or("plain").into(),
                        is_favorite: false,
                        is_pinned: false,
                    },
                };
                let store = Store::open(&account.root, account.owner)?;
                store.remember_local_file(&file.file)?;
                store.put_record(
                    "opened",
                    &file.key,
                    &json!({"folder_id":null,"message_id":id,"last_opened_at":100,"open_count":1}),
                )?;
                if request["removeMetadata"] == true {
                    store.complete_scan(None, "missing-current-inventory")?;
                }
                if request["updateOnly"] == true {
                    return Ok(json!(true));
                }
                let category = request["category"].as_str().unwrap_or("previews");
                let pack_id = uuid::Uuid::new_v4().to_string();
                let directory = if category == "flat-preview" {
                    self.root.join("asset-cache/previews")
                } else if category == "flat-thumbnail" {
                    self.root.join("thumbnails")
                } else if category == "offline" {
                    let pack = json!({"id": pack_id, "ownerId": account.owner.to_string(), "status":"ready",
                        "files":[{"file":file,"status":"ready","downloadedBytes":size}], "expiresAt":null});
                    store.put_record("offline-pack", &pack_id, &pack)?;
                    self.root
                        .join("workspace")
                        .join(account.owner.to_string())
                        .join("offline")
                        .join(&pack_id)
                } else {
                    if !["previews", "thumbnails"].contains(&category) {
                        return Err("Invalid fixture category".into());
                    }
                    self.root
                        .join("asset-cache/previews/workspace")
                        .join(account.owner.to_string())
                        .join(category)
                };
                std::fs::create_dir_all(&directory).map_err(error)?;
                let mut key = file.key.clone();
                if request["current"] == true {
                    let identity = "recorded-current-fixture";
                    store.put_record("asset-identity-v1", &key, &identity)?;
                    key = format!("raster-v2:{key}:{identity}:{}", category == "thumbnails");
                }
                let name = if category == "flat-preview" {
                    format!("{}_home_{id}.png", account.owner)
                } else if category == "flat-thumbnail" {
                    format!("{}_home_{id}.thumb.jpg", account.owner)
                } else if category == "thumbnails" {
                    format!("{:x}.jpg", Sha256::digest(key.as_bytes()))
                } else {
                    let mut named = file.clone();
                    named.key = key;
                    crate::workspace::assets::file_name(&named)
                };
                let target = directory.join(name);
                std::fs::hard_link(source, &target).map_err(error)?;
                let canonical = target.canonicalize().map_err(error)?;
                let relative = canonical
                    .strip_prefix(self.root.canonicalize().map_err(error)?)
                    .map_err(error)?;
                Ok(json!({"path":relative.to_string_lossy(),"pack":pack_id}))
            }
            "asset_offline_seed" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let (file, _) =
                    fixture_asset(&self.root, &account, &request, self.asset_downloads.clone())?;
                let store = Store::open(&account.root, account.owner)?;
                store.remember_local_file(&file.file)?;
                store.put_record("opened",&file.key,&json!({"folder_id":file.file.folder_id,"message_id":file.file.id,"last_opened_at":100,"open_count":1}))?;
                Ok(json!(true))
            }
            "asset_offline_read" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                serde_json::to_value(
                    crate::commands::preview::read_offline_files(
                        &account,
                        &self.root.join("asset-cache/previews"),
                        Some(250),
                    )
                    .await?,
                )
                .map_err(error)
            }
            "asset_metadata_finished" => Ok(json!(crate::workspace::assets::metadata_finished())),
            "asset_metadata_started" => Ok(json!(crate::workspace::assets::metadata_started())),
            "asset_core_busy" => Ok(json!(crate::workspace::assets::core_busy())),
            "legacy_pin_start" => {
                let started = self.root.join("legacy-pin-started");
                let release = self.root.join("legacy-pin-release");
                crate::commands::preview::install_pin_gate(started.clone(), release);
                let cache = self.root.join("asset-cache/previews");
                self.legacy_pin_task = Some(tokio::task::spawn_blocking(move || {
                    crate::commands::preview::set_preview_pinned(&cache, "101_home_9", true)
                }));
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                while !started.is_file() {
                    if tokio::time::Instant::now() >= deadline {
                        return Err("Pin did not start".into());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Ok(json!(true))
            }
            "legacy_pin_finish" => {
                self.legacy_pin_task
                    .take()
                    .ok_or("No pin task")?
                    .await
                    .map_err(error)??;
                Ok(json!(true))
            }
            "reader_copy_start" => {
                if !self.reader_tasks.is_empty() {
                    return Err("Reader copies already started".into());
                }
                let copies = request["copies"].as_u64().unwrap_or(1);
                if !(1..=4).contains(&copies) {
                    return Err("Invalid copy count".into());
                }
                let source = child(&self.root, text(&request, "source")?)?;
                let expected = std::fs::metadata(&source).map_err(error)?.len();
                let destinations = (0..copies)
                    .map(|index| {
                        child(
                            &self.root,
                            &format!("{}-{index}", text(&request, "destination")?),
                        )
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let account = AccountGuard::open(&self.root, None)?;
                let holds = (0..copies)
                    .map(|_| {
                        crate::bandwidth::BandwidthReservation::upload(
                            self.bandwidth.clone(),
                            expected,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                for (destination, mut hold) in destinations.into_iter().zip(holds) {
                    let account = account.clone();
                    let source = source.clone();
                    let network = self.network.clone();
                    self.reader_tasks.push(tokio::spawn(async move {
                        let partial =
                            destination.with_extension(format!("{}.part", uuid::Uuid::new_v4()));
                        let _partial = ReaderPartial(partial.clone());
                        let input = tokio::fs::File::open(source).await.map_err(error)?;
                        let mut reader = crate::traffic::Reader::new(
                            input,
                            crate::traffic::Traffic {
                                network,
                                account: account.clone(),
                                direction: crate::traffic::Direction::Upload,
                            },
                        );
                        let mut options = std::fs::OpenOptions::new();
                        options.write(true).create_new(true);
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::OpenOptionsExt;
                            options.mode(0o600);
                        }
                        let mut output =
                            tokio::fs::File::from_std(options.open(&partial).map_err(error)?);
                        let bytes = tokio::io::copy(&mut reader, &mut output)
                            .await
                            .map_err(error)?;
                        if bytes != expected {
                            return Err("Copy source changed".into());
                        }
                        output.sync_all().await.map_err(error)?;
                        drop(output);
                        account.validate()?;
                        tokio::fs::rename(&partial, &destination)
                            .await
                            .map_err(error)?;
                        hold.commit();
                        Ok(bytes)
                    }));
                }
                Ok(json!(true))
            }
            "reader_copy_cancel" => {
                let tasks = std::mem::take(&mut self.reader_tasks);
                for task in &tasks {
                    task.abort();
                }
                for task in tasks {
                    let _ = task.await;
                }
                Ok(json!(self.bandwidth.get_stats()))
            }
            "reader_copy_finish" => {
                let mut sizes = Vec::new();
                let mut failure = None;
                for task in std::mem::take(&mut self.reader_tasks) {
                    match task.await {
                        Ok(Ok(size)) => sizes.push(size),
                        Ok(Err(error)) => failure = Some(error),
                        Err(error) => failure = Some(error.to_string()),
                    }
                }
                if let Some(error) = failure {
                    return Err(error);
                }
                Ok(json!(sizes))
            }
            "asset_limits" => {
                if request["cleanupRace"].as_bool().unwrap_or(false) {
                    crate::workspace::assets::configure_cleanup_race(
                        self.root
                            .join("asset-cache/previews/workspace")
                            .join(text(&request, "owner")?)
                            .join("thumbnails"),
                    );
                }
                crate::workspace::assets::configure_limits(
                    request["previews"]
                        .as_u64()
                        .ok_or("Missing preview limit")?,
                    request["thumbnails"]
                        .as_u64()
                        .ok_or("Missing thumbnail limit")?,
                );
                Ok(json!(true))
            }
            "asset_abort" => {
                let task = self.asset_task.take().ok_or("No asset task")?;
                task.abort();
                let _ = task.await;
                Ok(json!(true))
            }
            "asset_finish" => Ok(json!(self
                .asset_task
                .take()
                .ok_or("No asset task")?
                .await
                .map_err(error)??)),
            "asset_cancel" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                Ok(json!(crate::workspace::assets::cancel_request(
                    &account,
                    text(&request, "requestId")?
                )?))
            }
            "asset_clear" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                crate::workspace::assets::clear_at(
                    &self.root,
                    &self.root.join("asset-cache"),
                    account.owner,
                    text(&request, "category")?,
                )
                .await?;
                account.validate()?;
                Ok(json!(true))
            }
            "thumbnail_batch" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = child(&self.root, text(&request, "source")?)?;
                let results = futures::future::join_all((0..6).map(|index| {
                    let source = source.clone();
                    let account = account.clone();
                    let target = self.root.join(format!("rendered-{index}.jpg"));
                    async move {
                        crate::commands::preview::create_resized_thumbnail(
                            source,
                            target,
                            Some(account),
                        )
                        .await
                    }
                }))
                .await;
                let mut sizes = Vec::new();
                for result in results {
                    let path = result?;
                    let (width, height) = image::image_dimensions(path).map_err(error)?;
                    sizes.push(json!({"width":width,"height":height}));
                }
                Ok(json!({"peak":crate::workspace::assets::decode_peak(),"sizes":sizes}))
            }
            _ => Err("Unknown assets E2E command".into()),
        }
    }
}
