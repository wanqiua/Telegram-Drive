//! Loopback HTTP, REST, WebDAV and generation lifecycle journeys.
use super::*;

impl Driver {
    pub(super) async fn dispatch_servers(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "start_media_reader_fixture" => self.start_media_reader_fixture(request).await,
            "webdav_upload_fixture" => {
                use tokio::io::AsyncReadExt;
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let source = child(&self.root, text(&request, "source")?)?;
                let target = child(&self.root, text(&request, "target")?)?;
                let count = std::sync::atomic::AtomicU32::new(0);
                let fail = request["failAttempts"].as_u64().unwrap_or(0) as u32;
                let forbidden = request["forbidden"].as_bool().unwrap_or(false);
                let outcome = crate::webdav::retry_upload(
                    2,
                    || async {
                        account
                            .validate()
                            .map_err(|_| dav_server::fs::FsError::Forbidden)?;
                        let attempt = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let mut file = tokio::fs::File::open(&source)
                            .await
                            .map_err(|_| dav_server::fs::FsError::NotFound)?;
                        let mut bytes = Vec::new();
                        file.read_to_end(&mut bytes)
                            .await
                            .map_err(|_| dav_server::fs::FsError::GeneralFailure)?;
                        if forbidden {
                            return Err(dav_server::fs::FsError::Forbidden);
                        }
                        if attempt < fail {
                            return Err(dav_server::fs::FsError::IsRemote);
                        }
                        // Controlled Telegram upload boundary: one committed file.
                        tokio::fs::write(&target, bytes)
                            .await
                            .map_err(|_| dav_server::fs::FsError::GeneralFailure)?;
                        Ok(())
                    },
                    || {
                        account
                            .validate()
                            .map_err(|_| dav_server::fs::FsError::Forbidden)
                    },
                    1,
                    2,
                )
                .await;
                Ok(
                    json!({"attempts":count.load(std::sync::atomic::Ordering::SeqCst),"error":outcome.err().map(|error|format!("{error:?}"))}),
                )
            }
            "start_media_fixture" => {
                let owner = crate::workspace::current_owner(&self.root)?;
                let fixture = MediaFixture {
                    bandwidth: self.bandwidth.clone(),
                    network: self.network.clone(),
                    root: self.root.clone(),
                    source: child(&self.root, text(&request, "source")?)?,
                    filename: text(&request, "filename")?.to_string(),
                    resolutions: Arc::new(AtomicU64::new(0)),
                    resolution_gate: Arc::new(tokio::sync::Notify::new()),
                    body_checkpoint: Arc::new(tokio::sync::Barrier::new(2)),
                    cache: Arc::new(crate::server::MediaResolutionCache::new(
                        request["cacheEntries"].as_u64().unwrap_or(64) as usize,
                        std::time::Duration::from_millis(
                            request["cacheTtlMs"].as_u64().unwrap_or(120_000),
                        ),
                    )),
                };
                let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(error)?;
                let address = listener.local_addr().map_err(error)?;
                let crypto = self.crypto.clone();
                let credential = crypto.current_session().and_then(|session| {
                    crypto
                        .create_operation_handle(
                            session,
                            crypto::state::OperationClass::MediaStream,
                        )
                        .ok()
                });
                let server = actix_web::HttpServer::new(move || {
                    actix_web::App::new()
                        .app_data(actix_web::web::Data::new(crypto.clone()))
                        .app_data(actix_web::web::Data::new(fixture.clone()))
                        .route("/media", actix_web::web::get().to(fixture_media))
                        .route("/media", actix_web::web::head().to(fixture_media))
                        .route(
                            "/body-checkpoint",
                            actix_web::web::post().to(
                                |fixture: actix_web::web::Data<MediaFixture>| async move {
                                    fixture.body_checkpoint.wait().await;
                                    actix_web::HttpResponse::NoContent().finish()
                                },
                            ),
                        )
                        .route(
                            "/resolve-continue",
                            actix_web::web::post().to(
                                |fixture: actix_web::web::Data<MediaFixture>| async move {
                                    fixture.resolution_gate.notify_one();
                                    actix_web::HttpResponse::NoContent().finish()
                                },
                            ),
                        )
                        .route(
                            "/resolutions",
                            actix_web::web::get().to(
                                |fixture: actix_web::web::Data<MediaFixture>| async move {
                                    actix_web::HttpResponse::Ok().json(
                                        fixture
                                            .resolutions
                                            .load(std::sync::atomic::Ordering::SeqCst),
                                    )
                                },
                            ),
                        )
                })
                .workers(2)
                .listen(listener)
                .map_err(error)?
                .run();
                self.servers.push((server.handle(), tokio::spawn(server)));
                Ok(
                    json!({"url": format!("http://{address}/media?owner={owner}"), "credential":credential.map(|value| value.to_string())}),
                )
            }
            "start_stream_server" => {
                // Production bind path: the preferred port, or an assigned one
                // when another process already holds it.
                let preferred = request["preferredPort"]
                    .as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .ok_or("Missing preferredPort")?;
                let listener = if request["ipv6"] == true {
                    std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, preferred))
                        .map_err(error)?
                } else {
                    crate::server::bind_stream_listener(preferred).map_err(error)?
                };
                let address = listener.local_addr().map_err(error)?;
                let mut stream_state = disconnected();
                if request["useAppClient"] == true {
                    let app = self.sync_app()?;
                    let state = app.state::<crate::TelegramState>();
                    *stream_state.client.lock().await = state.client.lock().await.clone();
                    Arc::get_mut(&mut stream_state)
                        .ok_or("Shared fixture stream state")?
                        .sync_readiness = state.sync_readiness.clone();
                }
                let server = crate::server::start_server_with_listener(
                    crate::server::StreamContext {
                        state: stream_state,
                        token: "synthetic-e2e-stream-token".to_string().into(),
                        db_pool: crate::db::init_db_at(&self.root)?,
                        transcode_manager: Arc::new(crate::transcode::TranscodeManager::new(
                            self.root.join("transcode"),
                        )),
                        crypto_state: self.crypto.clone(),
                        account_root: self.root.clone(),
                        network: self.network.clone(),
                        bandwidth: self.bandwidth.clone(),
                    },
                    listener,
                )
                .map_err(error)?;
                self.servers.push((server.handle(), tokio::spawn(server)));
                Ok(json!({
                    "url": format!("http://{address}"),
                    "port": address.port(),
                    "publishedPort": crate::stream_port(),
                }))
            }
            "api_seed_catalog" => {
                // Controlled Telegram boundary: what walking the signed-in
                // account's folders would have returned.
                let owner = crate::workspace::current_owner(&self.root)?;
                let folders = request["folders"]
                    .as_array()
                    .ok_or("Missing folders")?
                    .iter()
                    .map(|folder| crate::api_catalog::Folder {
                        id: folder["id"].as_i64(),
                        name: folder["name"].as_str().unwrap_or_default().to_string(),
                    })
                    .collect();
                let files = request["files"]
                    .as_array()
                    .ok_or("Missing files")?
                    .iter()
                    .map(|file| {
                        let created = crate::app_time::parse_rfc3339_seconds(
                            file["created"].as_str().ok_or("Missing created")?,
                        )
                        .ok_or("Invalid created")?;
                        let name = file["name"].as_str().ok_or("Missing name")?.to_string();
                        Ok(crate::api_catalog::ApiFile {
                            is_multipart: false,
                            part_count: None,
                            id: file["id"].as_i64().ok_or("Missing id")?,
                            folder_id: file["folder"].as_i64(),
                            document_id: file["documentId"].as_i64(),
                            document_name: file["uploadedAs"].as_str().unwrap_or(&name).to_string(),
                            name,
                            size: file["size"].as_u64().ok_or("Missing size")?,
                            mime_type: file["mime"].as_str().map(str::to_string),
                            created_at: crate::api_catalog::rfc3339(created),
                            encrypted: file["encrypted"].as_bool().unwrap_or(false),
                            timestamp: created,
                            is_document: true,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                crate::api_catalog::seed(
                    owner,
                    folders,
                    files,
                    request["complete"].as_bool().unwrap_or(true),
                );
                if request["mutable"] == true {
                    crate::api_catalog::fixture_allow_mutations(AccountGuard::open(
                        &self.root, None,
                    )?)?;
                }
                Ok(json!(true))
            }
            "integration_prepare"
            | "integration_persist_settings"
            | "integration_archive_list"
            | "integration_video_metadata"
            | "integration_multipart_surface"
            | "integration_content_upload"
            | "integration_remote_url"
            | "integration_enqueue_url"
            | "integration_rotate"
            | "integration_enable"
            | "integration_webdav_read"
            | "integration_file_mutation"
            | "integration_revoke" => {
                use crate::commands::{api_settings, webdav_settings};
                let root = self.root.clone();
                if !root.join(".integration-home").is_file() {
                    return Err("Disposable integration profile required".into());
                }
                let network = self.network.clone();
                let bandwidth = self.bandwidth.clone();
                let app = self.sync_app()?.handle().clone();
                let data = app.path().app_data_dir().map_err(error)?;
                let cache = app.path().app_cache_dir().map_err(error)?;
                if !data.starts_with(&root) || !cache.starts_with(&root) {
                    return Err("Integration profile must resolve inside the fixture".into());
                }
                match text(&request, "command")? {
                    "integration_webdav_read" => Ok(
                        json!({"settings":webdav_settings::cmd_get_webdav_settings(app).await?, "data":data}),
                    ),
                    "integration_prepare" => {
                        std::fs::create_dir_all(&data).map_err(error)?;
                        std::fs::copy(root.join("telegram.session"), data.join("telegram.session"))
                            .map_err(error)?;
                        app.manage(network);
                        app.manage(bandwidth);
                        app.manage(crate::ApiServerLifecycle(
                            crate::server_lifecycle::LocalServerLifecycle::new(),
                        ));
                        app.manage(crate::WebDavServerLifecycle(
                            crate::server_lifecycle::LocalServerLifecycle::new(),
                        ));
                        Ok(json!(true))
                    }
                    #[cfg(desktop)]
                    "integration_persist_settings" => {
                        persist_settings_concurrently(app, data).await
                    }
                    "integration_multipart_surface" => {
                        on_heap(|| multipart_surfaces::run(app, &request)).await
                    }
                    "integration_content_upload" => {
                        on_heap(|| upload_dedup::run(app, &root, &data, &request)).await
                    }
                    "integration_archive_list" | "integration_video_metadata" => {
                        use grammers_client::types::{Message, PeerMap};
                        let session = crate::workspace::open_session(&data).map_err(error)?;
                        crate::workspace::register_session(&data, &session)?;
                        let pool = grammers_mtsender::SenderPool::new(session.clone(), 1);
                        let client = grammers_client::Client::new(&pool);
                        drop(pool);
                        let state = app.state::<TelegramState>();
                        *state.client.lock().await = Some(client.clone());
                        *state.session.lock().await = Some(session);
                        let video = request["command"] == "integration_video_metadata";
                        let bytes: &[u8] = if video && request["plain"] == true {
                            include_bytes!("../../tests/fixtures/video-upload/synthetic-h264.mp4")
                        } else if !video && request["plain"] == true {
                            include_bytes!("../../test-support/archives/solid-two-files.7z")
                        } else {
                            include_bytes!(
                                "../../test-support/crypto-vectors/current-envelope.tdenc"
                            )
                        };
                        let downloaded = Arc::new(AtomicU64::new(0));
                        let row = raw_inventory_row(&json!({
                            "name":request["name"], "caption":request["caption"],
                            "size":request["size"].as_u64().unwrap_or(bytes.len() as u64),
                            "mime":if video {"video/mp4"} else if request["plain"] == true {"application/octet-stream"} else {"application/zip"}
                        }));
                        let fixture = PreviewSource {
                            message: Message::from_raw(&client, row.0, None, &PeerMap::new([], [])),
                            downloaded: downloaded.clone(),
                            bytes,
                        };
                        let result = PREVIEW_SOURCE
                            .scope(fixture, async {
                                if video {
                                    crate::commands::video_metadata::cmd_get_video_metadata(
                                        1,
                                        None,
                                        state,
                                        app.clone(),
                                        app.state(),
                                    )
                                    .await
                                    .map(|metadata| json!(metadata))
                                } else if let Some(index) = request["entry"].as_u64() {
                                    crate::commands::archive::cmd_extract_archive_entry(
                                        1,
                                        None,
                                        index as usize,
                                        app.clone(),
                                        state,
                                        app.state(),
                                    )
                                    .await
                                    .map(|entry| json!(entry))
                                } else {
                                    crate::commands::archive::cmd_list_archive_contents(
                                        1,
                                        None,
                                        app.clone(),
                                        state,
                                        app.state(),
                                    )
                                    .await
                                    .map(|entries| json!(entries))
                                }
                            })
                            .await;
                        Ok(json!({
                            "metadata":result.as_ref().ok(),
                            "error":result.as_ref().err(),
                            "downloaded":downloaded.load(std::sync::atomic::Ordering::SeqCst)
                        }))
                    }
                    "integration_remote_url" => {
                        // Exercise IPC without a live remote or Telegram session. A malformed
                        // URL is a second independent refusal before any network request.
                        let result = crate::commands::fs::cmd_upload_from_url(
                            String::new(),
                            None,
                            text(&request, "id")?.to_owned(),
                            None,
                            None,
                            None,
                            None,
                            None,
                            app.clone(),
                            app.state(),
                            app.state(),
                            app.state(),
                            app.state(),
                            app.state(),
                            Some("101".into()),
                            None,
                        )
                        .await?;
                        Ok(json!(result))
                    }
                    "integration_enqueue_url" => {
                        use crate::transfer_engine::{cmd_transfer_enqueue_many, TransferEngine};
                        if app.try_state::<Arc<TransferEngine>>().is_none() {
                            app.manage(TransferEngine::initialize(app.clone())?);
                        }
                        let job = serde_json::from_value(json!({
                            "id": text(&request, "id")?, "ownerId": "101",
                            "direction": "upload", "kind": "url_upload",
                            "filename": "test.bin", "url": "https://example.invalid/test.bin",
                            "initialStatus": "paused"
                        }))
                        .map_err(error)?;
                        let jobs = cmd_transfer_enqueue_many(vec![job], app.state()).await?;
                        let paths = app.state::<Arc<TransferEngine>>().active_paths().await;
                        Ok(json!({"jobs": jobs, "paths": paths}))
                    }
                    "integration_file_mutation" => {
                        let owner = text(&request, "owner")?.to_owned();
                        let account = AccountGuard::open(&root, Some(&owner))?;
                        let message = request["id"]
                            .as_i64()
                            .and_then(|id| i32::try_from(id).ok())
                            .ok_or("Expected file ID")?;
                        let result = crate::workspace::with_operation_account(&account, async {
                            if let Some(name) = request["name"].as_str() {
                                crate::commands::fs::cmd_rename_file(
                                    message,
                                    None,
                                    name.to_owned(),
                                    app.state(),
                                    Some(false),
                                    app.clone(),
                                    Some(owner),
                                )
                                .await
                            } else {
                                crate::commands::fs::cmd_delete_file(
                                    message,
                                    None,
                                    app.state(),
                                    app.state(),
                                    app.clone(),
                                    Some(owner),
                                )
                                .await
                            }
                        })
                        .await?;
                        Ok(json!(result))
                    }
                    "integration_revoke" => {
                        crate::commands::sharing::cmd_revoke_share(
                            app.clone(),
                            Some(text(&request, "owner")?.to_owned()),
                            text(&request, "id")?.to_owned(),
                            app.state::<crate::db::DbConnection>(),
                        )
                        .await?;
                        Ok(json!(true))
                    }
                    "integration_rotate" => match text(&request, "service")? {
                        "rest" => Ok(json!(api_settings::cmd_regenerate_api_key(app).await?)),
                        "dav" => Ok(json!(
                            webdav_settings::cmd_regenerate_webdav_token(app)
                                .await?
                                .token
                        )),
                        _ => Err("Unknown service".into()),
                    },
                    _ => {
                        let enabled = request["enabled"]
                            .as_bool()
                            .ok_or("Expected enabled flag")?;
                        let port = request["port"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .ok_or("Invalid port")?;
                        match text(&request, "service")? {
                            "rest" => Ok(json!(
                                api_settings::cmd_update_api_settings(enabled, port, app).await?
                            )),
                            "dav" => Ok(json!(
                                webdav_settings::cmd_update_webdav_settings(
                                    enabled,
                                    port,
                                    false,
                                    request["exposeUnlockedEncrypted"].as_bool(),
                                    app
                                )
                                .await?
                            )),
                            _ => Err("Unknown service".into()),
                        }
                    }
                }
            }
            "start_webdav" => {
                // The WebDAV server exactly as the application serves it;
                // only the Telegram connection is absent.
                if request["profileStartup"] == true {
                    if request["retainSession"] != true {
                        return Err("Profile startup fixture requires a retained session".into());
                    }
                    // Large-directory and restart journeys explicitly match the
                    // application's validated profile binding before opening a
                    // retained session. Legacy direct-file fixtures remain unbound.
                    crate::profiles::startup(&self.root)?;
                }
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(error)?;
                let address = listener.local_addr().map_err(error)?;
                let staging = self.root.join("webdav-staging");
                std::fs::create_dir_all(&staging).map_err(error)?;
                let state = if request["encryptedFixture"] == true {
                    Arc::new(self.sync_app()?.state::<TelegramState>().inner().clone())
                } else {
                    disconnected()
                };
                if request["retainSession"] == true {
                    // Match a live runner's session lifetime, without a Telegram client.
                    let session = crate::workspace::open_session(&self.root).map_err(error)?;
                    crate::workspace::register_session(&self.root, &session)?;
                    *state.session.lock().await = Some(session);
                    self.retained_sessions.push(state.clone());
                }
                let lifecycle = self
                    .sync_app
                    .as_ref()
                    .and_then(|app| {
                        app.try_state::<crate::WebDavServerLifecycle>()
                            .map(|l| l.0.clone())
                    })
                    .unwrap_or_else(crate::server_lifecycle::LocalServerLifecycle::new);
                let generation = lifecycle.request_restart();
                let filesystem = crate::webdav::TelegramDavFs::new(
                    state,
                    self.bandwidth.clone(),
                    self.network.clone(),
                    request["writeEnabled"].as_bool().unwrap_or(false),
                    staging,
                    self.root.clone(),
                )
                .with_remote_error(request["remoteError"].as_str().map(str::to_string))
                .with_catalog_fixture(request["catalogFixture"] == true)
                .with_unlocked_encrypted(
                    self.crypto.clone(),
                    request["exposeUnlockedEncrypted"] == true,
                    lifecycle,
                    generation,
                );
                self.webdav_filesystems.push(filesystem.clone());
                let server = crate::webdav::serve(
                    listener,
                    filesystem,
                    crate::commands::webdav_settings::hash_token(text(&request, "token")?),
                )
                .map_err(error)?;
                self.servers.push((server.handle(), tokio::spawn(server)));
                Ok(json!({"url":format!("http://{address}")}))
            }
            "webdav_expire_root_index" => {
                let filesystem = self
                    .webdav_filesystems
                    .last()
                    .ok_or("No WebDAV fixture is running")?;
                Ok(json!(filesystem.fixture_expire_root_index().await))
            }
            "release_retained_sessions" => {
                let mut released = 0;
                for state in self.retained_sessions.drain(..) {
                    if state.session.lock().await.take().is_some() {
                        released += 1;
                    }
                }
                Ok(json!(released))
            }
            "start_api" => {
                // The REST API server exactly as the application serves it;
                // only the Telegram connection is absent.
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(error)?;
                let address = listener.local_addr().map_err(error)?;
                let server = crate::api_routes::serve(
                    listener,
                    crate::api_routes::ApiServerParts {
                        telegram: disconnected(),
                        key_hash: request["key"]
                            .as_str()
                            .map(crate::commands::api_settings::hash_key),
                        cache_dirs: crate::api_routes::CacheDirs {
                            account_root: self.profile_root(&request)?,
                            thumbnail_dir: self.root.join("thumbnails"),
                            preview_dir: self.root.join("previews"),
                        },
                        bandwidth: self.bandwidth.clone(),
                        network: self.network.clone(),
                        database: crate::db::init_db_at(&self.root)?,
                    },
                )
                .map_err(error)?;
                self.servers.push((server.handle(), tokio::spawn(server)));
                Ok(json!({"url":format!("http://{address}")}))
            }
            "start_http" => {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(error)?;
                let address = listener.local_addr().map_err(error)?;
                let server = crate::server::start_server_with_listener(
                    crate::server::StreamContext {
                        state: disconnected(),
                        token: "synthetic-e2e-stream-token".to_string().into(),
                        db_pool: crate::db::init_db_at(&self.root)?,
                        transcode_manager: Arc::new(crate::transcode::TranscodeManager::new(
                            self.root.join("transcode"),
                        )),
                        crypto_state: self.crypto.clone(),
                        account_root: self.root.clone(),
                        network: self.network.clone(),
                        bandwidth: self.bandwidth.clone(),
                    },
                    listener,
                )
                .map_err(error)?;
                self.servers.push((server.handle(), tokio::spawn(server)));
                Ok(json!({"url":format!("http://{address}")}))
            }
            _ => Err("Unknown servers E2E command".into()),
        }
    }
}
