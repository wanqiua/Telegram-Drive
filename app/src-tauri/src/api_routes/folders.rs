//! folders routes and boundary mapping for the loopback REST API.
use super::*;

#[get("/api/v1/folders")]
pub(super) async fn api_list_folders(
    req: HttpRequest,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let (account, client) = match api_session(&cache_dirs.account_root, tg_state.get_ref()).await {
        Ok(session) => session,
        Err(error) => return error,
    };
    match api_catalog::discover_folders(&account, &client, tg_state.get_ref()).await {
        Ok(folders) => account_response(&account, HttpResponse::Ok().json(folders)),
        Err(error) => catalog_error(error),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct CreateFolderRequest {
    name: String,
}

#[post("/api/v1/folders")]
pub(super) async fn api_create_folder(
    req: HttpRequest,
    body: web::Json<CreateFolderRequest>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }

    let (account, client) = match api_session(&cache_dirs.account_root, tg_state.get_ref()).await {
        Ok(session) => session,
        Err(error) => return error,
    };
    if let Some(error) = api_scope_error(&account) {
        return error;
    }
    let response = match create_folder_inner(&body.name, &client, &tg_state.peer_cache).await {
        Ok(folder) => HttpResponse::Ok().json(folder),
        Err(e) => json_error("CREATE_FOLDER_FAILED", &e, 500),
    };
    if let Err(error) = crate::file_service::inventory::folders_changed(&account) {
        return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
    }
    account_response(&account, response)
}

#[derive(serde::Deserialize)]
pub(super) struct RenameFolderRequest {
    name: String,
}

#[patch("/api/v1/folders/{folder_id}")]
pub(super) async fn api_rename_folder(
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<RenameFolderRequest>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let folder_id = path.into_inner();

    let (account, client) = match api_session(&cache_dirs.account_root, tg_state.get_ref()).await {
        Ok(session) => session,
        Err(error) => return error,
    };
    if let Some(error) = api_scope_error(&account) {
        return error;
    }
    let response =
        match rename_folder_inner(folder_id, &body.name, &client, &tg_state.peer_cache).await {
            Ok(_) => HttpResponse::Ok().json(serde_json::json!({ "success": true })),
            Err(e) => json_error("RENAME_FOLDER_FAILED", &e, 500),
        };
    if let Err(error) = crate::file_service::inventory::folders_changed(&account) {
        return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
    }
    account_response(&account, response)
}

#[delete("/api/v1/folders/{folder_id}")]
pub(super) async fn api_delete_folder(
    req: HttpRequest,
    path: web::Path<i64>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let folder_id = path.into_inner();

    let (account, client) = match api_session(&cache_dirs.account_root, tg_state.get_ref()).await {
        Ok(session) => session,
        Err(error) => return error,
    };
    // Checked again immediately before the folder is removed.
    if let Some(error) = api_scope_error(&account) {
        return error;
    }
    let response = match delete_folder_inner(folder_id, &client, &tg_state.peer_cache).await {
        Ok(_) => HttpResponse::Ok().json(serde_json::json!({ "success": true })),
        Err(e) => json_error("DELETE_FOLDER_FAILED", &e, 500),
    };
    if let Err(error) = crate::file_service::inventory::folders_changed(&account) {
        return json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409);
    }
    account_response(&account, response)
}
