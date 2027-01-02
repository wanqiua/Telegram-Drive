//! upload routes and boundary mapping for the loopback REST API.
use super::*;

#[post("/api/v1/upload-batches")]
pub(super) async fn api_begin_upload_batch(
    req: HttpRequest,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(error) = check_auth(&req, &api_state) {
        return *error;
    }
    let account = match api_account(&cache_dirs.account_root) {
        Ok(account) => account,
        Err(error) => return *error,
    };
    let mut batches = api_state
        .upload_batches
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    batches.retain(|_, batch| {
        batch.issued.elapsed() < UPLOAD_BATCH_LIFETIME && batch.account.validate().is_ok()
    });
    if batches.len() >= 256 {
        return json_error("BATCH_LIMIT", "Too many active upload batches", 429);
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let committed = account.commit(|| {
        batches.insert(
            token.clone(),
            UploadBatch {
                account: account.clone(),
                issued: std::time::Instant::now(),
            },
        );
        Ok(())
    });
    match committed {
        Ok(()) => HttpResponse::Ok()
            .insert_header(("Cache-Control", "no-store"))
            .json(serde_json::json!({
                "token": token,
                "expires_in_seconds": UPLOAD_BATCH_LIFETIME.as_secs(),
            })),
        Err(error) => json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409),
    }
}

#[post("/api/v1/files")]
pub(super) async fn api_upload_file(
    req: HttpRequest,
    mut payload: Multipart,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    bw_manager: web::Data<Arc<BandwidthManager>>,
    net_config: web::Data<Arc<NetworkConfig>>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let account = match upload_batch_account(&req, &api_state, &cache_dirs.account_root) {
        Ok(account) => account,
        Err(error) => return *error,
    };
    let respect = net_config.should_respect_flood_wait();
    let ready = || tg_state.wait_for_flood_cooldown(&account, "", respect);
    let delayed = |reason: &str| {
        api_scope_error(&account).unwrap_or_else(|| json_error("UPLOAD_FAILED", reason, 503))
    };
    if let Err(err) = ready().await {
        return delayed(&err);
    }
    let client = match api_catalog::client(&account, tg_state.get_ref()).await {
        Ok(client) => client,
        Err(error) => return catalog_error(error),
    };

    let staging = match crate::temp_artifacts::staging_root() {
        Ok(staging) => staging,
        Err(error) => return json_error("TEMP_FILE_CREATE_FAILED", &error.to_string(), 500),
    };
    let temp_path = staging.join(format!(
        "upload_{}_{}",
        rand::random::<u64>(),
        rand::random::<u64>()
    ));
    let (file, _stage) = match crate::temp_artifacts::create_staging_file(temp_path.clone()).await {
        Ok(value) => value,
        Err(e) => return json_error("TEMP_FILE_CREATE_FAILED", &e, 500),
    };
    let mut file = tokio::fs::File::from_std(file);

    let mut folder_id: Option<i64> = None;
    let mut filename = "file".to_string();
    let mut field_mime: Option<String> = None;
    let mut file_seen = false;
    let mut folder_seen = false;
    let mut file_size = 0_u64;

    loop {
        let mut field = match payload.try_next().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return json_error("INVALID_MULTIPART", &error.to_string(), 400);
            }
        };
        let content_disposition = field.content_disposition();
        let name = content_disposition
            .and_then(|cd| cd.get_name())
            .unwrap_or("");

        if name == "file" {
            if file_seen {
                return json_error("MULTIPLE_FILES", "Upload exactly one file per request", 400);
            }
            file_seen = true;
            if let Some(fname) = content_disposition.and_then(|cd| cd.get_filename()) {
                filename = sanitise_upload_filename(fname);
                if crate::multipart::classify(&filename, &filename)
                    != crate::multipart::Kind::Ordinary
                {
                    return multipart_unavailable();
                }
            }
            field_mime = field.content_type().map(|m| m.to_string());
            while let Some(chunk) = field.next().await {
                let data = match chunk {
                    Ok(d) => d,
                    Err(e) => {
                        return json_error("READ_ERROR", &e.to_string(), 400);
                    }
                };
                file_size = match file_size.checked_add(data.len() as u64) {
                    Some(total) if total <= TELEGRAM_MAX_FILE_SIZE => total,
                    _ => {
                        return json_error(
                            crate::error_codes::FILE_TOO_LARGE,
                            "File exceeds Telegram's upload size limit",
                            413,
                        );
                    }
                };
                if let Err(e) = file.write_all(&data).await {
                    return json_error("WRITE_ERROR", &e.to_string(), 500);
                }
            }
        } else if name == "folder_id" {
            if folder_seen {
                return json_error("DUPLICATE_FOLDER_ID", "folder_id may be provided once", 400);
            }
            folder_seen = true;
            let mut bytes = Vec::new();
            while let Some(chunk) = field.next().await {
                let data = match chunk {
                    Ok(d) => d,
                    Err(e) => {
                        return json_error("READ_ERROR", &e.to_string(), 400);
                    }
                };
                if bytes.len().saturating_add(data.len()) > MAX_MULTIPART_METADATA_BYTES {
                    return json_error("INVALID_FOLDER_ID", "folder_id is too long", 400);
                }
                bytes.extend_from_slice(&data);
            }
            let val_str = String::from_utf8_lossy(&bytes).trim().to_string();
            if !val_str.is_empty() && val_str != "null" && val_str != "none" {
                folder_id = match val_str.parse::<i64>() {
                    Ok(id) => Some(id),
                    Err(_) => {
                        return json_error(
                            "INVALID_FOLDER_ID",
                            "folder_id must be an integer",
                            400,
                        );
                    }
                };
            }
        } else {
            return json_error(
                "UNKNOWN_MULTIPART_FIELD",
                "Only file and folder_id fields are accepted",
                400,
            );
        }
    }

    if !file_seen {
        return json_error("FILE_REQUIRED", "A multipart file field is required", 400);
    }

    if let Err(e) = file.flush().await {
        return json_error("WRITE_ERROR", &e.to_string(), 500);
    }
    drop(file);

    let persisted_size = match tokio::fs::metadata(&temp_path).await {
        Ok(m) => m.len(),
        Err(e) => {
            return json_error("METADATA_ERROR", &e.to_string(), 500);
        }
    };
    if persisted_size != file_size {
        return json_error("SIZE_MISMATCH", "Upload staging size did not match", 500);
    }

    let mut reservation =
        match BandwidthReservation::upload(bw_manager.get_ref().clone(), file_size) {
            Ok(reservation) => reservation,
            Err(error) => {
                return json_error(crate::error_codes::BANDWIDTH_LIMIT, &error, 400);
            }
        };

    if let Err(err) = ready().await {
        return delayed(&err);
    }
    let peer = match resolve_peer(&client, folder_id, &tg_state.peer_cache).await {
        Ok(p) => p,
        Err(e) => {
            return json_error("PEER_ERROR", &e, 400);
        }
    };

    let open_file = match tokio::fs::File::open(&temp_path).await {
        Ok(f) => f,
        Err(e) => {
            return json_error("OPEN_ERROR", &e.to_string(), 500);
        }
    };

    // The request body took time to arrive; the account may have changed.
    if let Some(error) = api_scope_error(&account) {
        return error;
    }
    let open_file = crate::traffic::Reader::new(
        open_file,
        crate::traffic::Traffic {
            network: net_config.get_ref().clone(),
            account: account.clone(),
            direction: crate::traffic::Direction::Upload,
        },
    );
    let mut open_file =
        crate::workspace::content_hash::DigestReader::new(open_file).exclude_name(&filename);
    if let Err(err) = ready().await {
        return delayed(&err);
    }
    let upload_res = client
        .upload_stream(&mut open_file, file_size as usize, filename.clone())
        .await;
    let digest = open_file.finish(file_size);
    let uploaded_file = match upload_res {
        Ok(uf) => uf,
        Err(e) => {
            let message = map_error(e);
            if let Some(seconds) = crate::commands::flood::seconds(&message) {
                if let Err(err) = tg_state.record_flood_wait(&account, seconds) {
                    return delayed(&err);
                }
                return delayed(&message);
            }
            return json_error("UPLOAD_FAILED", &message, 500);
        }
    };

    let message = InputMessage::new().text("").file(uploaded_file);

    let max_retries = net_config.retry_attempts();
    let base_ms = net_config.retry_base_backoff_ms();
    let max_ms = net_config.retry_max_backoff_ms();
    let mut last_err = String::new();
    let mut sent_msg = None;

    for attempt in 0..=max_retries {
        // Never publish into a folder after the account that asked is gone.
        if let Some(error) = api_scope_error(&account) {
            return error;
        }
        if let Err(err) = ready().await {
            return delayed(&err);
        }
        match client.send_message(&peer, message.clone()).await {
            Ok(msg) => {
                if let Err(error) = crate::file_inventory::changed(&account, folder_id, &[]) {
                    return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
                }
                sent_msg = Some(msg);
                break;
            }
            Err(e) => {
                let err = map_error(e);
                log::warn!(
                    "send_message attempt {}/{}: {}",
                    attempt + 1,
                    max_retries + 1,
                    err
                );

                if let Some(seconds) = crate::commands::flood::seconds(&err) {
                    if let Err(reason) = tg_state.record_flood_wait(&account, seconds) {
                        return delayed(&reason);
                    }
                    if !respect || attempt == max_retries {
                        return delayed(&err);
                    }
                    continue;
                }

                if attempt < max_retries {
                    let wait = crate::vpn_optimizer::backoff_ms(attempt, base_ms, max_ms);
                    tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                }
                last_err = err;
            }
        }
    }

    let msg = match sent_msg {
        Some(m) => m,
        None => {
            return json_error("SEND_MESSAGE_FAILED", &last_err, 500);
        }
    };

    let response_file = ApiFile {
        is_multipart: false,
        part_count: None,
        id: i64::from(msg.id()),
        folder_id,
        document_name: filename.clone(),
        document_id: None,
        name: filename,
        size: file_size,
        mime_type: field_mime,
        created_at: api_catalog::rfc3339(msg.date().timestamp()),
        encrypted: false,
        timestamp: msg.date().timestamp(),
        is_document: true,
    };
    reservation.commit();

    crate::file_service::index_publication(&account, folder_id, &msg, digest, file_size).await;
    account_response(&account, HttpResponse::Ok().json(response_file))
}
