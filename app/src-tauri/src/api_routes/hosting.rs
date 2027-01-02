//! hosting routes and boundary mapping for the loopback REST API.
use super::*;

/// Everything the REST API server shares with the application.
pub struct ApiServerParts {
    pub telegram: Arc<TelegramState>,
    pub key_hash: Option<String>,
    pub cache_dirs: CacheDirs,
    pub bandwidth: Arc<BandwidthManager>,
    pub network: Arc<NetworkConfig>,
    pub database: crate::db::DbConnection,
}

/// Serve the REST API on an already bound loopback listener.
pub fn serve(
    listener: std::net::TcpListener,
    parts: ApiServerParts,
) -> std::io::Result<actix_web::dev::Server> {
    let bound_port = listener.local_addr()?.port();
    let telegram = web::Data::new(parts.telegram);
    let api_state = web::Data::new(ApiState {
        key_hash: parts.key_hash,
        upload_batches: std::sync::Mutex::new(HashMap::new()),
    });
    let cache_dirs = web::Data::new(parts.cache_dirs);
    let bandwidth = web::Data::new(parts.bandwidth);
    let network = web::Data::new(parts.network);
    let database = web::Data::new(parts.database);
    Ok(actix_web::HttpServer::new(move || {
        let cors = actix_cors::Cors::default()
            .allowed_origin_fn(|origin, _req_head| {
                crate::local_cors::is_allowed_origin_header(origin)
            })
            .allow_any_method()
            .allow_any_header()
            .expose_headers(["x-inventory-complete"]);
        actix_web::App::new()
            // The key is checked before a request body, query or path is
            // parsed, so an unauthenticated caller learns nothing from how
            // its input was rejected. Handlers check it again.
            .wrap_fn(|request, service| {
                use actix_web::dev::Service;
                let public = matches!(request.path(), "/api/v1/health" | "/api/v1/openapi.json");
                let refusal = if public {
                    None
                } else {
                    match request.app_data::<web::Data<ApiState>>() {
                        Some(state) => check_auth(request.request(), state)
                            .err()
                            .map(|response| *response),
                        None => Some(json_error("UNAUTHORIZED", "Invalid API key", 401)),
                    }
                };
                match refusal {
                    Some(response) => futures::future::Either::Left(std::future::ready(Ok(
                        request.into_response(response),
                    ))),
                    None => {
                        let response = service.call(request);
                        futures::future::Either::Right(async move {
                            response
                                .await
                                .map(|response| response.map_into_boxed_body())
                        })
                    }
                }
            })
            // Preflight requests carry no key; CORS answers them first.
            .wrap(cors)
            .wrap_fn(move |req, srv| crate::local_cors::guard_host(req, srv, bound_port))
            // Malformed input is reported in the same shape as every other error.
            .app_data(web::JsonConfig::default().error_handler(|error, _| {
                let response = json_error("INVALID_BODY", &error.to_string(), 400);
                actix_web::error::InternalError::from_response(error, response).into()
            }))
            .app_data(web::QueryConfig::default().error_handler(|error, _| {
                let response = json_error("INVALID_QUERY", &error.to_string(), 400);
                actix_web::error::InternalError::from_response(error, response).into()
            }))
            .app_data(web::PathConfig::default().error_handler(|error, _| {
                let response = json_error("NOT_FOUND", "No such resource", 404);
                actix_web::error::InternalError::from_response(error, response).into()
            }))
            .app_data(telegram.clone())
            .app_data(api_state.clone())
            .app_data(cache_dirs.clone())
            .app_data(bandwidth.clone())
            .app_data(network.clone())
            .app_data(database.clone())
            .configure(configure_api)
    })
    .listen(listener)?
    .run())
}

/// Register all API routes on the Actix App
pub fn configure_api(cfg: &mut web::ServiceConfig) {
    // Fixed paths are registered before the patterns that would capture them:
    // `/files/search` is not a file identifier.
    cfg.service(api_health)
        .service(api_openapi)
        .service(api_list_files)
        .service(api_search_files)
        .service(api_get_file)
        .service(api_download_file)
        .service(api_bulk_files)
        .service(api_delete_file)
        .service(api_copy_file)
        .service(api_update_file)
        .service(api_begin_upload_batch)
        .service(api_upload_file)
        .service(api_list_folders)
        .service(api_create_folder)
        .service(api_rename_folder)
        .service(api_delete_folder)
        .service(api_storage_stats)
        .service(api_storage_duplicates)
        .service(api_empty_folders)
        .service(api_get_file_thumbnail)
        .service(api_media_info);
}
