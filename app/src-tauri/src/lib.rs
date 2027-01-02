pub mod app_log;
pub(crate) mod app_paths;
pub(crate) mod app_time;
mod async_task;
mod bootstrap;
pub mod crypto;
#[cfg(desktop)]
pub mod desktop_lifecycle;
#[cfg(desktop)]
pub mod desktop_notifications;
#[cfg(desktop)]
pub mod desktop_power;
#[cfg(desktop)]
pub mod desktop_preferences;
#[cfg(desktop)]
pub mod desktop_tray;
#[cfg(desktop)]
pub(crate) mod desktop_video_upload;
mod file_tags;
pub mod installation;
pub mod linux_startup;
#[cfg(desktop)]
mod media_split;
#[cfg(desktop)]
mod media_split_storage;
#[cfg(desktop)]
mod media_split_temp;
pub mod models;
#[cfg(feature = "native-e2e")]
#[doc(hidden)]
pub mod native_e2e;
pub mod native_localization;
#[cfg(not(target_os = "android"))]
mod network_keepalive;
mod system_proxy;

#[cfg(target_os = "windows")]
pub(crate) use bootstrap::init_com_on_worker_thread;

pub(crate) mod atomic_fs;
pub mod bandwidth;
pub mod commands;
pub mod error_codes;
mod external_files;
#[cfg(desktop)]
mod heic;
mod legacy_external;
mod media_access;
#[cfg(desktop)]
pub(crate) mod media_external;
#[cfg(desktop)]
mod media_hls;
#[cfg(desktop)]
mod media_virtual;
#[cfg(desktop)]
mod media_window;
#[cfg(desktop)]
mod process_budget;
pub mod process_util;
pub mod proxy_secret;
pub mod resumable_upload;
pub mod socks5_bridge;
pub mod startup_failure;
mod startup_smoke;
pub mod temp_artifacts;
mod traffic;
#[cfg(desktop)]
pub mod transfer_engine;
mod transfer_rate;
pub mod vpn_optimizer;
#[cfg(windows)]
mod windows_update;

use tauri::Manager;

use commands::TelegramState;
use std::sync::Arc;

pub mod android_security;
pub mod api_catalog;
pub mod api_routes;
pub mod api_secret;
pub mod crypto_commands;
pub mod db;
mod db_migrations;
pub mod file_export;
pub mod file_inventory;
pub(crate) mod file_service;
pub mod fmp4_remux;
pub mod folder_layout;
// The cache implementation is supplied only by the private checkout.
#[rustfmt::skip]
#[cfg(target_os = "android")]
mod jni_cache;
mod local_cors;
pub(crate) mod local_search;
pub mod mp4_utils;
pub(crate) mod multipart;
pub mod profiles;
pub(crate) mod scheduled_publication;
pub mod server;
mod server_lifecycle;
pub mod share_routes;
pub mod sync_engine;
pub mod transcode;
pub(crate) mod upload_publication;
pub mod upload_service;
#[cfg(desktop)]
pub mod webdav;
pub mod workspace;

pub(crate) use bootstrap::{generate_stream_token, set_stream_address, stream_base_url};
pub use bootstrap::{
    restart_api_server, restart_webdav_server, stream_port, ActixServerHandle, ApiServerLifecycle,
    WebDavServerLifecycle, STREAM_PORT,
};

#[tauri::command]
async fn cmd_open_file_externally(
    path: String,
    _app_handle: tauri::AppHandle,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let ctx = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
            .map_err(|e| format!("Failed to resolve JVM: {}", e))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("Failed to attach thread: {}", e))?;

        if let Some(main_class) = crate::jni_cache::get_main_activity_jclass() {
            let path_jstr = env
                .new_string(&path)
                .map_err(|e| format!("Failed to create path JString: {}", e))?;

            let lower_ext = std::path::Path::new(&path)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_lowercase();

            let mime_type = match lower_ext.as_str() {
                "jpg" | "jpeg" => "image/jpeg",
                "png" => "image/png",
                "pdf" => "application/pdf",
                "mp4" => "video/mp4",
                "m4v" => "video/x-m4v",
                "mkv" => "video/x-matroska",
                "mov" => "video/quicktime",
                "webm" => "video/webm",
                "avi" => "video/x-msvideo",
                "mp3" => "audio/mpeg",
                "m4a" => "audio/mp4",
                "aac" => "audio/aac",
                "flac" => "audio/flac",
                "ogg" | "oga" => "audio/ogg",
                "opus" => "audio/opus",
                "wav" => "audio/wav",
                "txt" => "text/plain",
                "zip" => "application/zip",
                _ => "application/octet-stream",
            };

            let mime_jstr = env
                .new_string(mime_type)
                .map_err(|e| format!("Failed to create mime JString: {}", e))?;

            let success = env
                .call_static_method(
                    &main_class,
                    "openFileExternally",
                    "(Ljava/lang/String;Ljava/lang/String;)Z",
                    &[
                        jni::objects::JValue::from(&path_jstr),
                        jni::objects::JValue::from(&mime_jstr),
                    ],
                )
                .map_err(|e| {
                    format!("Failed to call static JNI method openFileExternally: {}", e)
                })?;

            let success_bool = success
                .z()
                .map_err(|e| format!("Failed to parse boolean result: {}", e))?;
            if !success_bool {
                return Err("Failed to launch intent from Kotlin".to_string());
            }
            Ok(())
        } else {
            Err("MainActivity reference is not cached in JNI cache".to_string())
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        use tauri_plugin_opener::OpenerExt;
        let root = _app_handle
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?;
        let account = crate::workspace::AccountGuard::open(&root, None)?;
        let authenticated = crate::external_files::open_async(
            account.clone(),
            _app_handle
                .path()
                .app_cache_dir()
                .map_err(|e| e.to_string())?,
            std::path::PathBuf::from(path),
        )
        .await?;
        let path = authenticated.checked(&account)?;
        _app_handle
            .opener()
            .open_path(path.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn cmd_open_android_stream_player(
    stream_url: String,
    title: String,
    mime_type: String,
    media_id: String,
    preferences_json: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        if !stream_url.starts_with("http://localhost:") {
            return Err(
                "Android media streams must use the authenticated localhost server".to_string(),
            );
        }
        if media_id.is_empty() || media_id.len() > 128 {
            return Err("Android media ID is invalid".to_string());
        }
        let preferences: serde_json::Value = serde_json::from_str(&preferences_json)
            .map_err(|_| "Android media preferences are invalid".to_string())?;
        if !preferences.is_object() || preferences_json.len() > 2_048 {
            return Err("Android media preferences are invalid".to_string());
        }
        let ctx = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
            .map_err(|e| format!("Failed to resolve JVM: {e}"))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("Failed to attach thread: {e}"))?;
        let main_class = crate::jni_cache::get_main_activity_jclass()
            .ok_or_else(|| "MainActivity reference is not cached in JNI cache".to_string())?;
        let url = env.new_string(stream_url).map_err(|e| e.to_string())?;
        let title = env.new_string(title).map_err(|e| e.to_string())?;
        let mime = env.new_string(mime_type).map_err(|e| e.to_string())?;
        let media_id = env.new_string(media_id).map_err(|e| e.to_string())?;
        let preferences = env
            .new_string(preferences_json)
            .map_err(|e| e.to_string())?;
        let result = env.call_static_method(
            &main_class,
            "openMediaStream",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
            &[
                jni::objects::JValue::from(&url),
                jni::objects::JValue::from(&title),
                jni::objects::JValue::from(&mime),
                jni::objects::JValue::from(&media_id),
                jni::objects::JValue::from(&preferences),
            ],
        ).map_err(|e| format!("Failed to open the Android media player: {e}"))?;
        if result.z().map_err(|e| e.to_string())? {
            Ok(())
        } else {
            Err("Android rejected the media stream".to_string())
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (stream_url, title, mime_type, media_id, preferences_json);
        Err("The native stream player is only available on Android".to_string())
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AndroidPlaybackHistoryEntry {
    media_id: String,
    title: String,
    position_ms: u64,
    duration_ms: u64,
    completed: bool,
    last_played_at: u64,
}

#[tauri::command]
fn cmd_get_android_playback_history() -> Result<Vec<AndroidPlaybackHistoryEntry>, String> {
    #[cfg(target_os = "android")]
    {
        let ctx = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
            .map_err(|error| format!("Failed to resolve JVM: {error}"))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|error| format!("Failed to attach playback history: {error}"))?;
        let main_class = crate::jni_cache::get_main_activity_jclass()
            .ok_or("MainActivity reference not cached")?;
        let value = env
            .call_static_method(
                &main_class,
                "getPlaybackHistory",
                "()Ljava/lang/String;",
                &[],
            )
            .map_err(|error| format!("Failed to read playback history: {error}"))?;
        let value = jni::objects::JString::from(value.l().map_err(|error| error.to_string())?);
        let json: String = env
            .get_string(&value)
            .map_err(|error| format!("Failed to decode playback history: {error}"))?
            .into();
        return serde_json::from_str(&json)
            .map_err(|error| format!("Failed to parse playback history: {error}"));
    }
    #[cfg(not(target_os = "android"))]
    Ok(Vec::new())
}

/// Called by the frontend on mount (Android only) to check whether files were
/// shared into the app via Android's share sheet before the webview was ready
/// (cold start). Returns the count of pending shared files and resets the counter.
#[cfg(target_os = "android")]
#[tauri::command]
fn cmd_get_pending_share_count() -> Result<i32, String> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("Failed to resolve JVM: {}", e))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {}", e))?;

    if let Some(main_class) = crate::jni_cache::get_main_activity_jclass() {
        let count = env
            .call_static_method(&main_class, "getAndClearShareCount", "()I", &[])
            .map_err(|e| format!("Failed to call getAndClearShareCount: {}", e))?;
        let count_int = count
            .i()
            .map_err(|e| format!("Failed to parse share count: {}", e))?;
        Ok(count_int)
    } else {
        Err("MainActivity reference not cached".to_string())
    }
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
fn cmd_get_pending_share_count() -> Result<i32, String> {
    Ok(0) // Share intents are Android-only
}

#[cfg(target_os = "android")]
#[tauri::command]
fn cmd_get_pending_android_transfer_action() -> Result<String, String> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|error| format!("Failed to resolve JVM: {error}"))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|error| format!("Failed to attach transfer-action check: {error}"))?;
    let main_class =
        crate::jni_cache::get_main_activity_jclass().ok_or("MainActivity reference not cached")?;
    let value = env
        .call_static_method(
            &main_class,
            "getAndClearPendingTransferAction",
            "()Ljava/lang/String;",
            &[],
        )
        .map_err(|error| format!("Failed to read the pending transfer action: {error}"))?;
    let value = jni::objects::JString::from(value.l().map_err(|error| error.to_string())?);
    env.get_string(&value)
        .map(|result| result.into())
        .map_err(|error| format!("Failed to decode the pending transfer action: {error}"))
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
fn cmd_get_pending_android_transfer_action() -> Result<String, String> {
    Ok(String::new())
}

/// Returns a list of files that were shared into the app via Android's share sheet
/// and are currently cached in uriCacheMap, ready for upload.
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedFileEntry {
    uri: String,
    cached_path: String,
    file_name: String,
    file_size: u64,
}

#[cfg(target_os = "android")]
#[tauri::command]
fn cmd_list_cached_files() -> Result<Vec<CachedFileEntry>, String> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("Failed to resolve JVM: {}", e))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {}", e))?;

    if let Some(main_class) = crate::jni_cache::get_main_activity_jclass() {
        let json_val = env
            .call_static_method(&main_class, "listCachedFiles", "()Ljava/lang/String;", &[])
            .map_err(|e| format!("Failed to call listCachedFiles: {}", e))?;

        let json_jstr: jni::objects::JString = json_val
            .l()
            .map_err(|e| format!("listCachedFiles result is not a string: {}", e))?
            .into();
        let json_str: String = env
            .get_string(&json_jstr)
            .map_err(|e| format!("Failed to read listCachedFiles result: {}", e))?
            .into();

        let entries: Vec<CachedFileEntry> = serde_json::from_str(&json_str)
            .map_err(|e| format!("Failed to parse cached files JSON: {}", e))?;
        Ok(entries)
    } else {
        Err("MainActivity reference not cached".to_string())
    }
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
fn cmd_list_cached_files() -> Result<Vec<CachedFileEntry>, String> {
    Ok(Vec::new()) // Share cache is Android-only
}

/// Removes a single cached file entry from the Kotlin uriCacheMap.
/// Called by the frontend when the user clears shared files.
#[cfg(target_os = "android")]
#[tauri::command]
fn cmd_remove_cached_path(uri: String) -> Result<(), String> {
    let ctx = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }
        .map_err(|e| format!("Failed to resolve JVM: {}", e))?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {}", e))?;

    if let Some(main_class) = crate::jni_cache::get_main_activity_jclass() {
        let j_uri = env
            .new_string(&uri)
            .map_err(|e| format!("Failed to create URI string: {}", e))?;
        env.call_static_method(
            &main_class,
            "removeCachedPath",
            "(Ljava/lang/String;)V",
            &[jni::objects::JValue::from(&j_uri)],
        )
        .map_err(|e| format!("Failed to call removeCachedPath: {}", e))?;
        let _ = env.exception_clear();
        Ok(())
    } else {
        Err("MainActivity reference not cached".to_string())
    }
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
fn cmd_remove_cached_path(_uri: String) -> Result<(), String> {
    Ok(()) // No-op on desktop
}

/// Gather system diagnostics and environment info for debugging.
/// Returns a formatted string suitable for copying to clipboard.
#[tauri::command]
fn cmd_get_system_diagnostics(app: tauri::AppHandle) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        let _ = app;
        let context = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }
            .map_err(|error| format!("Unable to access Android diagnostics: {error}"))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|error| format!("Unable to attach Android diagnostics: {error}"))?;
        let main_class = jni_cache::get_main_activity_jclass()
            .ok_or("Android diagnostics are still initializing")?;
        let value = env
            .call_static_method(
                &main_class,
                "getSystemDiagnosticsJson",
                "()Ljava/lang/String;",
                &[],
            )
            .map_err(|error| format!("Unable to collect Android diagnostics: {error}"))?
            .l()
            .map_err(|error| format!("Android diagnostics returned an invalid value: {error}"))?;
        let json: String = env
            .get_string(&jni::objects::JString::from(value))
            .map_err(|error| format!("Unable to read Android diagnostics: {error}"))?
            .into();
        let parsed: serde_json::Value = serde_json::from_str(&json)
            .map_err(|_| "Android diagnostics returned malformed data".to_string())?;
        let pretty = serde_json::to_string_pretty(&parsed)
            .map_err(|error| format!("Unable to format Android diagnostics: {error}"))?;
        return Ok(format!(
            "=== Telegram Drive Diagnostics ===\n{pretty}\n=================================="
        ));
    }

    #[cfg(not(target_os = "android"))]
    {
        let mut lines: Vec<String> = Vec::new();

        lines.push("=== Telegram Drive Diagnostics ===".into());
        lines.push(format!("Package: {}", env!("CARGO_PKG_NAME")));
        lines.push(format!("Version: {}", env!("CARGO_PKG_VERSION")));

        // OS info
        lines.push(format!(
            "OS: {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));

        #[cfg(target_os = "linux")]
        {
            let installation = installation::current_installation_info();
            let package_type = if installation.managed_by_package_manager {
                "pacman package"
            } else if std::env::var_os("APPIMAGE").is_some() || std::env::var_os("APPDIR").is_some()
            {
                "AppImage"
            } else {
                "native/unknown"
            };
            lines.push(format!("Package Type: {package_type}"));
            lines.push(format!(
                "XDG_SESSION_TYPE: {}",
                std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into())
            ));
            lines.push(format!(
                "XDG_CURRENT_DESKTOP: {}",
                std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into())
            ));
            for name in [
                "GDK_BACKEND",
                "EGL_PLATFORM",
                "WEBKIT_DMABUF_RENDERER_FORCE_SHM",
                "WEBKIT_DISABLE_DMABUF_RENDERER",
                "WEBKIT_DISABLE_COMPOSITING_MODE",
                "TELEGRAM_DRIVE_SAFE_RENDERING",
            ] {
                lines.push(format!(
                    "{name}: {}",
                    std::env::var(name).unwrap_or_else(|_| "unset".into())
                ));
            }
        }

        #[cfg(target_os = "macos")]
        {
            lines.push("Package Type: macOS bundle".to_string());
        }

        #[cfg(target_os = "windows")]
        {
            lines.push("Package Type: Windows installer".to_string());
        }

        // App data dir
        if let Ok(dir) = app.path().app_data_dir() {
            lines.push(format!("App Data: {}", dir.display()));
        }
        match app_log::file_path() {
            Some(path) => lines.push(format!("Log File: {}", path.display())),
            None => lines.push("Log File: unavailable".to_string()),
        }

        // Check for FFmpeg
        #[cfg(unix)]
        {
            let which = std::process::Command::new("which")
                .arg("ffmpeg")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            lines.push(format!(
                "FFmpeg: {}",
                which.unwrap_or_else(|| "not found".into())
            ));
        }

        lines.push("==================================".into());

        Ok(lines.join("\n"))
    }
}

pub(crate) use bootstrap::application_context;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = application_context();
    if let Err(error) = startup_smoke::configure(&mut context) {
        eprintln!("Packaged startup smoke refused: {error}");
        return;
    }
    app_log::init();

    let stream_token = commands::streaming::StreamToken::from(generate_stream_token());

    // Shared handle for stopping the Actix streaming server during shutdown
    let server_handle: Arc<std::sync::Mutex<Option<actix_web::dev::ServerHandle>>> =
        Arc::new(std::sync::Mutex::new(None));
    let server_handle_for_setup = server_handle.clone();

    let builder = bootstrap::builder();

    let app = builder
        .setup(move |app| bootstrap::setup(app, stream_token, server_handle_for_setup))
        .invoke_handler(tauri::generate_handler![
            #[cfg(windows)]
            windows_update::cmd_check_windows_update,
            #[cfg(windows)]
            windows_update::cmd_install_windows_update,
            file_inventory::cmd_touch_file_inventory,
            workspace::storage::cmd_storage_read,
            workspace::storage::cmd_storage_limits,
            workspace::storage::cmd_storage_clear,
            workspace::portability::cmd_organization_export,
            workspace::portability::cmd_organization_preview,
            workspace::portability::cmd_organization_apply,
            workspace::portability::cmd_organization_imports,
            workspace::portability::cmd_organization_undo_preview,
            workspace::portability::cmd_organization_undo,
            workspace::cmd_workspace_account,
            workspace::cmd_workspace_read,
            workspace::cmd_workspace_mutate,
            file_tags::cmd_edit_file_tags,
            file_tags::cmd_get_tag_state,
            file_tags::cmd_get_tagged_files,
            file_tags::cmd_get_file_tag_values,
            file_tags::cmd_save_common_tags,
            file_tags::cmd_refresh_file_tags,
            workspace::cmd_workspace_index,
            workspace::playback::cmd_playback_read,
            workspace::playback::cmd_playback_mutate,
            workspace::assets::cmd_workspace_asset,
            workspace::assets::cmd_workspace_cancel_asset,
            workspace::cleanup::cmd_cleanup_list,
            workspace::cleanup::cmd_cleanup_duplicates,
            workspace::cleanup::cmd_cleanup_schedule,
            workspace::cleanup::cmd_cleanup_restore,
            workspace::cleanup::cmd_cleanup_process,
            file_export::cmd_verify_file_export,
            file_export::cmd_open_export_item,
            file_export::cmd_recover_local_file,
            file_export::cmd_export_offline_pack,
            file_export::cmd_export_selected_files,
            file_export::cmd_cancel_file_export,
            workspace::packs::cmd_offline_packs_list,
            workspace::packs::cmd_offline_pack_create,
            workspace::packs::cmd_offline_pack_action,
            workspace::packs::cmd_offline_pack_path,
            commands::cmd_preview_sync_pair,
            commands::cmd_update_sync_pair,
            commands::cmd_set_sync_pair_active,
            commands::cmd_auth_request_code,
            commands::cmd_auth_resend_code,
            commands::cmd_auth_cancel_code,
            commands::cmd_auth_sign_in,
            commands::cmd_auth_check_password,
            commands::cmd_get_files,
            commands::cmd_get_cached_files,
            commands::cmd_upload_file,
            commands::cmd_stage_android_upload,
            commands::cmd_delete_android_staged_upload,
            commands::cmd_validate_dropped_paths,
            commands::initiate_upload,
            commands::cmd_upload_from_url,
            cmd_open_file_externally,
            #[cfg(desktop)]
            media_window::cmd_media_window_open,
            #[cfg(desktop)]
            media_window::cmd_media_window_snapshot,
            #[cfg(desktop)]
            media_external::cmd_media_external_open,
            #[cfg(desktop)]
            media_external::cmd_media_external_cancel,
            #[cfg(desktop)]
            media_external::cmd_media_player_validate,
            #[cfg(desktop)]
            media_external::cmd_media_player_detect,
            #[cfg(desktop)]
            media_hls::cmd_media_hls_open,
            #[cfg(desktop)]
            media_hls::cmd_media_hls_close,
            cmd_open_android_stream_player,
            upload_service::cmd_start_foreground_service,
            upload_service::cmd_stop_foreground_service,
            upload_service::cmd_update_foreground_service,
            commands::cmd_connect,
            commands::cmd_reset_proxy_connection,
            commands::cmd_delete_file,
            commands::cmd_download_file,
            commands::cmd_move_files,
            #[cfg(desktop)]
            commands::cmd_merge_legacy_split_video,
            #[cfg(desktop)]
            commands::cmd_inspect_split_media,
            #[cfg(desktop)]
            commands::cmd_group_split_media,
            #[cfg(desktop)]
            multipart::cmd_copy_multipart,
            #[cfg(desktop)]
            multipart::cmd_manage_multipart,
            #[cfg(desktop)]
            multipart::cmd_pending_multipart,
            commands::cmd_create_folder,
            commands::cmd_delete_folder,
            commands::cmd_rename_folder,
            commands::cmd_rename_file,
            commands::cmd_get_bandwidth,
            commands::cmd_set_weekly_quota,
            commands::cmd_delete_preview_for_message,
            commands::cmd_get_preview,
            commands::cmd_get_display_preview,
            commands::cmd_clean_preview_cache,
            commands::cmd_get_offline_cache_status,
            commands::cmd_get_offline_files,
            commands::cmd_set_preview_cache_limit,
            commands::cmd_set_preview_pinned,
            commands::cmd_logout,
            #[cfg(desktop)]
            commands::cmd_list_profiles,
            #[cfg(desktop)]
            commands::cmd_switch_profile,
            #[cfg(desktop)]
            commands::cmd_begin_add_profile,
            #[cfg(desktop)]
            commands::cmd_remove_profile,
            commands::cmd_scan_folders,
            commands::cmd_search_global,
            commands::search::cmd_search_local,
            commands::search::cmd_search_saved,
            commands::cmd_record_file_opened,
            commands::cmd_set_file_activity_flag,
            commands::cmd_get_file_activity,
            commands::cmd_get_startup_health,
            commands::cmd_get_storage_insight,
            commands::cmd_reload_missing_settings,
            commands::cmd_get_settings_sync_status,
            commands::cmd_upload_settings_sync,
            commands::cmd_download_settings_sync,
            commands::cmd_get_sync_settings,
            commands::cmd_toggle_sync,
            commands::cmd_set_sync_scanner,
            commands::cmd_add_sync_pair,
            commands::cmd_get_sync_pairs,
            commands::cmd_remove_sync_pair,
            commands::cmd_get_sync_status,
            commands::cmd_get_sync_conflicts,
            commands::cmd_get_sync_log,
            commands::cmd_resolve_conflict,
            commands::cmd_check_connection,
            commands::cmd_is_network_available,
            commands::cmd_get_android_network_status,
            commands::cmd_get_android_transfer_environment,
            commands::cmd_configure_android_transfer_recovery,
            commands::cmd_test_proxy_traffic,
            commands::cmd_reconnect_with_network_settings,
            commands::cmd_clean_cache,
            #[cfg(desktop)]
            media_split_temp::cmd_media_split_temp_status,
            #[cfg(desktop)]
            media_split_temp::cmd_media_split_temp_clear,
            #[cfg(desktop)]
            media_split_storage::cmd_media_split_storage_get,
            #[cfg(desktop)]
            media_split_storage::cmd_media_split_storage_set,
            commands::cmd_get_thumbnail,
            commands::cmd_get_stream_info,
            commands::cmd_cancel_transfer,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_activity,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_adopt_legacy,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_discard_legacy,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_enqueue_many,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_list,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_set_limits,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_pause,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_resume,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_cancel,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_retry,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_retry_failed_upload,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_supply_prompt_token,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_pause_all,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_resume_all,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_cancel_all,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_clear_terminal,
            #[cfg(desktop)]
            transfer_engine::cmd_transfer_remove,
            #[cfg(desktop)]
            desktop_preferences::cmd_get_desktop_preferences,
            #[cfg(desktop)]
            desktop_preferences::cmd_update_desktop_preferences,
            #[cfg(desktop)]
            desktop_preferences::cmd_set_desktop_lock_on_sleep,
            #[cfg(desktop)]
            desktop_notifications::cmd_get_notification_permission,
            #[cfg(desktop)]
            native_localization::cmd_set_native_language,
            #[cfg(desktop)]
            desktop_notifications::cmd_request_notification_permission,
            #[cfg(desktop)]
            desktop_lifecycle::cmd_desktop_frontend_ready,
            #[cfg(desktop)]
            desktop_lifecycle::cmd_desktop_frontend_unready,
            commands::cmd_auth_qr_login,
            commands::cmd_auth_qr_poll,
            commands::cmd_get_api_settings,
            commands::cmd_update_api_settings,
            commands::cmd_regenerate_api_key,
            commands::webdav_settings::cmd_get_webdav_settings,
            commands::webdav_settings::cmd_update_webdav_settings,
            commands::webdav_settings::cmd_regenerate_webdav_token,
            commands::cmd_zip_folder,
            commands::cmd_delete_temp_zip,
            commands::cmd_apply_proxy_settings,
            commands::cmd_migrate_proxy_secret,
            api_secret::cmd_load_api_hash,
            api_secret::cmd_store_api_hash,
            api_secret::cmd_clear_api_hash,
            commands::cmd_clear_proxy_secret,
            commands::cmd_get_proxy_status,
            commands::cmd_apply_vpn_settings,
            commands::cmd_check_latency,
            commands::cmd_detect_vpn,
            commands::cmd_create_share,
            commands::cmd_list_shares,
            commands::cmd_revoke_share,
            commands::cmd_toggle_folder_visibility,
            commands::cmd_export_folder_invite,
            cmd_get_pending_share_count,
            cmd_get_pending_android_transfer_action,
            cmd_get_android_playback_history,
            cmd_list_cached_files,
            cmd_remove_cached_path,
            cmd_get_system_diagnostics,
            android_security::cmd_get_android_authentication_available,
            android_security::cmd_android_authenticate,
            android_security::cmd_configure_android_privacy,
            commands::cmd_get_video_metadata,
            transcode::cmd_get_transcode_capabilities,
            transcode::cmd_prepare_transcoded_stream,
            transcode::cmd_get_transcode_status,
            transcode::cmd_cancel_transcode,
            transcode::cmd_get_master_playlist_info,
            transcode::cmd_set_transcode_cache_limit,
            transcode::cmd_get_cached_variants,
            transcode::cmd_get_detailed_transcode_cache,
            transcode::cmd_clear_transcode_cache,
            fmp4_remux::cmd_prepare_fmp4_stream,
            fmp4_remux::cmd_get_fmp4_status,
            commands::cmd_list_archive_contents,
            commands::cmd_extract_archive_entry,
            commands::cmd_open_archive_batch,
            commands::cmd_extract_archive_batch_entry,
            commands::cmd_close_archive_batch,
            commands::cmd_get_enriched_folders,
            commands::cmd_update_folder_order,
            commands::cmd_create_group,
            commands::cmd_update_group,
            commands::cmd_delete_group,
            commands::cmd_assign_folder_to_group,
            commands::cmd_update_group_order,
            commands::cmd_get_groups,
            crypto_commands::cmd_get_encryption_capabilities,
            crypto_commands::cmd_get_crypto_inventory,
            crypto_commands::cmd_get_encryption_settings,
            crypto_commands::cmd_update_encryption_settings,
            crypto_commands::cmd_create_vault,
            crypto_commands::cmd_unlock_vault,
            crypto_commands::cmd_change_vault_passphrase,
            crypto_commands::cmd_lock_vault,
            crypto_commands::cmd_record_vault_activity,
            crypto_commands::cmd_stage_file_passphrase,
            crypto_commands::cmd_get_vault_status,
            crypto_commands::cmd_export_vault_recovery,
            crypto_commands::cmd_import_vault_recovery,
            crypto_commands::cmd_verify_vault_recovery,
            crypto_commands::cmd_generate_recovery_key,
            crypto_commands::cmd_get_file_encryption_info,
        ])
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            // Explain the failure instead of exiting without a trace. Local
            // data is left exactly as it was; nothing here tries to repair it.
            startup_failure::report(&error.to_string());
            std::process::exit(1);
        }
    };

    let graceful_sync_exit_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    app.run(move |app_handle, event| {
        bootstrap::shutdown::handle_event(app_handle, event, &graceful_sync_exit_started);
    });
}
