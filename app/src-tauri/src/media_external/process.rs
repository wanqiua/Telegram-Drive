//! Validate an actual player and observe its owned startup without exposing arguments.
use super::{preparation::Preparation, ExternalError};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub(super) fn executable(path: &str) -> Result<PathBuf, ExternalError> {
    let path = Path::new(path);
    let valid_name = player_kind(path).is_some();
    if !path.is_absolute() || !path.is_file() || !valid_name {
        return Err(ExternalError::new("validate", "PLAYER_PATH_INVALID"));
    }
    #[cfg(windows)]
    if path
        .extension()
        .is_none_or(|extension| !extension.eq_ignore_ascii_case("exe"))
    {
        return Err(ExternalError::new("validate", "PLAYER_PATH_INVALID"));
    }
    let resolved = path
        .canonicalize()
        .map_err(|_| ExternalError::new("validate", "PLAYER_PATH_INVALID"))?;
    if !resolved.is_file() || player_kind(&resolved).is_none() {
        return Err(ExternalError::new("validate", "PLAYER_PATH_INVALID"));
    }
    Ok(resolved)
}

fn player_kind(path: &Path) -> Option<&'static str> {
    match path.file_stem()?.to_str()?.to_ascii_lowercase().as_str() {
        "vlc" => Some("vlc"),
        "mpv" => Some("mpv"),
        "potplayermini" | "potplayermini64" => Some("potplayer"),
        _ => None,
    }
}

/// Whether the player honors its in-part start parameter when the target is a
/// plain playlist. Installed PotPlayer 26.10.21.0 ignores `/seek` for a
/// playlist target, so resume opens the target MP4 and appends the queue.
pub(super) fn supports_playlist_seek(executable: &Path) -> bool {
    !matches!(player_kind(executable), Some("potplayer"))
}

pub(super) fn detected() -> Vec<String> {
    let names = if cfg!(windows) {
        [
            "mpv.exe",
            "vlc.exe",
            "PotPlayerMini64.exe",
            "PotPlayerMini.exe",
        ]
    } else {
        ["mpv", "vlc", "PotPlayerMini64", "PotPlayerMini"]
    };
    let mut candidates = Vec::new();
    if let Some(search) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&search).filter(|directory| directory.is_absolute())
        {
            candidates.extend(names.iter().map(|name| directory.join(name)));
        }
    }
    #[cfg(windows)]
    for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(root)
            .map(PathBuf::from)
            .filter(|base| base.is_absolute())
        {
            for relative in [
                "VideoLAN/VLC/vlc.exe",
                "mpv/mpv.exe",
                "Programs/mpv/mpv.exe",
                "DAUM/PotPlayer/PotPlayerMini64.exe",
                "DAUM/PotPlayer/PotPlayerMini.exe",
                "PotPlayer/PotPlayerMini64.exe",
                "PotPlayer/PotPlayerMini.exe",
            ] {
                candidates.push(base.join(relative));
            }
        }
    }
    #[cfg(target_os = "macos")]
    candidates.extend([
        PathBuf::from("/Applications/VLC.app/Contents/MacOS/VLC"),
        PathBuf::from("/Applications/mpv.app/Contents/MacOS/mpv"),
    ]);
    let mut found = Vec::new();
    for candidate in candidates {
        let Some(path) = candidate.to_str() else {
            continue;
        };
        if let Ok(path) = executable(path) {
            let path = path.to_string_lossy().into_owned();
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

pub(super) async fn spawn_player(
    executable_path: &Path,
    target: &str,
    position: f64,
    append: bool,
    preparation: &Preparation,
) -> Result<(), ExternalError> {
    preparation.check("launch")?;
    let path = executable_path
        .to_str()
        .ok_or(ExternalError::new("validate", "PLAYER_PATH_INVALID"))?;
    let checked = executable(path)?;
    let kind =
        player_kind(&checked).ok_or(ExternalError::new("validate", "PLAYER_PATH_INVALID"))?;
    let mut command = tokio::process::Command::new(checked);
    // A single argument carries the target. Never interpolate a shell command.
    command.arg(target);
    if position > 0.0 {
        let argument = match kind {
            "mpv" => format!("--start={position:.3}"),
            "vlc" => format!("--start-time={position:.3}"),
            _ => {
                let millis = (position * 1000.0).round() as u64;
                format!(
                    "/seek={:02}:{:02}:{:02}.{:03}",
                    millis / 3_600_000,
                    millis / 60_000 % 60,
                    millis / 1000 % 60,
                    millis % 1000
                )
            }
        };
        command.arg(argument);
    }
    if kind == "potplayer" {
        // Installed PotPlayer 26.10.21.0 opens another process for a plain
        // target by default. `/current` forwards to the open instance and
        // still starts a new player when none exists.
        command.arg("/current");
        if append {
            command.arg("/add");
        }
    }
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::process_util::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|_| ExternalError::new("launch", "PLAYER_START_FAILED"))?;
    let observation = tokio::time::sleep(Duration::from_millis(600));
    tokio::pin!(observation);
    let early = tokio::select! {
        biased;
        error = preparation.interrupted("launch") => {
            let _ = child.kill().await; let _ = child.wait().await; return Err(error);
        },
        status = child.wait() => Some(status),
        _ = &mut observation => None,
    };
    match early {
        Some(Ok(status)) if status.success() => {
            // GUI players may successfully hand the request to an existing instance.
            preparation.check("launch")?;
        }
        Some(_) => return Err(ExternalError::new("launch", "PLAYER_EXITED")),
        None => {
            if let Err(error) = preparation.check("launch") {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(error);
            }
            tokio::spawn(async move {
                if let Ok(status) = child.wait().await {
                    if !status.success() {
                        log::info!("External player exited after dispatch: {:?}", status.code());
                    }
                }
            });
        }
    }
    Ok(())
}
