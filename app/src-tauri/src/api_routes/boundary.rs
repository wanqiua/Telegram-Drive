//! boundary routes and boundary mapping for the loopback REST API.
use super::*;

pub(super) const MAX_MULTIPART_METADATA_BYTES: usize = 128;
pub(super) const MAX_UPLOAD_FILENAME_CHARS: usize = 255;

pub(super) fn sanitise_upload_filename(value: &str) -> String {
    let basename = value.rsplit(['/', '\\']).next().unwrap_or(value).trim();
    let cleaned: String = basename
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_UPLOAD_FILENAME_CHARS)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_string()
    } else {
        cleaned
    }
}

/// Shared state for the API server — holds the key hash for auth checks
pub struct ApiState {
    pub key_hash: Option<String>,
    pub(super) upload_batches: std::sync::Mutex<HashMap<String, UploadBatch>>,
}

pub(super) struct UploadBatch {
    pub(super) account: AccountGuard,
    pub(super) issued: std::time::Instant,
}

pub(super) const UPLOAD_BATCH_LIFETIME: std::time::Duration =
    std::time::Duration::from_secs(24 * 60 * 60);

pub(super) fn upload_batch_account(
    req: &HttpRequest,
    state: &ApiState,
    root: &std::path::Path,
) -> Result<AccountGuard, Box<HttpResponse>> {
    let current = api_account(root)?;
    let Some(raw) = req.headers().get("X-Upload-Batch") else {
        return Ok(current);
    };
    let token = raw
        .to_str()
        .ok()
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()));
    let batches = state
        .upload_batches
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let bound = token.and_then(|token| batches.get(token)).filter(|batch| {
        batch.issued.elapsed() < UPLOAD_BATCH_LIFETIME && batch.account.same_session(&current)
    });
    let Some(bound) = bound else {
        return Err(Box::new(json_error(
            crate::error_codes::ACCOUNT_CHANGED,
            "Upload batch expired or its account changed. Review confirmed uploads before starting another batch.",
            409,
        )));
    };
    bound
        .account
        .validate()
        .map_err(|error| Box::new(json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409)))?;
    Ok(bound.account.clone())
}

/// Cache directory paths used by the API server for cleanup operations.
/// The thumbnail and preview caches live on disk and can become stale
/// when files are moved (forwarded → new message IDs).
pub struct CacheDirs {
    pub account_root: std::path::PathBuf,
    pub thumbnail_dir: std::path::PathBuf,
    pub preview_dir: std::path::PathBuf,
}

#[derive(Serialize)]
pub(super) struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
pub(super) struct ErrorDetail {
    code: String,
    message: String,
}

pub(super) fn json_error(code: &str, message: &str, status: u16) -> HttpResponse {
    let body = ErrorBody {
        error: ErrorDetail {
            code: code.to_string(),
            message: message.to_string(),
        },
    };
    HttpResponse::build(actix_web::http::StatusCode::from_u16(status).unwrap()).json(body)
}

pub(super) fn move_failure(error: MoveFailure) -> HttpResponse {
    let status = match error.code {
        "PEER_ERROR" | "INVALID_FILE_IDS" => 400,
        "MESSAGE_NOT_FOUND" => 404,
        "ENCRYPTION_STATE_UNKNOWN" => 503,
        "MOVE_COPY_INCOMPLETE" | "FETCH_ERROR" => 502,
        _ => 500,
    };
    json_error(error.code, &error.message, status)
}

pub(super) fn multipart_unavailable() -> HttpResponse {
    json_error(
        crate::multipart::presentation::UNAVAILABLE,
        "Use the desktop app for multipart files",
        409,
    )
}

/// Check a whole mutation against current remote identities before changing
/// any source, destination or caption. Cached listings are not authority.
pub(super) async fn reject_multipart(
    account: &crate::workspace::AccountGuard,
    client: &grammers_client::Client,
    state: &TelegramState,
    folder: Option<i64>,
    ids: &[i32],
) -> Option<HttpResponse> {
    let peer = match resolve_peer(client, folder, &state.peer_cache).await {
        Ok(peer) => peer,
        Err(e) => return Some(json_error("PEER_ERROR", &e, 400)),
    };
    for batch in ids.chunks(100) {
        let messages = match crate::file_service::mutation_messages(client, &peer, batch).await {
            Ok(messages) => messages,
            Err(e) => return Some(json_error("FETCH_ERROR", &e, 503)),
        };
        if let Some(error) = api_scope_error(account) {
            return Some(error);
        }
        if messages.len() != batch.len() {
            return Some(json_error(
                "FETCH_ERROR",
                "Incomplete Telegram response",
                503,
            ));
        }
        for (expected, message) in batch.iter().zip(messages) {
            let Some(m) = message.filter(|row| row.id() == *expected) else {
                return Some(json_error(
                    "MESSAGE_NOT_FOUND",
                    "Refresh the source folder",
                    404,
                ));
            };
            if crate::multipart::kind(&m) != crate::multipart::Kind::Ordinary {
                return Some(multipart_unavailable());
            }
        }
    }
    None
}

pub(super) async fn api_registered_encrypted(
    account: &crate::workspace::AccountGuard,
    client: &grammers_client::Client,
    state: &TelegramState,
    folder_id: Option<i64>,
    message_id: i32,
) -> Result<bool, String> {
    account.validate()?;
    let peer = resolve_peer(client, folder_id, &state.peer_cache).await?;
    let message = crate::file_service::mutation_messages(client, &peer, &[message_id])
        .await?
        .into_iter()
        .flatten()
        .next()
        .ok_or("File not found")?;
    if crate::multipart::kind(&message) != crate::multipart::Kind::Ordinary {
        return Err(crate::multipart::presentation::UNAVAILABLE.into());
    }
    let Some(media) = message.media() else {
        account.validate()?;
        return Ok(false);
    };
    use crate::crypto::policy::{ensure_plaintext_media, PlaintextError, PlaintextUse};
    match ensure_plaintext_media(
        account,
        client,
        folder_id,
        message_id,
        &media,
        message.text(),
        PlaintextUse::Api,
    )
    .await
    {
        Ok(()) => Ok(false),
        Err(PlaintextError::Protected(_)) => Ok(true),
        Err(PlaintextError::Unknown(error)) => Err(error),
    }
}

pub(super) async fn api_account_client(
    root: &std::path::Path,
    state: &TelegramState,
) -> Result<(crate::workspace::AccountGuard, grammers_client::Client), String> {
    let account = crate::workspace::AccountGuard::open(root, None)?;
    let client = state
        .client
        .lock()
        .await
        .clone()
        .ok_or("Telegram client is not connected")?;
    account.validate_client(&client).await?;
    Ok((account, client))
}

pub(super) fn catalog_error(error: CatalogError) -> HttpResponse {
    match error {
        CatalogError::NotConnected => {
            json_error("NOT_CONNECTED", "Telegram client is not connected", 503)
        }
        CatalogError::Account(error) => json_error("ACCOUNT_UNAVAILABLE", &error, 503),
        CatalogError::Folder(error) => json_error("PEER_ERROR", &error, 400),
        // A partial walk would be reported as a complete, shorter library.
        CatalogError::Remote(error) => json_error(
            "FETCH_ERROR",
            &format!("Telegram did not return the complete listing: {error}"),
            502,
        ),
    }
}

/// The account this request acts for. Every endpoint checks it again before
/// answering, so a response never crosses an account switch.
pub(super) fn api_account(root: &std::path::Path) -> Result<AccountGuard, Box<HttpResponse>> {
    AccountGuard::open(root, None)
        .map_err(|error| Box::new(json_error("ACCOUNT_UNAVAILABLE", &error, 503)))
}

pub(super) async fn api_session(
    root: &std::path::Path,
    state: &TelegramState,
) -> Result<(AccountGuard, grammers_client::Client), HttpResponse> {
    let account = api_account(root).map_err(|response| *response)?;
    let client = api_catalog::client(&account, state)
        .await
        .map_err(catalog_error)?;
    Ok((account, client))
}

/// File identifiers are Telegram message identifiers: positive and 32-bit.
/// Anything else is rejected rather than truncated to a different file.
pub(super) fn message_id(value: i64) -> Result<i32, Box<HttpResponse>> {
    i32::try_from(value)
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            Box::new(json_error(
                "INVALID_FILE_ID",
                "File identifiers are positive 32-bit integers",
                400,
            ))
        })
}

/// `folder_id` as a query gives it: absent means every folder; an empty
/// value, `null`, `none` or `home` means Saved Messages.
pub(super) fn folder_scope(value: Option<&str>) -> Result<Option<Option<i64>>, Box<HttpResponse>> {
    match value.map(str::trim) {
        None => Ok(None),
        Some("" | "null" | "none" | "None" | "home") => Ok(Some(None)),
        Some(value) => value.parse::<i64>().map(|id| Some(Some(id))).map_err(|_| {
            Box::new(json_error(
                "INVALID_FOLDER_ID",
                "folder_id must be an integer, or null for Saved Messages",
                400,
            ))
        }),
    }
}

pub(super) fn time_bound(
    value: Option<&str>,
    name: &str,
) -> Result<Option<i64>, Box<HttpResponse>> {
    match value {
        None => Ok(None),
        Some(value) => api_catalog::parse_time(value).map(Some).ok_or_else(|| {
            Box::new(json_error(
                "INVALID_TIMESTAMP",
                &format!("{name} must be an RFC 3339 timestamp such as 2026-06-05T10:00:00Z"),
                400,
            ))
        }),
    }
}

pub(super) fn api_scope_error(account: &crate::workspace::AccountGuard) -> Option<HttpResponse> {
    account
        .validate()
        .err()
        .map(|error| json_error(crate::error_codes::ACCOUNT_CHANGED, &error, 409))
}

pub(super) fn account_response(
    account: &crate::workspace::AccountGuard,
    response: HttpResponse,
) -> HttpResponse {
    api_scope_error(account).unwrap_or(response)
}

/// Preserve the array payload used by existing clients while exposing whether
/// a bounded catalog inspected the entire requested history.
pub(super) fn inventory_array(
    account: &AccountGuard,
    complete: bool,
    items: impl Serialize,
) -> HttpResponse {
    account_response(
        account,
        HttpResponse::Ok()
            .insert_header((
                "x-inventory-complete",
                if complete { "true" } else { "false" },
            ))
            .json(items),
    )
}

pub(super) async fn api_protected_response(
    account: &crate::workspace::AccountGuard,
    client: &grammers_client::Client,
    folder: Option<i64>,
    message: i32,
    media: &Media,
    caption: &str,
    explanation: &str,
) -> Option<HttpResponse> {
    use crate::crypto::policy::{ensure_plaintext_media, PlaintextError, PlaintextUse};
    match ensure_plaintext_media(
        account,
        client,
        folder,
        message,
        media,
        caption,
        PlaintextUse::Api,
    )
    .await
    {
        Ok(()) => None,
        Err(PlaintextError::Unknown(e)) if e == crate::multipart::presentation::UNAVAILABLE => {
            Some(multipart_unavailable())
        }
        Err(PlaintextError::Protected(code)) => Some(json_error(code, explanation, 409)),
        Err(PlaintextError::Unknown(error)) => {
            Some(json_error("ENCRYPTION_STATE_UNKNOWN", &error, 503))
        }
    }
}

pub(super) struct CleanupStream {
    pub(super) account: crate::workspace::AccountGuard,
    pub(super) file: tokio::fs::File,
    pub(super) _stage: TempFileGuard,
}

impl futures::Stream for CleanupStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Err(error) = this.account.validate() {
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                error,
            ))));
        }
        let mut buf = [0u8; 16384];
        let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
        let file_pin = std::pin::Pin::new(&mut this.file);
        match file_pin.poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                if let Err(error) = this.account.validate() {
                    return Poll::Ready(Some(Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        error,
                    ))));
                }
                let filled = read_buf.filled();
                if filled.is_empty() {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Ok(Bytes::copy_from_slice(filled))))
                }
            }
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
            Poll::Pending => Poll::Pending,
        }
    }
}

pub(super) fn peer_to_input_peer(peer: &Peer) -> Result<tl::enums::InputPeer, String> {
    match peer {
        Peer::User(u) => {
            let (id, access_hash) = match &u.raw {
                tl::enums::User::User(usr) => (usr.id, usr.access_hash.unwrap_or(0)),
                tl::enums::User::Empty(usr) => (usr.id, 0),
            };
            Ok(tl::enums::InputPeer::User(tl::types::InputPeerUser {
                user_id: id,
                access_hash,
            }))
        }
        Peer::Channel(c) => Ok(tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id: c.raw.id,
            access_hash: c.raw.access_hash.ok_or("No access hash for channel")?,
        })),
        _ => Err("Unsupported peer type".to_string()),
    }
}

/// Spawn a blocking task to delete stale thumbnail and preview cache entries
/// for the given message IDs in the given source folder.
/// Best-effort: failures are silently ignored since cache cleanup is non-critical.
pub(super) fn spawn_cache_cleanup(
    account: AccountGuard,
    thumb_dir: std::path::PathBuf,
    prev_dir: std::path::PathBuf,
    ids: Vec<i32>,
    folder_key: String,
) {
    tokio::spawn(async move {
        if let Some(cache) = prev_dir.parent() {
            let folder = folder_key.parse::<i64>().ok();
            for id in &ids {
                for thumbnail in [false, true] {
                    let _ = crate::workspace::assets::delete_cached_at(
                        cache.to_path_buf(),
                        account.clone(),
                        crate::workspace::store::file_key(folder, i64::from(*id)),
                        thumbnail,
                    )
                    .await;
                }
            }
        }
        tokio::task::spawn_blocking(move || {
            if account.validate().is_err() {
                return;
            }
            let legacy = crate::commands::preview::legacy_preview_mutation();
            let _shared = crate::workspace::cache_core::state();
            for mid in &ids {
                for ext in THUMBNAIL_EXTS {
                    let path =
                        thumb_dir.join(format!("{}_{}_{}.{}", account.owner, folder_key, mid, ext));
                    if path.exists()
                        && !legacy.is_active(&path)
                        && !crate::workspace::cache_core::kept(&path)
                    {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                let prefix = format!("{}_{}_{}.", account.owner, folder_key, mid);
                if let Ok(entries) = std::fs::read_dir(&prev_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if !path.is_file()
                            || legacy.is_active(&path)
                            || crate::workspace::cache_core::kept(&path)
                        {
                            continue;
                        }
                        if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                            if fname.starts_with(&prefix) {
                                let _ = std::fs::remove_file(&path);
                            }
                        }
                    }
                }
            }
        })
        .await
        .ok();
    });
}

/// Validate X-API-Key header against stored hash
pub(super) fn check_auth(
    req: &HttpRequest,
    api_state: &web::Data<ApiState>,
) -> Result<(), Box<HttpResponse>> {
    let key_hash = match &api_state.key_hash {
        Some(h) => h,
        None => {
            return Err(Box::new(json_error(
                "NO_KEY_CONFIGURED",
                "No API key has been configured. Generate one in Settings.",
                401,
            )))
        }
    };

    let provided = req.headers().get("X-API-Key").and_then(|v| v.to_str().ok());

    match provided {
        Some(key) if crate::commands::api_settings::verify_key(key, key_hash) => Ok(()),
        Some(_) => Err(Box::new(json_error("UNAUTHORIZED", "Invalid API key", 401))),
        None => Err(Box::new(json_error(
            "UNAUTHORIZED",
            "Missing X-API-Key header",
            401,
        ))),
    }
}

// ──────────────────────────────── Endpoints ────────────────────────────────
