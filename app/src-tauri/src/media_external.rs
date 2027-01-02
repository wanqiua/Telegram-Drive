//! Explicit streaming or downloaded-file handoff to an account-bound local player.
use crate::workspace::AccountGuard;
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;
pub(crate) mod direct;
mod preparation;
mod process;

#[derive(Debug, serde::Serialize)]
pub(crate) struct ExternalError {
    pub(crate) stage: &'static str,
    pub(crate) code: &'static str,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExternalHandoffOutcome {
    pub(crate) kind: &'static str,
    pub(crate) target_part: usize,
    pub(crate) part_count: usize,
}
impl ExternalError {
    fn new(stage: &'static str, code: &'static str) -> Self {
        Self { stage, code }
    }
    fn from_internal(stage: &'static str, error: &str) -> Self {
        // Permission-bearing URLs and source errors never cross this IPC boundary.
        let code = if let Some(code) = [
            crate::media_virtual::E_FRAGMENTED,
            crate::media_virtual::E_TRACKS,
            crate::media_virtual::E_CODEC,
            crate::media_virtual::E_CONFIG,
            crate::media_virtual::E_STRUCTURE,
            crate::media_virtual::E_TOO_LARGE,
            crate::media_virtual::E_TIMEOUT,
            crate::media_virtual::E_SOURCE_CHANGED,
            crate::media_virtual::E_UNAVAILABLE,
            crate::media_virtual::E_BUSY,
        ]
        .into_iter()
        .find(|code| error.starts_with(code))
        {
            code
        } else if error.starts_with("ACCOUNT_") {
            "ACCOUNT_CHANGED"
        } else if error.contains("CANCELLED") || error.contains("Transfer cancelled") {
            "CANCELLED"
        } else if error.contains("FILE_OPEN_REFUSED") || error.contains("FILE_NOT_FOUND") {
            "FILE_OPEN_REFUSED"
        } else if error.contains("FFMPEG_UNAVAILABLE") || error.contains("TOOL_UNAVAILABLE") {
            "FFMPEG_REQUIRED"
        } else if error.contains("PREVIEW_TOO_LARGE") || error.contains("CACHE_LIMIT") {
            "CACHE_LIMIT"
        } else if error.contains("SPACE")
            || error.to_ascii_lowercase().contains("space")
            || error.contains("Free up device storage")
        {
            "INSUFFICIENT_SPACE"
        } else if error.contains("BUSY") {
            "PREPARATION_BUSY"
        } else if stage == "prepare" {
            "STREAM_UNAVAILABLE"
        } else {
            "PREPARATION_FAILED"
        };
        let symbolic = error
            .split(|character: char| character.is_whitespace() || character == ':')
            .next()
            .filter(|token| {
                !token.is_empty()
                    && token.len() <= 64
                    && token
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
            .unwrap_or("UNSPECIFIED");
        log::warn!(
            "External media player handoff failed: stage={stage} mapped_code={code} internal_code={symbolic}"
        );
        Self::new(stage, code)
    }
}

enum StreamingHandoff {
    Source(String),
    Direct(std::sync::Arc<direct::Playlist>),
    Virtual(crate::media_virtual::VirtualSessionHandle),
}
impl StreamingHandoff {
    fn close(self) {
        match self {
            Self::Source(token) => crate::media_access::revoke(&token),
            Self::Direct(playlist) => playlist.revoke(),
            Self::Virtual(session) => crate::media_virtual::close_session(&session),
        }
    }
}
struct RetainedHandoff {
    account: AccountGuard,
    stream: StreamingHandoff,
}
static STREAMING_HANDOFF: std::sync::Mutex<Option<RetainedHandoff>> = std::sync::Mutex::new(None);
fn retain_handoff(handoff: StreamingHandoff, account: &AccountGuard) {
    if let Ok(mut previous) = STREAMING_HANDOFF.lock() {
        let watch_account = previous
            .as_ref()
            .is_none_or(|previous| !previous.account.same_session(account));
        if let Some(previous) = previous.replace(RetainedHandoff {
            account: account.clone(),
            stream: handoff,
        }) {
            previous.stream.close();
        }
        if watch_account {
            let account = account.clone();
            tokio::spawn(async move {
                account.replaced().await;
                if let Ok(mut retained) = STREAMING_HANDOFF.lock() {
                    if retained
                        .as_ref()
                        .is_some_and(|retained| retained.account.same_session(&account))
                    {
                        if let Some(retained) = retained.take() {
                            retained.stream.close();
                        }
                    }
                }
            });
        }
    } else {
        handoff.close();
    }
}

struct PreparedMedia {
    target: String,
    append_target: Option<String>,
    leases: Vec<crate::external_files::ValidatedFile>,
    stream: Option<StreamingHandoff>,
    output: Option<crate::commands::fs::PartialFileGuard>,
    /// In-part start position for a multi-part playlist/direct target.
    position_override: Option<f64>,
    kind: &'static str,
    target_part: usize,
    part_count: usize,
}
impl PreparedMedia {
    fn new(target: String) -> Self {
        Self {
            target,
            append_target: None,
            leases: Vec::new(),
            stream: None,
            output: None,
            position_override: None,
            kind: "single",
            target_part: 0,
            part_count: 1,
        }
    }
}
impl Drop for PreparedMedia {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.close();
        }
    }
}

fn account(app: &tauri::AppHandle, owner: &str) -> Result<AccountGuard, ExternalError> {
    if let Some(account) = crate::workspace::operation_account()
        .map_err(|error| ExternalError::from_internal("validate", &error))?
    {
        if account.owner.to_string() != owner {
            return Err(ExternalError::new("validate", "ACCOUNT_CHANGED"));
        }
        account
            .validate()
            .map_err(|error| ExternalError::from_internal("validate", &error))?;
        Ok(account)
    } else {
        AccountGuard::open(
            &app.path()
                .app_data_dir()
                .map_err(|_| ExternalError::new("validate", "ACCOUNT_CHANGED"))?,
            Some(owner),
        )
        .map_err(|error| ExternalError::from_internal("validate", &error))
    }
}

#[tauri::command]
pub(crate) fn cmd_media_player_validate(executable: String) -> Result<(), ExternalError> {
    process::executable(&executable).map(|_| ())
}
#[tauri::command]
pub(crate) async fn cmd_media_player_detect() -> Vec<String> {
    tokio::task::spawn_blocking(process::detected)
        .await
        .unwrap_or_default()
}
#[tauri::command]
pub(crate) fn cmd_media_external_cancel(
    app: tauri::AppHandle,
    owner_id: String,
    request_id: String,
) -> Result<(), ExternalError> {
    preparation::cancel(&account(&app, &owner_id)?, &request_id)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn cmd_media_external_open(
    app: tauri::AppHandle,
    owner_id: String,
    folder_id: Option<i64>,
    message_ids: Vec<i32>,
    executable: Option<String>,
    local_path: Option<String>,
    mode: Option<String>,
    position_secs: Option<f64>,
    request_id: Option<String>,
    stream_mode: Option<String>,
    durations: Option<Vec<f64>>,
    current_part: Option<usize>,
    part_position_secs: Option<f64>,
) -> Result<ExternalHandoffOutcome, ExternalError> {
    let started = std::time::Instant::now();
    let account = account(&app, &owner_id)?;
    if message_ids.is_empty()
        || message_ids.len() > 1000
        || message_ids.iter().any(|id| *id <= 0)
        || message_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != message_ids.len()
    {
        return Err(ExternalError::new("validate", "INVALID_SELECTION"));
    }
    let position = position_secs.unwrap_or(0.0);
    if !position.is_finite() || !(0.0..=31_536_000.0).contains(&position) {
        return Err(ExternalError::new("validate", "INVALID_SELECTION"));
    }
    let mode = mode.as_deref().unwrap_or("online");
    if !["online", "download", "download-player"].contains(&mode) {
        return Err(ExternalError::new("validate", "INVALID_SELECTION"));
    }
    let stream_mode = stream_mode.as_deref().unwrap_or("auto");
    if !["auto", "direct", "full"].contains(&stream_mode) {
        return Err(ExternalError::new("validate", "INVALID_SELECTION"));
    }
    let durations = durations.unwrap_or_default();
    if durations.len() > message_ids.len()
        || durations
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0 || *value > 31_536_000.0)
    {
        return Err(ExternalError::new("validate", "INVALID_SELECTION"));
    }
    let preparation = preparation::Preparation::new(app.clone(), account, request_id)?;
    let current_position = match (current_part, part_position_secs) {
        (None, None) => None,
        (Some(index), Some(local))
            if index < message_ids.len()
                && local.is_finite()
                && (0.0..=31_536_000.0).contains(&local) =>
        {
            Some((index, local))
        }
        _ => return Err(ExternalError::new("validate", "INVALID_SELECTION")),
    };
    let request_label = preparation.request_id().to_string();
    let result: Result<ExternalHandoffOutcome, ExternalError> = async {
        preparation.progress("validate", None, None);
        let selected = if mode == "download" {
            None
        } else {
            Some(process::executable(executable.as_deref().ok_or(
                ExternalError::new("validate", "PLAYER_NOT_SELECTED"),
            )?)?)
        };
        preparation.check("prepare")?;
        let mut prepared = if mode == "online" && local_path.is_none() {
            preparation.progress("prepare", None, Some(message_ids.len()));
            let playlist_seek = selected
                .as_deref()
                .is_none_or(process::supports_playlist_seek);
            online_media(
                &preparation,
                folder_id,
                &message_ids,
                stream_mode,
                &durations,
                position,
                playlist_seek,
                current_position,
            )
            .await?
        } else {
            preparation::local_media(&preparation, folder_id, &message_ids, local_path).await?
        };
        #[cfg(feature = "native-e2e")]
        wait_dispatch_gate(prepared.leases.len(), &prepared.target, &preparation).await?;
        // Keep the initial open, queue append and retained session in one order.
        static DISPATCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _dispatch = tokio::select! {
            biased;
            error = preparation.interrupted("launch") => return Err(error),
            guard = DISPATCH.lock() => guard,
        };
        preparation.check("launch")?;
        // Inputs and produced output retain exact account/file identities up to OS dispatch.
        for lease in &prepared.leases {
            lease
                .checked(&preparation.account)
                .map_err(|error| ExternalError::from_internal("launch", &error))?;
        }
        preparation.progress("launch", None, None);
        if let Some(selected) = selected {
            process::spawn_player(
                &selected,
                &prepared.target,
                prepared.position_override.unwrap_or(position),
                false,
                &preparation,
            )
            .await?;
            if let Some(target) = &prepared.append_target {
                process::spawn_player(&selected, target, 0.0, true, &preparation).await?;
            }
        } else {
            preparation.check("launch")?;
            app.opener()
                .open_path(&prepared.target, None::<&str>)
                .map_err(|_| ExternalError::new("launch", "PLAYER_START_FAILED"))?;
        }
        if let Some(stream) = prepared.stream.take() {
            retain_handoff(stream, &preparation.account);
        }
        if let Some(output) = prepared.output.as_mut() {
            // Register successful merged outputs for the existing stale-artifact cleanup.
            let _ = crate::temp_artifacts::register(std::path::Path::new(&prepared.target));
            output.disarm();
        }
        preparation.progress("dispatched", None, None);
        Ok(ExternalHandoffOutcome {
            kind: prepared.kind,
            target_part: prepared.target_part,
            part_count: prepared.part_count,
        })
    }
    .await;
    match &result {
        Ok(outcome) => log::info!(
            "External handoff id={} mode={} stream_mode={} kind={} target_part={} parts={} position_ms={} outcome=dispatched elapsed_ms={}",
            request_label,
            mode,
            stream_mode,
            outcome.kind,
            outcome.target_part,
            message_ids.len(),
            (position * 1000.0).round() as u64,
            started.elapsed().as_millis(),
        ),
        Err(error) => log::info!(
            "External handoff id={} mode={} stream_mode={} parts={} position_ms={} outcome=failed stage={} code={} elapsed_ms={}",
            request_label,
            mode,
            stream_mode,
            message_ids.len(),
            (position * 1000.0).round() as u64,
            error.stage,
            error.code,
            started.elapsed().as_millis(),
        ),
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn online_media(
    preparation: &preparation::Preparation,
    folder: Option<i64>,
    messages: &[i32],
    stream_mode: &str,
    durations: &[f64],
    position: f64,
    playlist_seek: bool,
    current_position: Option<(usize, f64)>,
) -> Result<PreparedMedia, ExternalError> {
    if messages.len() > 1 {
        if stream_mode == "full" {
            return full_movie_handoff(preparation, folder, messages).await;
        }
        return direct::handoff(
            preparation,
            folder,
            messages,
            durations,
            position,
            playlist_seek,
            current_position,
        )
        .await;
    }
    let state = preparation.app.state::<crate::commands::TelegramState>();
    let operation = crate::commands::video_metadata::plain_video(
        &state,
        &preparation.account,
        folder,
        messages[0],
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
    preparation.check("prepare")?;
    let token = crate::media_access::issue_internal(
        preparation.account.clone(),
        folder,
        messages,
        Some(std::collections::HashMap::from([(
            messages[0],
            document.id(),
        )])),
    )
    .map_err(|error| ExternalError::from_internal("prepare", &error))?;
    let mut prepared = PreparedMedia::new(format!(
        "{}/stream/{}/{}?token={token}",
        crate::stream_base_url(),
        folder.map_or_else(|| "home".into(), |value| value.to_string()),
        messages[0]
    ));
    prepared.stream = Some(StreamingHandoff::Source(token));
    Ok(prepared)
}

/// Explicit full-movie handoff. The index is built from container metadata
/// only; the player receives one loopback URL whose immutable byte map joins
/// the selected parts under a single movie timeline.
async fn full_movie_handoff(
    preparation: &preparation::Preparation,
    folder: Option<i64>,
    messages: &[i32],
) -> Result<PreparedMedia, ExternalError> {
    let mut parts = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        let operation = {
            let state = preparation.app.state::<crate::commands::TelegramState>();
            let account = preparation.account.clone();
            async move {
                crate::commands::video_metadata::plain_video(&state, &account, folder, *message)
                    .await
            }
        };
        tokio::pin!(operation);
        let plain = tokio::select! {
            biased;
            error = preparation.interrupted("prepare") => return Err(error),
            plain = &mut operation => plain.map_err(|error| ExternalError::from_internal("prepare", &error))?,
        };
        let Some((_, grammers_client::types::Media::Document(document))) = plain else {
            return Err(ExternalError::new("prepare", "STREAM_UNAVAILABLE"));
        };
        let size = u64::try_from(document.size())
            .map_err(|_| ExternalError::new("prepare", "STREAM_UNAVAILABLE"))?;
        preparation.check("prepare")?;
        preparation.progress("prepare", Some(index), Some(messages.len()));
        parts.push(crate::media_virtual::SourcePart {
            message: *message,
            document: document.id(),
            size,
        });
    }
    preparation.progress("prepare", None, Some(messages.len()));
    let account = preparation.account.clone();
    let parts_for_build = parts.clone();
    let build =
        crate::media_virtual::obtain_building(account, folder, parts_for_build, |done, total| {
            preparation.progress("prepare", done.checked_sub(1), Some(total));
        });
    tokio::pin!(build);
    let index = tokio::select! {
        biased;
        error = preparation.interrupted("prepare") => return Err(error),
        index = &mut build => index.map_err(|error| ExternalError::from_internal("prepare", &error))?,
    };
    preparation.check("prepare")?;
    let opened = crate::media_virtual::open_session(&preparation.account, folder, &parts, index)
        .map_err(|error| ExternalError::from_internal("prepare", &error))?;
    let (session, url, duration_secs) = opened.into_parts();
    let mut prepared = PreparedMedia::new(url);
    prepared.kind = "movie";
    prepared.target_part = 0;
    prepared.part_count = messages.len();
    prepared.stream = Some(StreamingHandoff::Virtual(session));
    preparation.check("prepare")?;
    log::info!(
        "External full-movie handoff id={} parts={} duration_ms={}",
        preparation.request_id(),
        messages.len(),
        (duration_secs * 1000.0).round() as u64,
    );
    Ok(prepared)
}

#[cfg(feature = "native-e2e")]
static DISPATCH_GATE: std::sync::Mutex<Option<(std::path::PathBuf, std::path::PathBuf)>> =
    std::sync::Mutex::new(None);
#[cfg(feature = "native-e2e")]
pub(crate) fn test_hold_dispatch(started: std::path::PathBuf, release: std::path::PathBuf) {
    *DISPATCH_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some((started, release));
}
#[cfg(feature = "native-e2e")]
async fn wait_dispatch_gate(
    leases: usize,
    target: &str,
    preparation: &preparation::Preparation,
) -> Result<(), ExternalError> {
    let gate = DISPATCH_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    let Some((started, release)) = gate else {
        return Ok(());
    };
    std::fs::write(
        started,
        serde_json::to_vec(&serde_json::json!({"leases":leases,"target":target}))
            .unwrap_or_default(),
    )
    .map_err(|_| ExternalError::new("prepare", "PREPARATION_FAILED"))?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !release.is_file() {
        preparation.check("prepare")?;
        if tokio::time::Instant::now() >= deadline {
            return Err(ExternalError::new("prepare", "PREPARATION_FAILED"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    Ok(())
}
