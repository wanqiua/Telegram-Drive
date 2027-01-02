//! Direct multi-part handoff: locate the target part from the requested global
//! position, authorize only this playback selection, and hand the player a plain
//! playlist or the exact original MP4. No HLS pre-preparation is performed.
use super::{preparation::Preparation, ExternalError, PreparedMedia, StreamingHandoff};
use std::{collections::HashMap, sync::Arc};
use tauri::Manager;

/// A plain M3U/M3U8 playlist whose entries point at original MP4 `/stream`
/// URLs. It is served from a loopback endpoint so no capability is written to
/// a local temporary file.
pub(crate) struct Playlist {
    id: String,
    token: String,
    body: String,
    account: crate::workspace::AccountGuard,
    source_token: String,
}
impl Playlist {
    pub(crate) fn revoke(self: Arc<Self>) {
        crate::media_access::revoke(&self.source_token);
        revoke_playlist(&self.id);
    }
}
impl Drop for Playlist {
    fn drop(&mut self) {
        crate::media_access::revoke(&self.source_token);
    }
}

// ── In-process playlist registry ────────────────────────────────────────────

static PLAYLISTS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Arc<Playlist>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
fn revoke_playlist(id: &str) {
    if let Ok(mut playlists) = PLAYLISTS.lock() {
        playlists.remove(id);
    }
}
fn lookup_playlist(id: &str) -> Option<Arc<Playlist>> {
    PLAYLISTS
        .lock()
        .ok()
        .and_then(|playlists| playlists.get(id).cloned())
}
/// Serve the plain playlist to the player. The token is checked in constant
/// time and every registration belongs to exactly one retained handoff.
pub(crate) fn configure_routes(config: &mut actix_web::web::ServiceConfig) {
    use actix_web::{web, HttpResponse};

    #[derive(serde::Deserialize)]
    struct Access {
        token: Option<String>,
    }

    async fn serve_playlist(id: web::Path<String>, access: web::Query<Access>) -> HttpResponse {
        let Some(playlist) = lookup_playlist(&id) else {
            return HttpResponse::NotFound().finish();
        };
        if !access.token.clone().is_some_and(|token| {
            constant_time_eq::constant_time_eq(token.as_bytes(), playlist.token.as_bytes())
        }) {
            return HttpResponse::Forbidden().finish();
        }
        if playlist.account.validate().is_err()
            || !crate::media_access::active(&playlist.source_token)
        {
            revoke_playlist(&id);
            return HttpResponse::NotFound().finish();
        }
        HttpResponse::Ok()
            .insert_header(("Content-Type", "audio/x-mpegurl; charset=utf-8"))
            .insert_header(("Cache-Control", "private, no-store"))
            .insert_header(("X-Content-Type-Options", "nosniff"))
            .body(playlist.body.clone())
    }

    config.route(
        "/media-playlist/{id}/index.m3u",
        web::get().to(serve_playlist),
    );
}

/// Locate the part that contains `position` using the supplied duration hints.
/// Durations are hints only and never grant access.
pub(super) async fn handoff(
    preparation: &Preparation,
    folder: Option<i64>,
    messages: &[i32],
    durations: &[f64],
    position: f64,
    playlist_seek: bool,
    current_position: Option<(usize, f64)>,
) -> Result<PreparedMedia, ExternalError> {
    let mut durations = durations.to_vec();
    durations.resize(messages.len(), 0.0);
    let (start, local) = if let Some(current) = current_position {
        current
    } else {
        let state = preparation.app.state::<crate::commands::TelegramState>();
        let mut offset = 0.0;
        let mut target = 0;
        if position > 0.0 {
            for (index, message) in messages.iter().enumerate() {
                if durations[index] <= 0.0 {
                    let probe = async {
                        let (_, media) = crate::commands::video_metadata::plain_video(
                            &state,
                            &preparation.account,
                            folder,
                            *message,
                        )
                        .await?
                        .ok_or("STREAM_UNAVAILABLE")?;
                        let grammers_client::types::Media::Document(document) = media else {
                            return Err("STREAM_UNAVAILABLE".to_string());
                        };
                        crate::media_virtual::probe_duration(
                            &preparation.account,
                            folder,
                            crate::media_virtual::SourcePart {
                                message: *message,
                                document: document.id(),
                                size: u64::try_from(document.size())
                                    .map_err(|_| "STREAM_UNAVAILABLE")?,
                            },
                        )
                        .await
                    };
                    durations[index] = tokio::select! {
                        biased;
                        error = preparation.interrupted("prepare") => return Err(error),
                        result = probe => result.map_err(|error| ExternalError::from_internal("prepare", &error))?,
                    };
                }
                target = index;
                if position < offset + durations[index] || index + 1 == messages.len() {
                    break;
                }
                offset += durations[index];
            }
        }
        (target, (position - offset).max(0.0))
    };
    let selected = &messages[start..];
    let strategy = if selected.len() > 1 {
        "playlist"
    } else {
        "part"
    };
    log::info!(
        "External direct handoff id={} parts={} target_part={} selected={} strategy={} playlist_seek={} global_ms={} local_ms={}",
        preparation.request_id(),
        messages.len(),
        start,
        selected.len(),
        strategy,
        playlist_seek,
        (position * 1000.0).round() as u64,
        (local * 1000.0).round() as u64,
    );
    let state = preparation.app.state::<crate::commands::TelegramState>();
    let mut documents = HashMap::new();
    let mut titles = Vec::with_capacity(selected.len());
    for (index, message) in selected.iter().enumerate() {
        let operation = crate::commands::video_metadata::plain_video(
            &state,
            &preparation.account,
            folder,
            *message,
        );
        tokio::pin!(operation);
        let plain = tokio::select! {
            biased;
            error = preparation.interrupted("prepare") => return Err(error),
            plain = &mut operation => plain.map_err(|error| ExternalError::from_internal("prepare", &error))?,
        };
        let Some((_, grammers_client::types::Media::Document(document))) = plain else {
            return Err(ExternalError::new("prepare", "STREAM_UNAVAILABLE"));
        };
        titles.push(format!(
            "[{}/{}] {}",
            start + index + 1,
            messages.len(),
            safe_title(document.name())
        ));
        documents.insert(*message, document.id());
    }
    preparation.check("prepare")?;
    // One ticket covers this playback selection and pins every listed document,
    // so a same-name/same-size replacement is refused at the HTTP boundary.
    let token = crate::media_access::issue_internal(
        preparation.account.clone(),
        folder,
        selected,
        Some(documents),
    )
    .map_err(|error| ExternalError::from_internal("prepare", &error))?;
    if selected.len() > 1 {
        // PotPlayer applies /seek reliably to a media URL. Append the remaining
        // playlist to that instance after opening the first URL at its offset.
        let append = !playlist_seek && local > 0.0;
        let skip = usize::from(append);
        let mut prepared = playlist_handoff(
            &preparation.account,
            folder,
            &selected[skip..],
            &token,
            local,
            &titles[skip..],
            &durations[(start + skip).min(durations.len())..],
        );
        if append {
            let first = format!(
                "{}/stream/{}/{}?token={token}",
                crate::stream_base_url(),
                folder.map_or_else(|| "home".into(), |value| value.to_string()),
                selected[0],
            );
            prepared.append_target = Some(std::mem::replace(&mut prepared.target, first));
        }
        prepared.kind = "playlist";
        prepared.target_part = start;
        prepared.part_count = messages.len();
        return Ok(prepared);
    }
    let mut prepared = PreparedMedia::new(format!(
        "{}/stream/{}/{}?token={token}",
        crate::stream_base_url(),
        folder.map_or_else(|| "home".into(), |value| value.to_string()),
        selected[0]
    ));
    prepared.kind = "part";
    prepared.target_part = start;
    prepared.part_count = messages.len();
    prepared.position_override = Some(local);
    prepared.stream = Some(StreamingHandoff::Source(token));
    Ok(prepared)
}

fn playlist_handoff(
    account: &crate::workspace::AccountGuard,
    folder: Option<i64>,
    selected: &[i32],
    token: &str,
    local: f64,
    titles: &[String],
    durations: &[f64],
) -> PreparedMedia {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let playlist_token = uuid::Uuid::new_v4().simple().to_string();
    let base = crate::stream_base_url();
    let folder_name = folder.map_or_else(|| "home".into(), |value| value.to_string());
    let mut body = String::from("#EXTM3U\n#EXTENC:UTF-8\n");
    for (index, message) in selected.iter().enumerate() {
        let duration = durations
            .get(index)
            .filter(|value| value.is_finite() && **value > 0.0)
            .map_or(-1.0, |value| *value);
        let title = titles.get(index).map_or("", String::as_str);
        body.push_str(&format!(
            "#EXTINF:{duration:.3},{title}\n{base}/stream/{folder_name}/{message}?token={token}\n",
        ));
    }
    let playlist = Arc::new(Playlist {
        id: id.clone(),
        token: playlist_token.clone(),
        body,
        account: account.clone(),
        source_token: token.to_string(),
    });
    if let Ok(mut playlists) = PLAYLISTS.lock() {
        // Bound retained plain playlists; the retained handoff owns the live one.
        playlists.retain(|_, playlist| Arc::strong_count(playlist) > 1);
        playlists.insert(id.clone(), playlist.clone());
    }
    let mut prepared = PreparedMedia::new(format!(
        "{base}/media-playlist/{id}/index.m3u?token={playlist_token}"
    ));
    prepared.position_override = Some(local);
    prepared.stream = Some(StreamingHandoff::Direct(playlist));
    prepared
}

/// Playlist titles are display text only: strip control characters and line
/// breaks so a filename cannot inject playlist directives or extra entries.
fn safe_title(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(160).collect()
}
