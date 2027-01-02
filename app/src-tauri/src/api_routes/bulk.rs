//! bulk routes and boundary mapping for the loopback REST API.
use super::*;

#[derive(serde::Deserialize)]
pub(super) struct BulkRequest {
    action: String,
    file_ids: Vec<serde_json::Value>,
    folder_id: Option<serde_json::Value>,
    payload: Option<BulkPayload>,
}

#[derive(serde::Deserialize)]
pub(super) struct BulkPayload {
    folder_id: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub(super) struct BulkResponse {
    success: bool,
    count: usize,
}

pub(super) fn bulk_folder(
    value: Option<&serde_json::Value>,
) -> Result<Option<i64>, Box<HttpResponse>> {
    match value {
        None => Ok(None),
        Some(serde_json::Value::String(text)) => folder_scope(Some(text)).map(Option::flatten),
        Some(other) => folder_scope(Some(&other.to_string())).map(Option::flatten),
    }
}

pub(super) fn parse_bulk_file_ids(values: &[serde_json::Value]) -> Result<Vec<i32>, String> {
    if values.is_empty() {
        return Err("Select at least one file".to_string());
    }
    values
        .iter()
        .map(|value| {
            let id = value
                .as_i64()
                .and_then(|id| i32::try_from(id).ok())
                .or_else(|| value.as_str().and_then(|id| id.parse::<i32>().ok()))
                .filter(|id| *id > 0);
            id.ok_or_else(|| {
                "Every selected file must have a valid Telegram message ID".to_string()
            })
        })
        .collect()
}

pub(super) enum ArchivePart {
    File { name: String, large: bool },
    Data(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ArchiveDownloadError {
    Remote(String),
    Incomplete {
        expected: u64,
        actual: u64,
    },
    /// The archive writer stopped; its own error says why.
    Writer,
}

/// Hand one selected file to the archive writer as it downloads, so memory use
/// does not grow with the selection. The file counts only if every remote read
/// succeeds and its byte length matches Telegram's declaration: ZIP integrity
/// alone cannot detect a truncated input, because the writer would checksum
/// those partial bytes.
pub(super) async fn stream_archive_file<S>(
    chunks: S,
    expected_size: u64,
    writer: &tokio::sync::mpsc::Sender<ArchivePart>,
) -> Result<(), ArchiveDownloadError>
where
    S: futures::Stream<Item = Result<Vec<u8>, String>>,
{
    futures::pin_mut!(chunks);
    let mut actual = 0_u64;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(ArchiveDownloadError::Remote)?;
        actual = actual.saturating_add(chunk.len() as u64);
        if actual > expected_size {
            return Err(ArchiveDownloadError::Incomplete {
                expected: expected_size,
                actual,
            });
        }
        writer
            .send(ArchivePart::Data(chunk))
            .await
            .map_err(|_| ArchiveDownloadError::Writer)?;
    }
    if actual != expected_size {
        return Err(ArchiveDownloadError::Incomplete {
            expected: expected_size,
            actual,
        });
    }
    Ok(())
}

/// ZIP entries need distinct names; two selected files may share one.
pub(super) fn archive_entry_name(name: String, used: &mut HashSet<String>) -> String {
    if used.insert(name.clone()) {
        return name;
    }
    let path = std::path::Path::new(&name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file")
        .to_string();
    let extension = path.extension().and_then(|extension| extension.to_str());
    let mut copy = 2_u32;
    loop {
        let candidate = match extension {
            Some(extension) => format!("{stem} ({copy}).{extension}"),
            None => format!("{stem} ({copy})"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
        copy += 1;
    }
}

/// All ZIP I/O runs on a blocking thread and never touches Actix workers.
pub(super) fn spawn_archive_writer(
    path: std::path::PathBuf,
    mut parts: tokio::sync::mpsc::Receiver<ArchivePart>,
) -> tokio::task::JoinHandle<Result<TempFileGuard, String>> {
    tokio::task::spawn_blocking(move || {
        let file = crate::commands::fs::create_private_partial_file(&path)
            .map_err(|e| format!("ZIP_CREATE_FAILED: {e}"))?;
        let guard = TempFileGuard::new(path);
        let mut zip = zip::ZipWriter::new(file);
        while let Some(part) = parts.blocking_recv() {
            match part {
                ArchivePart::File { name, large } => zip
                    .start_file(
                        name,
                        zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Deflated)
                            .large_file(large),
                    )
                    .map_err(|e| format!("ZIP_ADD_FAILED: {}", e))?,
                ArchivePart::Data(bytes) => zip
                    .write_all(&bytes)
                    .map_err(|e| format!("ZIP_WRITE_FAILED: {}", e))?,
            }
        }
        zip.finish()
            .map_err(|e| format!("ZIP_FINISH_FAILED: {}", e))?;
        Ok(guard)
    })
}

#[post("/api/v1/files/bulk")]
pub(super) async fn api_bulk_files(
    req: HttpRequest,
    body: web::Json<BulkRequest>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    net_config: web::Data<Arc<NetworkConfig>>,
    cache_dirs: web::Data<CacheDirs>,
    database: web::Data<crate::db::DbConnection>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let (account, client) =
        match api_account_client(&cache_dirs.account_root, tg_state.get_ref()).await {
            Ok(value) => value,
            Err(error) => return json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        };
    let response = async {



    let ids = match parse_bulk_file_ids(&body.file_ids) {
        Ok(ids) => ids,
        Err(error) => return json_error("INVALID_FILE_IDS", &error, 400),
    };

    let source_folder = match bulk_folder(body.folder_id.as_ref()) {
        Ok(id) => id,
        Err(error) => return *error,
    };
    let target_folder = match bulk_folder(body.payload.as_ref().and_then(|p| p.folder_id.as_ref())) {
        Ok(id) => id,
        Err(error) => return *error,
    };

    if let Some(error) = reject_multipart(&account, &client, &tg_state, source_folder, &ids).await {
        return error;
    }
    if !matches!(body.action.as_str(), "delete"|"move") {
        for message_id in &ids {
            match api_registered_encrypted(&account, &client, tg_state.get_ref(), source_folder, *message_id).await {
                Ok(false) => {},
                Ok(true) => return json_error("ENCRYPTED_BULK_ACTION_UNAVAILABLE", "This bulk action is unavailable for encrypted files", 409),
                Err(error) => return json_error("ENCRYPTION_STATE_UNKNOWN", &error, 503),
            }
        }
    }

    match body.action.as_str() {
        "delete" => {
            let peer = match resolve_peer(&client, source_folder, &tg_state.peer_cache).await {
                Ok(p) => p,
                Err(e) => return json_error("PEER_ERROR", &e, 400),
            };
            if let Some(error) = api_scope_error(&account) { return error; }
            if let Err(e) = client.delete_messages(&peer, &ids).await {
                return json_error("DELETE_FAILED", &e.to_string(), 500);
            }
            let changes = ids.iter().map(|message| crate::file_service::inventory::Change::Delete { folder: source_folder, message: *message }).collect();
            if let Err(error) = crate::file_service::inventory::record_and_invalidate(&account, changes).await {
                return json_error("LOCAL_UPDATE_FAILED", &error, 500);
            }

            // Clean up stale thumbnail and preview caches for deleted messages.
            let source_folder_key = source_folder
                .map(|id| id.to_string())
                .unwrap_or_else(|| "home".to_string());
            spawn_cache_cleanup(
                account.clone(),
                cache_dirs.thumbnail_dir.clone(),
                cache_dirs.preview_dir.clone(),
                ids.clone(),
                source_folder_key,
            );
        }
        "move" => {
            if source_folder != target_folder {
                if let Err(error) = move_files(&account, &client, tg_state.get_ref(), database.get_ref(), source_folder, target_folder, &ids).await {
                    return move_failure(error);
                }
                // After a move (forward+delete), messages get new IDs in the target folder,
                // so any cached thumbnails/previews under the old IDs are orphaned.
                let source_folder_key = source_folder
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "home".to_string());
                spawn_cache_cleanup(
                    account.clone(),
                    cache_dirs.thumbnail_dir.clone(),
                    cache_dirs.preview_dir.clone(),
                    ids.clone(),
                    source_folder_key,
                );
            }
        }
        "archive" => {
            let peer = match resolve_peer(&client, source_folder, &tg_state.peer_cache).await {
                Ok(p) => p,
                Err(e) => return json_error("PEER_ERROR", &e, 400),
            };

            // Check the whole selection before downloading any of it.
            let max_bytes = net_config.archive_max_bytes();
            let mut total_bytes: u64 = 0;
            let mut names = HashSet::new();
            let mut selected = Vec::new();
            for mid in &ids {
                let messages = match crate::file_service::mutation_messages(&client, &peer, &[*mid]).await {
                    Ok(m) => m,
                    Err(error) => {
                        return json_error(
                            "ARCHIVE_FETCH_FAILED",
                            &format!("Could not fetch selected file {mid}: {error}"),
                            502,
                        )
                    }
                };
                let Some(message) = messages.into_iter().flatten().next() else {
                    return json_error(
                        "ARCHIVE_FILE_MISSING",
                        &format!("Selected file {mid} no longer exists"),
                        404,
                    );
                };
                let Some(media) = message.media() else {
                    return json_error(
                        "ARCHIVE_MEDIA_MISSING",
                        &format!("Selected file {mid} has no downloadable media"),
                        409,
                    );
                };
                if crate::multipart::kind(&message) != crate::multipart::Kind::Ordinary {
                    return multipart_unavailable();
                }
                let filename = match &media {
                    Media::Document(document) => sanitise_upload_filename(document.name()),
                    Media::Photo(_) => format!("photo_{mid}.jpg"),
                    _ => {
                        return json_error(
                            "ARCHIVE_MEDIA_UNSUPPORTED",
                            &format!("Selected file {mid} cannot be archived"),
                            409,
                        )
                    }
                };
                let expected_size = media_size(&media);
                total_bytes = match total_bytes.checked_add(expected_size) {
                    Some(total) if max_bytes == 0 || total <= max_bytes => total,
                    _ => {
                        return json_error(
                            "ARCHIVE_TOO_LARGE",
                            &format!("Archive exceeds the {} MiB limit", max_bytes / (1024 * 1024)),
                            413,
                        )
                    }
                };
                selected.push((*mid, media, archive_entry_name(filename, &mut names), expected_size));
            }

            let staging = match crate::temp_artifacts::staging_root() {
                Ok(staging) => staging,
                Err(error) => {
                    return json_error("TEMP_FILE_CREATE_FAILED", &error.to_string(), 500)
                }
            };
            let temp_zip_path = staging.join(format!(
                "archive_{}_{}.zip",
                rand::random::<u64>(),
                rand::random::<u64>()
            ));

            let mut reservation=match BandwidthReservation::download(req.app_data::<web::Data<Arc<BandwidthManager>>>().expect("Shared bandwidth accounting").get_ref().clone(),total_bytes) {
                Ok(hold)=>hold,Err(error)=>return json_error(crate::error_codes::BANDWIDTH_LIMIT,&error,429)
            };

            // Each file goes from Telegram to the ZIP on disk in chunks; the
            // selection is never held in memory.
            let (parts, receiver) = tokio::sync::mpsc::channel(8);
            let writer = spawn_archive_writer(temp_zip_path.clone(), receiver);
            let mut failure = None;
            for (mid, media, filename, expected_size) in &selected {
                let entry = ArchivePart::File {
                    name: filename.clone(),
                    large: *expected_size >= u64::from(u32::MAX),
                };
                if parts.send(entry).await.is_err() {
                    break;
                }
                let mut download_iter = client.iter_download(media);
                let chunk_account = account.clone();
                let chunk_network=net_config.clone();
                #[cfg(feature = "native-e2e")]
                let fixture = crate::native_e2e::multipart::lookup(&client, &peer, &[*mid])
                    .and_then(|rows| rows.into_iter().flatten().next())
                    .and_then(|message| crate::native_e2e::multipart::read(&peer, &message));
                let chunks = async_stream::try_stream! {
                    #[cfg(feature = "native-e2e")]
                    if let Some(bytes) = fixture {
                        yield bytes?;
                        crate::native_e2e::multipart::wait_for_read(*mid).await?;
                        return;
                    }
                    while let Some(chunk) = download_iter.next().await.map_err(|error| error.to_string())? {
                        chunk_account.validate()?;
                        chunk_network.pacer.wait(&chunk_network,crate::traffic::Direction::Download,chunk.len(),||chunk_account.validate()).await?;
                        yield chunk;
                    }
                };
                match stream_archive_file(chunks, *expected_size, &parts).await {
                    Ok(()) => {}
                    Err(ArchiveDownloadError::Writer) => break,
                    Err(ArchiveDownloadError::Remote(error)) => {
                        failure = Some(json_error(
                            "ARCHIVE_DOWNLOAD_FAILED",
                            &format!("Could not finish selected file {mid}: {error}"),
                            502,
                        ));
                        break;
                    }
                    Err(ArchiveDownloadError::Incomplete { expected, actual }) => {
                        failure = Some(json_error(
                            "ARCHIVE_DOWNLOAD_INCOMPLETE",
                            &format!("Selected file {mid} has {actual} downloaded bytes; expected {expected}"),
                            502,
                        ));
                        break;
                    }
                }
            }
            drop(parts);
            let written = writer.await;
            if let Some(failure) = failure {
                return failure;
            }
            // The writer owns cleanup until it finishes. Transfer that same
            // guard to the HTTP body only after the final account check.
            let stage = match written {
                Ok(Ok(guard)) => guard,
                Ok(Err(e)) => return json_error("ARCHIVE_FAILED", &e, 500),
                Err(e) => return json_error("ARCHIVE_PANIC", &e.to_string(), 500),
            };
            let file = match tokio::fs::File::open(&temp_zip_path).await {
                Ok(f) => f,
                Err(e) => return json_error("OPEN_ZIP_FAILED", &e.to_string(), 500),
            };

            if let Some(error)=api_scope_error(&account){return error;}
            reservation.commit();
            let stream = CleanupStream {
                account: account.clone(),
                file,
                _stage: stage,
            };

            return HttpResponse::Ok()
                .content_type("application/zip")
                .insert_header((
                    actix_web::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=\"archive.zip\"",
                ))
                .streaming(stream);
        }
        _ => return json_error("INVALID_ACTION", "Unsupported bulk action", 400),
    }

    HttpResponse::Ok().json(BulkResponse {
        success: true,
        count: ids.len(),
    })
    }.await;
    account_response(&account, response)
}
