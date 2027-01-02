//! health routes and boundary mapping for the loopback REST API.
use super::*;

#[derive(Serialize)]
pub(super) struct HealthResponse {
    status: String,
    version: String,
}

#[get("/api/v1/health")]
pub(super) async fn api_health() -> impl Responder {
    HttpResponse::Ok().json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

/// The machine-readable contract for every route below.
pub const OPENAPI_DOCUMENT: &str = include_str!("../../api/openapi-v1.json");

#[get("/api/v1/openapi.json")]
pub(super) async fn api_openapi() -> impl Responder {
    HttpResponse::Ok()
        .content_type("application/json")
        .body(OPENAPI_DOCUMENT)
}
