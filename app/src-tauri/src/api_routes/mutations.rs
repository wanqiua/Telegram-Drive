//! mutations routes and boundary mapping for the loopback REST API.
use super::*;

#[delete("/api/v1/files/{message_id}")]
pub(super) async fn api_delete_file(
    req: HttpRequest,
    path: web::Path<i64>,
    query: web::Query<FolderQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let message_id = match message_id(path.into_inner()) {
        Ok(id) => id,
        Err(error) => return *error,
    };
    let folder_id = query.folder_id;

    let (account, client) =
        match api_account_client(&cache_dirs.account_root, tg_state.get_ref()).await {
            Ok(value) => value,
            Err(error) => return json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        };

    let peer = match resolve_peer(&client, folder_id, &tg_state.peer_cache).await {
        Ok(p) => p,
        Err(e) => return json_error("PEER_ERROR", &e, 400),
    };

    if let Some(error) = api_scope_error(&account) {
        return error;
    }
    if let Some(error) =
        reject_multipart(&account, &client, &tg_state, folder_id, &[message_id]).await
    {
        return error;
    }
    match client.delete_messages(&peer, &[message_id]).await {
        Ok(_) => {
            if let Err(error) = crate::file_service::inventory::record_and_invalidate(
                &account,
                vec![crate::file_service::inventory::Change::Delete {
                    folder: folder_id,
                    message: message_id,
                }],
            )
            .await
            {
                return json_error("LOCAL_UPDATE_FAILED", &error, 500);
            }
            account_response(
                &account,
                HttpResponse::Ok().json(serde_json::json!({ "success": true })),
            )
        }
        Err(e) => json_error("DELETE_FAILED", &e.to_string(), 500),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct CopyRequest {
    folder_id: Option<i64>,
    source_folder_id: Option<i64>,
}

#[post("/api/v1/files/{message_id}/copy")]
pub(super) async fn api_copy_file(
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<CopyRequest>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let message_id = match message_id(path.into_inner()) {
        Ok(id) => id,
        Err(error) => return *error,
    };

    let (account, client) =
        match api_account_client(&cache_dirs.account_root, tg_state.get_ref()).await {
            Ok(value) => value,
            Err(error) => return json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        };
    let response = async {
        let source_folder_id = body.source_folder_id;
        let target_folder_id = body.folder_id;

        let source_peer = match resolve_peer(&client, source_folder_id, &tg_state.peer_cache).await
        {
            Ok(p) => p,
            Err(e) => return json_error("SOURCE_PEER_ERROR", &e, 400),
        };
        let target_peer = match resolve_peer(&client, target_folder_id, &tg_state.peer_cache).await
        {
            Ok(p) => p,
            Err(e) => return json_error("TARGET_PEER_ERROR", &e, 400),
        };

        // Resolve the registry state before changing Telegram. Treat an unavailable
        // registry as a hard failure so an encrypted copy can never silently lose
        // the metadata required to decrypt it.
        let source_is_encrypted = match api_registered_encrypted(
            &account,
            &client,
            tg_state.get_ref(),
            source_folder_id,
            message_id,
        )
        .await
        {
            Ok(value) => value,
            Err(e) if e == crate::multipart::presentation::UNAVAILABLE => {
                return multipart_unavailable()
            }
            Err(e) => return json_error("ENCRYPTION_REGISTRY_UNAVAILABLE", &e, 503),
        };

        if let Some(error) = api_scope_error(&account) {
            return error;
        }
        match client
            .forward_messages(&target_peer, &[message_id], &source_peer)
            .await
        {
            Ok(forwarded) => {
                if let Err(error) = crate::file_inventory::changed(&account, target_folder_id, &[])
                {
                    return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
                }
                if source_is_encrypted {
                    let new_id = forwarded
                        .first()
                        .and_then(|message| message.as_ref())
                        .map(|message| message.id());
                    let Some(new_id) = new_id else {
                        return json_error(
                            "ENCRYPTED_COPY_RECONCILIATION_REQUIRED",
                            "Telegram copied the file but did not return its new identifier",
                            500,
                        );
                    };

                    if !matches!(
                        api_registered_encrypted(
                            &account,
                            &client,
                            tg_state.get_ref(),
                            target_folder_id,
                            new_id
                        )
                        .await,
                        Ok(true)
                    ) {
                        return json_error(
                            "ENCRYPTED_COPY_RECONCILIATION_REQUIRED",
                            "Remote copy succeeded but local encryption indexing failed",
                            500,
                        );
                    }
                }
                HttpResponse::Ok().json(serde_json::json!({ "success": true }))
            }
            Err(e) => json_error("COPY_FAILED", &e.to_string(), 500),
        }
    }
    .await;
    account_response(&account, response)
}

#[derive(serde::Deserialize)]
pub(super) struct UpdateFileRequest {
    name: Option<String>,
    folder_id: Option<i64>,
    source_folder_id: Option<i64>,
}

#[patch("/api/v1/files/{message_id}")]
pub(super) async fn api_update_file(
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<UpdateFileRequest>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
    database: web::Data<crate::db::DbConnection>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let message_id = match message_id(path.into_inner()) {
        Ok(id) => id,
        Err(error) => return *error,
    };

    let (account, client) =
        match api_account_client(&cache_dirs.account_root, tg_state.get_ref()).await {
            Ok(value) => value,
            Err(error) => return json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        };
    let response = async {
        // Reconcile the two mutation scopes even if a remote reply is uncertain.
        if let Err(error) =
            crate::file_inventory::changed(&account, body.source_folder_id, &[message_id])
        {
            return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
        }
        if let Some(target) = body.folder_id {
            if let Err(error) = crate::file_inventory::changed(&account, Some(target), &[]) {
                return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
            }
        }
        if body.name.is_none() && body.folder_id.is_none() {
            return json_error("INVALID_UPDATE", "Provide a name or target folder ID", 400);
        }

        if body.name.as_ref().is_some_and(|name| {
            crate::multipart::classify(name, name) != crate::multipart::Kind::Ordinary
        }) {
            return multipart_unavailable();
        }
        if let Some(error) = reject_multipart(
            &account,
            &client,
            &tg_state,
            body.source_folder_id,
            &[message_id],
        )
        .await
        {
            return error;
        }

        // Rename first — edits the original message's caption so the
        // updated name is carried over if a move (forward) follows.
        if let Some(ref new_name) = body.name {
            let rename_peer =
                match resolve_peer(&client, body.source_folder_id, &tg_state.peer_cache).await {
                    Ok(p) => p,
                    Err(e) => return json_error("PEER_ERROR", &e, 400),
                };

            // Verify the message exists before attempting to edit it.
            // This avoids a cryptic MESSAGE_ID_INVALID RPC error when the message
            // was moved or deleted since the file list was loaded.
            let messages =
                match crate::file_service::mutation_messages(&client, &rename_peer, &[message_id])
                    .await
                {
                    Ok(msgs) => msgs,
                    Err(e) => {
                        return json_error(
                            "FETCH_ERROR",
                            &format!("Failed to fetch message for rename: {}", e),
                            500,
                        )
                    }
                };
            let Some(message) = messages.first().and_then(Option::as_ref) else {
                return json_error("MESSAGE_NOT_FOUND", "Refresh the source folder", 404);
            };
            // A protected marker suffices to refuse even a corrupt envelope. No
            // plaintext caption may be sent by a combined rename/move request.
            if let Some(media) = message.media() {
                use crate::crypto::policy::{ensure_plaintext_media, PlaintextError, PlaintextUse};
                match ensure_plaintext_media(
                    &account,
                    &client,
                    body.source_folder_id,
                    message_id,
                    &media,
                    message.text(),
                    PlaintextUse::Preview,
                )
                .await
                {
                    Ok(()) => {}
                    Err(PlaintextError::Protected(_)) => {
                        return json_error(
                            "ENCRYPTED_UPDATE_UNAVAILABLE",
                            "Encrypted names can only be changed locally in the unlocked app",
                            409,
                        )
                    }
                    Err(PlaintextError::Unknown(error)) => {
                        return json_error("ENCRYPTION_STATE_UNKNOWN", &error, 503)
                    }
                }
            }

            let input_peer = match peer_to_input_peer(&rename_peer) {
                Ok(ip) => ip,
                Err(e) => return json_error("PEER_CONVERT_ERROR", &e, 400),
            };

            if let Some(error) = api_scope_error(&account) {
                return error;
            }
            if let Err(e) = client
                .invoke(&tl::functions::messages::EditMessage {
                    peer: input_peer,
                    id: message_id,
                    no_webpage: false,
                    invert_media: false,
                    message: Some(new_name.clone()),
                    media: None,
                    reply_markup: None,
                    entities: None,
                    schedule_date: None,
                    quick_reply_shortcut_id: None,
                    schedule_repeat_period: None,
                })
                .await
            {
                return json_error("RENAME_FAILED", &e.to_string(), 500);
            }
            if let Err(error) = crate::file_service::inventory::record_and_invalidate(
                &account,
                vec![crate::file_service::inventory::Change::Rename {
                    folder: body.source_folder_id,
                    message: message_id,
                    name: new_name.clone(),
                }],
            )
            .await
            {
                return json_error("LOCAL_UPDATE_FAILED", &error, 500);
            }
        }

        if let Some(target_folder_id) = body.folder_id {
            let source_folder_id = body.source_folder_id;
            if source_folder_id != body.folder_id {
                if let Err(error) = move_files(
                    &account,
                    &client,
                    tg_state.get_ref(),
                    database.get_ref(),
                    source_folder_id,
                    Some(target_folder_id),
                    &[message_id],
                )
                .await
                {
                    return move_failure(error);
                }
                let source_folder_key = source_folder_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "home".to_string());
                spawn_cache_cleanup(
                    account.clone(),
                    cache_dirs.thumbnail_dir.clone(),
                    cache_dirs.preview_dir.clone(),
                    vec![message_id],
                    source_folder_key,
                );
            }
        }

        HttpResponse::Ok().json(serde_json::json!({ "success": true }))
    }
    .await;
    account_response(&account, response)
}
