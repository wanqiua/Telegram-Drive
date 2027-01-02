//! FFmpeg discovery, input preparation, process limits and kill-and-wait.
use super::*;

/// HLS segment duration in seconds.
pub(super) const HLS_SEGMENT_TIME: u32 = 4;

/// Detect FFmpeg availability. Tries sidecar first, then PATH.
pub async fn detect_ffmpeg(app_handle: &tauri::AppHandle) -> Option<PathBuf> {
    // 1. Try sidecar binary in the app's resource directory
    if let Ok(resource_dir) = app_handle.path().resource_dir() {
        #[cfg(target_os = "windows")]
        let sidecar_name = "ffmpeg.exe";
        #[cfg(not(target_os = "windows"))]
        let sidecar_name = "ffmpeg";

        let sidecar_path: PathBuf = resource_dir.join(sidecar_name);
        if sidecar_path.exists() {
            match test_ffmpeg(&sidecar_path).await {
                Ok(true) => {
                    log::info!("Transcode: Found FFmpeg sidecar at {:?}", sidecar_path);
                    return Some(sidecar_path);
                }
                Ok(false) => {
                    log::warn!(
                        "Transcode: FFmpeg sidecar at {:?} failed version check",
                        sidecar_path
                    );
                }
                Err(e) => {
                    log::warn!("Transcode: FFmpeg sidecar check error: {}", e);
                }
            }
        }
    }

    // 2. Fallback to PATH
    detect_path_ffmpeg().await
}

pub(crate) async fn detect_path_ffmpeg() -> Option<PathBuf> {
    if let Ok(configured) = std::env::var("TELEGRAM_DRIVE_TEST_FFMPEG") {
        let configured = PathBuf::from(configured);
        match test_ffmpeg(&configured).await {
            Ok(true) => {
                log::info!("Transcode: Found FFmpeg at configured test path");
                return Some(configured);
            }
            Ok(false) => log::warn!("Transcode: configured FFmpeg test path failed version check"),
            Err(error) => log::warn!("Transcode: configured FFmpeg test path failed: {}", error),
        }
    }
    match test_ffmpeg(Path::new("ffmpeg")).await {
        Ok(true) => {
            log::info!("Transcode: Found FFmpeg on PATH");
            Some(PathBuf::from("ffmpeg"))
        }
        Ok(false) => {
            log::warn!("Transcode: FFmpeg not found on PATH or version check failed");
            None
        }
        Err(e) => {
            log::warn!("Transcode: FFmpeg not available on PATH: {}", e);
            None
        }
    }
}

pub(super) async fn test_ffmpeg(path: &Path) -> Result<bool, String> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::process_util::hide_console(&mut command);
    let output = command
        .output()
        .await
        .map_err(|e| format!("Failed to run ffmpeg: {}", e))?;

    Ok(output.status.success())
}

// ── Source Cache (Phase 2) ──────────────────────────────────────────────

pub(super) struct HlsVariant<'a> {
    pub(super) input_path: &'a Path,
    pub(super) output_dir: &'a Path,
    pub(super) quality: &'a QualityPreset,
    pub(super) duration_secs: Option<f64>,
}

/// Cached originals use .mp4 for every container. FFmpeg rejects the
/// MOV-only options on Matroska/WebM, so inspect the actual leading box.
pub(crate) async fn ffmpeg_input(
    executable: &Path,
    input: &Path,
) -> Result<tokio::process::Command, String> {
    use tokio::io::AsyncReadExt;
    let mut header = [0; 8];
    tokio::fs::File::open(input)
        .await
        .map_err(|e| e.to_string())?
        .read_exact(&mut header)
        .await
        .map_err(|e| format!("Invalid video input: {e}"))?;
    let mov = matches!(
        &header[4..],
        b"ftyp"
            | b"moov"
            | b"mdat"
            | b"wide"
            | b"free"
            | b"skip"
            | b"pnot"
            | b"uuid"
            | b"styp"
            | b"pdin"
    );
    let mut cmd = tokio::process::Command::new(executable);
    crate::process_util::hide_console(&mut cmd);
    cmd.args([
        "-y",
        "-nostdin",
        "-protocol_whitelist",
        "file,pipe",
        "-max_alloc",
        "268435456",
    ]);
    if mov {
        cmd.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
    }
    cmd.arg("-i").arg(input);
    Ok(cmd)
}

/// Run FFmpeg to generate a single HLS variant.
pub(super) async fn run_transcode(
    ffmpeg_path: &Path,
    variant: HlsVariant<'_>,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    progress_callback: impl Fn(f32),
    account: &AccountGuard,
) -> Result<(), String> {
    let HlsVariant {
        input_path,
        output_dir,
        quality,
        duration_secs,
    } = variant;
    account.validate()?;
    // Create output directory
    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("Failed to create HLS output dir: {}", e))?;

    let playlist_path = output_dir.join("index.m3u8");
    let segment_pattern = output_dir.join("segment_%03d.ts");

    let mut cmd = ffmpeg_input(ffmpeg_path, input_path).await?;
    // Explicit stream mapping: first video, optional audio, no subtitles/data
    cmd.arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-sn") // No subtitles
        .arg("-dn") // No data streams
        .arg("-vf")
        .arg(quality.scale_filter)
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-crf")
        .arg("23")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg(format!("{}k", quality.audio_bitrate_k))
        .arg("-maxrate")
        .arg(format!("{}k", quality.video_bitrate_k))
        .arg("-bufsize")
        .arg(format!("{}k", quality.video_bitrate_k * 2))
        .arg("-f")
        .arg("hls")
        .arg("-hls_time")
        .arg(HLS_SEGMENT_TIME.to_string())
        .arg("-hls_playlist_type")
        .arg("vod")
        .arg("-hls_segment_filename")
        .arg(&segment_pattern)
        .arg(&playlist_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn FFmpeg: {}", e))?;
    let stderr = child.stderr.take().ok_or("No stderr pipe")?;

    // Parse FFmpeg progress from stderr, filter error lines inline for memory efficiency
    let stderr_reader = tokio::io::BufReader::new(stderr);
    let mut lines = stderr_reader.lines();
    let mut last_progress = 0f32;
    let mut stderr_error_lines: Vec<String> = Vec::new();

    let parse_result: Result<(), String> = loop {
        tokio::select! {
            _ = async { loop { if account.validate().is_err() { break; } tokio::time::sleep(std::time::Duration::from_millis(200)).await; } } => {
                let _ = child.kill().await; let _ = child.wait().await;
                let _ = std::fs::remove_dir_all(output_dir);
                break Err("ACCOUNT_CHANGED".into());
            }
            _ = &mut *cancel_rx => {
                // Kill the FFmpeg process
                let _ = child.kill().await;
                let _ = child.wait().await;
                // Clean up partial output
                let _ = std::fs::remove_dir_all(output_dir);
                break Err("Cancelled".to_string());
            }
            line_result = lines.next_line() => {
                match line_result {
                    Ok(Some(line)) => {
                        // Only store lines containing 'error' (case-insensitive) — avoids
                        // collecting thousands of progress lines for successful transcodes
                        if line.to_lowercase().contains("error") {
                            if stderr_error_lines.len() == 32 { stderr_error_lines.remove(0); }
                            stderr_error_lines.push(line.chars().take(2048).collect());
                        }

                        // Parse time=HH:MM:SS.MS from FFmpeg stderr
                        if let Some(time_str) = line.split("time=").nth(1) {
                            let time_str = time_str.split_whitespace().next().unwrap_or("0");
                            let secs = parse_time_to_secs(time_str);
                            if let Some(dur) = duration_secs {
                                if dur > 0.0 {
                                    let pct = (secs / dur) as f32;
                                    if (pct - last_progress).abs() > 0.01 {
                                        last_progress = pct.clamp(0.0, 0.99);
                                        progress_callback(last_progress);
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(e) => {
                        log::warn!("Transcode: stderr read error: {}", e);
                        break Ok(());
                    }
                }
            }
        }
    };

    // Wait for the process to finish (if not cancelled)
    let status = child
        .wait()
        .await
        .map_err(|e| format!("FFmpeg wait error: {}", e))?;

    // Check for cancellation or earlier error
    parse_result?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(output_dir);
        let tail_msg = if stderr_error_lines.is_empty() {
            String::new()
        } else {
            format!("\nFFmpeg error lines:\n{}", stderr_error_lines.join("\n"))
        };
        return Err(format!(
            "FFmpeg exited with code {:?}{}",
            status.code(),
            tail_msg
        ));
    }

    account.validate()?;
    if let Err(error) = validate_hls_output(output_dir) {
        let _ = std::fs::remove_dir_all(output_dir);
        return Err(error);
    }

    log::info!("Transcode: Generated HLS variant at {:?}", output_dir);
    Ok(())
}

pub(super) fn parse_time_to_secs(time: &str) -> f64 {
    let parts: Vec<&str> = time.split(':').collect();
    if parts.len() == 3 {
        let h: f64 = parts[0].parse().unwrap_or(0.0);
        let m: f64 = parts[1].parse().unwrap_or(0.0);
        let s: f64 = parts[2].parse().unwrap_or(0.0);
        h * 3600.0 + m * 60.0 + s
    } else {
        0.0
    }
}

// ── Execute Full Transcode Pipeline ─────────────────────────────────────
