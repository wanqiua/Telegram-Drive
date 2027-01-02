//! listing routes and boundary mapping for the loopback REST API.
use super::*;

#[derive(serde::Deserialize, Clone)]
pub(super) struct FilesQuery {
    folder_id: Option<String>,
    page: Option<u32>,
    limit: Option<u32>,
    search: Option<String>,
    offset_id: Option<i64>,
    sort: Option<String>,
    order: Option<String>,
    mime_type: Option<String>,
    created_after: Option<String>,
    created_before: Option<String>,
    size_min: Option<u64>,
    size_max: Option<u64>,
    fields: Option<String>,
    refresh: Option<bool>,
}

#[derive(serde::Deserialize)]
pub(super) struct RefreshQuery {
    pub(super) refresh: Option<bool>,
}

#[derive(Serialize)]
pub(super) struct FilesResponse {
    data: Vec<serde_json::Value>,
    files: Vec<serde_json::Value>, // For backwards compatibility
    page: u32,
    limit: u32,
    total: usize,
    /// False when a folder holds more files than one listing covers.
    complete: bool,
    pagination: PaginationInfo,
}

#[derive(Serialize)]
pub(super) struct PaginationInfo {
    page: u32,
    limit: u32,
    total: usize,
    total_pages: u32,
    has_next: bool,
    has_prev: bool,
}

/// One file as JSON, limited to the requested fields when any were named.
pub(super) fn project_file(file: &ApiFile, fields: Option<&[String]>) -> serde_json::Value {
    let mut value = serde_json::to_value(file).unwrap_or_default();
    if let (Some(fields), Some(map)) = (fields, value.as_object_mut()) {
        map.retain(|key, _| fields.iter().any(|field| field == key));
    }
    value
}

#[get("/api/v1/files")]
pub(super) async fn api_list_files(
    req: HttpRequest,
    query: web::Query<FilesQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let scope = match folder_scope(query.folder_id.as_deref()) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };
    let created_after = match time_bound(query.created_after.as_deref(), "created_after") {
        Ok(bound) => bound,
        Err(error) => return *error,
    };
    let created_before = match time_bound(query.created_before.as_deref(), "created_before") {
        Ok(bound) => bound,
        Err(error) => return *error,
    };

    let account = match api_account(&cache_dirs.account_root) {
        Ok(account) => account,
        Err(error) => return *error,
    };
    if query.refresh == Some(true) {
        api_catalog::invalidate(account.owner);
    }
    let (files, complete) = match api_catalog::files(&account, tg_state.get_ref(), scope).await {
        Ok(listing) => listing,
        Err(error) => return catalog_error(error),
    };

    let search = query.search.as_ref().map(|search| search.to_lowercase());
    let mime_type = query.mime_type.as_ref().map(|mime| mime.to_lowercase());
    let mut filtered: Vec<ApiFile> = files
        .into_iter()
        .filter(|file| {
            search
                .as_ref()
                .is_none_or(|search| file.name.to_lowercase().contains(search))
                && mime_type.as_ref().is_none_or(|wanted| {
                    file.mime_type
                        .as_ref()
                        .is_some_and(|mime| mime.to_lowercase().contains(wanted))
                })
                && query.size_min.is_none_or(|minimum| file.size >= minimum)
                && query.size_max.is_none_or(|maximum| file.size <= maximum)
                && created_after.is_none_or(|after| file.timestamp >= after)
                && created_before.is_none_or(|before| file.timestamp <= before)
                // Files older than a known one, for cursor-style clients.
                && query.offset_id.is_none_or(|offset| file.id < offset)
        })
        .collect();

    let sort_field = query.sort.as_deref().unwrap_or("created_at");
    let descending = query
        .order
        .as_deref()
        .is_some_and(|order| order.eq_ignore_ascii_case("desc"));
    filtered.sort_by(|a, b| {
        let ordering = match sort_field {
            "name" => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            "size" => a.size.cmp(&b.size),
            _ => a.timestamp.cmp(&b.timestamp),
        };
        let ordering = if descending {
            ordering.reverse()
        } else {
            ordering
        };
        // Equal keys keep one order, so pages never repeat or skip a file.
        ordering.then_with(|| (a.folder_id, a.id).cmp(&(b.folder_id, b.id)))
    });

    let page = query.page.unwrap_or(1).max(1);
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let total = filtered.len();
    let total_pages = u32::try_from(total.div_ceil(limit as usize)).unwrap_or(u32::MAX);
    let start = (page as usize - 1).saturating_mul(limit as usize);

    let fields: Option<Vec<String>> = query.fields.as_ref().map(|fields| {
        fields
            .split(',')
            .map(|field| field.trim().to_string())
            .collect()
    });
    let data: Vec<serde_json::Value> = filtered
        .iter()
        .skip(start)
        .take(limit as usize)
        .map(|file| project_file(file, fields.as_deref()))
        .collect();

    account_response(
        &account,
        HttpResponse::Ok().json(FilesResponse {
            files: data.clone(),
            data,
            page,
            limit,
            total,
            complete,
            pagination: PaginationInfo {
                page,
                limit,
                total,
                total_pages,
                has_next: page < total_pages,
                has_prev: page > 1,
            },
        }),
    )
}

#[derive(serde::Deserialize)]
pub(super) struct FolderQuery {
    pub(super) folder_id: Option<i64>,
}

#[get("/api/v1/files/{message_id}")]
pub(super) async fn api_get_file(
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
    let (account, client) = match api_session(&cache_dirs.account_root, tg_state.get_ref()).await {
        Ok(session) => session,
        Err(error) => return error,
    };
    let response = async {
        let peer = match resolve_peer(&client, query.folder_id, &tg_state.peer_cache).await {
            Ok(p) => p,
            Err(e) => return json_error("PEER_ERROR", &e, 400),
        };
        match crate::file_service::mutation_messages(&client, &peer, &[message_id]).await {
            Ok(messages) => {
                if let Some(message) = messages.into_iter().flatten().next() {
                    if let Some(file) =
                        api_catalog::logical_file(&account, &client, &message, query.folder_id)
                            .await
                    {
                        return HttpResponse::Ok().json(file);
                    }
                }
                json_error("NOT_FOUND", "File not found", 404)
            }
            Err(e) => json_error("FETCH_ERROR", &format!("Failed to fetch file: {}", e), 500),
        }
    }
    .await;
    account_response(&account, response)
}

#[get("/api/v1/files/{message_id}/download")]
pub(super) async fn api_download_file(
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

    let peer = match resolve_peer(&client, query.folder_id, &tg_state.peer_cache).await {
        Ok(p) => p,
        Err(e) => return json_error("PEER_ERROR", &e, 400),
    };

    match crate::file_service::mutation_messages(&client, &peer, &[message_id]).await {
        Ok(messages) => {
            if let Some(Some(msg)) = messages.first() {
            if let Some(media) = msg.media() {
                if let Some(error) = api_protected_response(
                    &account,
                    &client,
                    query.folder_id,
                    message_id,
                    &media,
                    msg.text(),
                    "Encrypted API downloads require a scoped decryption credential and are disabled",
                ).await { return error; }
                    let mime = match &media {
                        Media::Document(d) => d
                            .mime_type()
                            .unwrap_or("application/octet-stream")
                            .to_string(),
                        _ => "application/octet-stream".to_string(),
                    };
                    let filename = match &media {
                        Media::Document(d) => d.name().to_string(),
                        Media::Photo(_) => "Photo.jpg".to_string(),
                        _ => "download".to_string(),
                    };

                    return crate::server::build_media_response_guarded(
                        &client,
                        &media,
                        &req,
                        &mime,
                        Some(&filename),
                        crate::server::StreamingExtras {
                            bandwidth:req.app_data::<web::Data<Arc<crate::bandwidth::BandwidthManager>>>().expect("Shared bandwidth accounting").get_ref().clone(),
                            network:req.app_data::<web::Data<Arc<crate::vpn_optimizer::NetworkConfig>>>().expect("Shared network state").get_ref().clone(),
                            extra_headers: vec![],
                            log_label: "API download",
                        },
                        Some(account.clone()),
                    );
                }
            }
            json_error("NOT_FOUND", "File not found", 404)
        }
        Err(e) => json_error("FETCH_ERROR", &format!("Failed to fetch file: {}", e), 500),
    }
    }.await;
    account_response(&account, response)
}

#[derive(serde::Deserialize)]
pub(super) struct SearchQuery {
    q: Option<String>,
    folder_id: Option<String>,
    refresh: Option<bool>,
}

#[get("/api/v1/files/search")]
pub(super) async fn api_search_files(
    req: HttpRequest,
    query: web::Query<SearchQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let search = match query.q.as_deref().map(str::trim) {
        Some(q) if !q.is_empty() => q.to_lowercase(),
        _ => {
            return json_error(
                "INVALID_QUERY",
                "Search query parameter 'q' is required and cannot be empty",
                400,
            )
        }
    };
    let scope = match folder_scope(query.folder_id.as_deref()) {
        Ok(scope) => scope,
        Err(error) => return *error,
    };

    let account = match api_account(&cache_dirs.account_root) {
        Ok(account) => account,
        Err(error) => return *error,
    };
    if query.refresh == Some(true) {
        api_catalog::invalidate(account.owner);
    }
    let (files, complete) = match api_catalog::files(&account, tg_state.get_ref(), scope).await {
        Ok(listing) => listing,
        Err(error) => return catalog_error(error),
    };
    let matching: Vec<ApiFile> = files
        .into_iter()
        .filter(|file| file.name.to_lowercase().contains(&search))
        .collect();

    inventory_array(&account, complete, matching)
}
