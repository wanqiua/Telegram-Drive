//! media routes and boundary mapping for the loopback REST API.
use super::*;

#[get("/api/v1/files/{message_id}/thumbnail")]
pub(super) async fn api_get_file_thumbnail(
    req: HttpRequest,
    path: web::Path<i64>,
    query: web::Query<FolderQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
    transport: (
        web::Data<Arc<BandwidthManager>>,
        web::Data<Arc<NetworkConfig>>,
    ),
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let message = match message_id(path.into_inner()) {
        Ok(id) => id,
        Err(e) => return *e,
    };
    let account = match api_account(&cache_dirs.account_root) {
        Ok(a) => a,
        Err(e) => return *e,
    };
    let cache = match cache_dirs.preview_dir.parent() {
        Some(p) => p.to_path_buf(),
        None => return json_error("STORAGE_UNAVAILABLE", "Preview storage unavailable", 503),
    };
    let response = match crate::workspace::assets::remote_thumbnail_at(
        cache,
        account.clone(),
        tg_state.get_ref().clone(),
        (transport.0.get_ref().clone(), transport.1.get_ref().clone()),
        query.folder_id,
        message,
    )
    .await
    {
        Ok(path) => match tokio::fs::read(path).await {
            Ok(bytes) => HttpResponse::Ok().content_type("image/jpeg").body(bytes),
            Err(e) => json_error("STORAGE_UNAVAILABLE", &e.to_string(), 503),
        },
        Err(e) if e == crate::multipart::presentation::UNAVAILABLE => multipart_unavailable(),
        Err(e) if e.starts_with("ENCRYPTED") => {
            json_error(crate::error_codes::ENCRYPTED_PREVIEW_UNAVAILABLE, &e, 403)
        }
        Err(e) if e.starts_with("FILE_NOT_FOUND") || e.starts_with("THUMBNAIL_UNAVAILABLE") => {
            json_error("NOT_FOUND", &e, 404)
        }
        Err(e) => json_error("THUMBNAIL_UNAVAILABLE", &e, 503),
    };
    account_response(&account, response)
}

#[derive(Serialize)]
pub(super) struct MediaInfoResponse {
    duration_secs: Option<f64>,
    width: Option<i32>,
    height: Option<i32>,
    audio_title: Option<String>,
    audio_performer: Option<String>,
}

#[get("/api/v1/files/{message_id}/media-info")]
pub(super) async fn api_media_info(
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

    let (account, client) =
        match api_account_client(&cache_dirs.account_root, tg_state.get_ref()).await {
            Ok(value) => value,
            Err(error) => return json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        };
    let response = async {
        let folder_id = query.folder_id;

        let peer = match resolve_peer(&client, folder_id, &tg_state.peer_cache).await {
            Ok(p) => p,
            Err(e) => return json_error("PEER_ERROR", &e, 400),
        };

        let messages =
            match crate::file_service::mutation_messages(&client, &peer, &[message_id]).await {
                Ok(msgs) => msgs,
                Err(e) => return json_error("GET_MESSAGE_ERROR", &e.to_string(), 500),
            };

        let msg = match messages.into_iter().flatten().next() {
            Some(m) => m,
            None => return json_error("NOT_FOUND", "File message not found", 404),
        };

        let media = match msg.media() {
            Some(m) => m,
            None => return json_error("NO_MEDIA", "Message has no media", 400),
        };
        if let Some(error) = api_protected_response(
            &account,
            &client,
            folder_id,
            message_id,
            &media,
            msg.text(),
            "Encrypted media metadata is not exposed by the local API",
        )
        .await
        {
            return error;
        }

        let mut info = MediaInfoResponse {
            duration_secs: None,
            width: None,
            height: None,
            audio_title: None,
            audio_performer: None,
        };

        if let Media::Document(d) = media {
            if let Some(tl::enums::Document::Document(doc)) = &d.raw.document {
                for attr in &doc.attributes {
                    match attr {
                        tl::enums::DocumentAttribute::Video(v) => {
                            info.duration_secs = Some(v.duration);
                            info.width = Some(v.w);
                            info.height = Some(v.h);
                        }
                        tl::enums::DocumentAttribute::Audio(a) => {
                            info.duration_secs = Some(a.duration as f64);
                            info.audio_title = a.title.clone();
                            info.audio_performer = a.performer.clone();
                        }
                        _ => {}
                    }
                }
            }
        }

        HttpResponse::Ok().json(info)
    }
    .await;
    account_response(&account, response)
}
