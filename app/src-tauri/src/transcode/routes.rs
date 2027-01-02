//! Authenticated HLS playlist and segment HTTP routes.
use super::*;

use crate::server::StreamTokenData;

#[derive(serde::Deserialize)]
pub(super) struct HlsQuery {
    pub(super) token: Option<String>,
}

pub(super) fn playlist_with_stream_token(playlist: &str, token: &str) -> String {
    let mut authenticated = String::with_capacity(playlist.len() + token.len() * 4);
    for line in playlist.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.contains("token=") {
            authenticated.push_str(line);
        } else {
            authenticated.push_str(line);
            authenticated.push(if line.contains('?') { '&' } else { '?' });
            authenticated.push_str("token=");
            authenticated.push_str(token);
        }
        authenticated.push('\n');
    }
    authenticated
}

/// Serve an HLS playlist (.m3u8) or segment (.ts).
pub(super) async fn serve_hls_file(
    _req: HttpRequest,
    file_key: &str,
    quality: &str,
    segment: Option<&str>,
    query: &HlsQuery,
    manager: &TranscodeManager,
    token_data: &StreamTokenData,
) -> impl Responder {
    let Some(token) = query.token.as_deref().filter(|t| token_data.accepts(t)) else {
        return HttpResponse::Forbidden().body("Invalid or missing stream token");
    };

    let account = match manager.playback_account(file_key).await {
        Ok(account) => account,
        Err(code) if code == crate::error_codes::ENCRYPTED_PREVIEW_UNAVAILABLE => {
            return HttpResponse::Forbidden().body(code)
        }
        Err(_) => return HttpResponse::Forbidden().body("Account changed"),
    };
    if !token_data.accepts(token) {
        return HttpResponse::Forbidden().body("Account changed");
    }
    // Validate path
    let file_path = match manager.validate_hls_path(file_key, quality, segment) {
        Some(p) => p,
        None => return HttpResponse::NotFound().body("File not found"),
    };

    if !file_path.exists() {
        return HttpResponse::NotFound().body("File not found");
    }

    // Determine MIME type
    let is_playlist = file_path.extension().map(|e| e == "m3u8").unwrap_or(false);
    let mime = if is_playlist {
        "application/vnd.apple.mpegurl"
    } else if file_path.extension().map(|e| e == "ts").unwrap_or(false) {
        "video/mp2t"
    } else {
        "application/octet-stream"
    };

    match std::fs::read(&file_path) {
        Ok(data) => {
            if account.validate().is_err() {
                return HttpResponse::Forbidden().body("Account changed");
            }
            let body = if is_playlist {
                match String::from_utf8(data) {
                    Ok(playlist) => playlist_with_stream_token(&playlist, token).into_bytes(),
                    Err(error) => {
                        log::error!(
                            "Transcode: Invalid UTF-8 HLS playlist {:?}: {}",
                            file_path,
                            error
                        );
                        return HttpResponse::InternalServerError().body("Invalid HLS playlist");
                    }
                }
            } else {
                data
            };
            let mut resp = HttpResponse::Ok()
                .content_type(mime)
                .insert_header(("Accept-Ranges", "bytes"))
                .body(body);

            // A session switch must re-authorize every cached media response.
            resp.headers_mut().insert(
                actix_web::http::header::CACHE_CONTROL,
                actix_web::http::header::HeaderValue::from_static("private, no-store"),
            );

            resp
        }
        Err(e) => {
            log::error!("Transcode: Failed to read HLS file {:?}: {}", file_path, e);
            HttpResponse::InternalServerError().body("Failed to read file")
        }
    }
}

/// GET /hls/{file_key}/master.m3u8
#[actix_web::get("/hls/{file_key}/master.m3u8")]
pub(super) async fn hls_master_playlist(
    _req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<HlsQuery>,
    manager: web::Data<Arc<TranscodeManager>>,
    token_data: web::Data<StreamTokenData>,
) -> impl Responder {
    let file_key = path.into_inner();

    let Some(token) = query.token.as_deref().filter(|t| token_data.accepts(t)) else {
        return HttpResponse::Forbidden().body("Invalid or missing stream token");
    };

    let account = match manager.playback_account(&file_key).await {
        Ok(account) => account,
        Err(code) if code == crate::error_codes::ENCRYPTED_PREVIEW_UNAVAILABLE => {
            return HttpResponse::Forbidden().body(code)
        }
        Err(_) => return HttpResponse::Forbidden().body("Account changed"),
    };
    if !token_data.accepts(token) {
        return HttpResponse::Forbidden().body("Account changed");
    }
    // Build master playlist from available variants
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:3\n");

    for preset in QUALITY_PRESETS {
        let hls_dir = manager.hls_output_dir(&file_key, preset.label);
        if validate_hls_output(&hls_dir).is_ok() {
            let bandwidth = estimate_bandwidth(&hls_dir).unwrap_or(preset.video_bitrate_k * 1000);
            let width = preset.height * 16 / 9;
            playlist.push_str(&format!(
                "#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{}\n{}/index.m3u8\n",
                bandwidth, width, preset.height, preset.label
            ));
        }
    }

    if playlist.lines().count() <= 2 {
        return HttpResponse::NotFound().body("No HLS variants available");
    }

    if account.validate().is_err() {
        return HttpResponse::Forbidden().body("Account changed");
    }
    HttpResponse::Ok()
        .content_type("application/vnd.apple.mpegurl")
        .insert_header(("Cache-Control", "private, no-store"))
        .body(playlist_with_stream_token(&playlist, token))
}

/// GET /hls/{file_key}/{quality}/index.m3u8
#[actix_web::get("/hls/{file_key}/{quality}/index.m3u8")]
pub(super) async fn hls_playlist(
    req: HttpRequest,
    path: web::Path<(String, String)>,
    query: web::Query<HlsQuery>,
    manager: web::Data<Arc<TranscodeManager>>,
    token_data: web::Data<StreamTokenData>,
) -> impl Responder {
    let (file_key, quality) = path.into_inner();
    serve_hls_file(
        req,
        &file_key,
        &quality,
        None,
        &query,
        &manager,
        &token_data,
    )
    .await
}

/// GET /hls/{file_key}/{quality}/{segment}
#[actix_web::get("/hls/{file_key}/{quality}/{segment}")]
pub(super) async fn hls_segment(
    req: HttpRequest,
    path: web::Path<(String, String, String)>,
    query: web::Query<HlsQuery>,
    manager: web::Data<Arc<TranscodeManager>>,
    token_data: web::Data<StreamTokenData>,
) -> impl Responder {
    let (file_key, quality, segment) = path.into_inner();
    serve_hls_file(
        req,
        &file_key,
        &quality,
        Some(&segment),
        &query,
        &manager,
        &token_data,
    )
    .await
}

/// Register HLS routes on an Actix ServiceConfig.
pub fn configure_hls_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(hls_master_playlist)
        .service(hls_playlist)
        .service(hls_segment);
}
