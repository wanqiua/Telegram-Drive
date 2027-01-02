use crate::workspace::AccountGuard;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{Emitter, Manager};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    owner_id: String,
    file: serde_json::Value,
    active_folder_id: Option<i64>,
    files: Vec<serde_json::Value>,
    local_path: Option<String>,
}
#[derive(Default)]
pub(crate) struct MediaWindowState {
    request: Mutex<Option<(Request, AccountGuard)>>,
}

#[tauri::command]
pub(crate) async fn cmd_media_window_open(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    request: Request,
    state: tauri::State<'_, MediaWindowState>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Only Drive can open the player".into());
    }
    let account = AccountGuard::open(
        &app.path().app_data_dir().map_err(|e| e.to_string())?,
        Some(&request.owner_id),
    )?;
    if request.files.len() > 10000 || request.file["id"].as_i64().is_none_or(|id| id <= 0) {
        return Err("Invalid playback request".into());
    }
    let mut stored = state.request.lock().map_err(|_| "Player unavailable")?;
    account.validate()?;
    *stored = Some((request.clone(), account));
    let player = if let Some(player) = app.get_webview_window("media-player") {
        player
    } else {
        tauri::WebviewWindowBuilder::new(
            &app,
            "media-player",
            tauri::WebviewUrl::App("index.html?media-player".into()),
        )
        .title("Telegram Drive")
        .decorations(false)
        .inner_size(1000.0, 720.0)
        .min_inner_size(640.0, 420.0)
        .resizable(true)
        .devtools(false)
        .build()
        .map_err(|e| e.to_string())?
    };
    // A reused window must obey the same chrome contract as a newly built one.
    player.set_decorations(false).map_err(|e| e.to_string())?;
    player
        .emit("media-player-request", &request)
        .map_err(|e| e.to_string())?;
    player.show().map_err(|e| e.to_string())?;
    player.unminimize().map_err(|e| e.to_string())?;
    player.set_focus().map_err(|e| e.to_string())
}
#[tauri::command]
pub(crate) fn cmd_media_window_snapshot(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, MediaWindowState>,
) -> Result<Request, String> {
    if window.label() != "media-player" {
        return Err("Invalid player window".into());
    }
    let stored = state.request.lock().map_err(|_| "Player unavailable")?;
    let (request, account) = stored.as_ref().ok_or("Player closed")?;
    account.validate()?;
    Ok(request.clone())
}
pub(crate) fn monitor(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut timer = tokio::time::interval(std::time::Duration::from_millis(500));
        loop {
            timer.tick().await;
            let state = app.state::<MediaWindowState>();
            let Ok(mut stored) = state.request.lock() else {
                continue;
            };
            if stored
                .as_ref()
                .is_some_and(|(_, account)| account.validate().is_err())
            {
                *stored = None;
                if let Some(player) = app.get_webview_window("media-player") {
                    let _ = player.destroy();
                }
            } else if app.get_webview_window("media-player").is_none() {
                *stored = None;
            }
        }
    });
}
