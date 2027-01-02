//! Bounded image and child-process decoders retain caller leases until completion.
#[cfg(feature = "native-e2e")]
use super::DecodeObservation;
use super::{coordination::ActivePath, THUMB_OUTPUT_LIMIT, THUMB_SOURCE_LIMIT};
use crate::workspace::AccountGuard;
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::Semaphore;

pub(super) fn video_format(mime: &str) -> Option<&'static str> {
    match mime {
        "video/mp4" | "video/quicktime" | "video/x-m4v" => Some("mov"),
        "video/webm" | "video/x-matroska" => Some("matroska"),
        "video/x-msvideo" => Some("avi"),
        _ => None,
    }
}

static THUMBNAIL_DECODERS: OnceLock<Arc<Semaphore>> = OnceLock::new();
#[cfg(feature = "native-e2e")]
#[derive(Clone)]
pub(crate) struct VideoFixtureClock {
    pub ready: PathBuf,
    pub delay_ms: u64,
}
#[derive(Clone)]
pub(crate) enum ThumbnailInput {
    #[cfg(desktop)]
    Heic(crate::heic::Tools),
    Image,
    Video {
        executable: PathBuf,
        format: &'static str,
        #[cfg(feature = "native-e2e")]
        fixture: Option<VideoFixtureClock>,
    },
}
/// The permit and all caller leases move into the blocking job. Dropping a
/// waiting caller cannot permit another decode or a clear before this one ends.
pub(crate) async fn render_thumbnail<H: Send + 'static>(
    input: PathBuf,
    destination: PathBuf,
    account: Option<AccountGuard>,
    kind: ThumbnailInput,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    holds: H,
    cache_token: Option<String>,
) -> Result<PathBuf, String> {
    let permit = THUMBNAIL_DECODERS
        .get_or_init(|| Arc::new(Semaphore::new(3)))
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "Thumbnail service stopped")?;
    #[cfg(desktop)]
    let heic_permit = if matches!(kind, ThumbnailInput::Heic(_)) {
        Some(
            crate::heic::DECODERS
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "Decoder stopped")?,
        )
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _holds = holds;
        #[cfg(desktop)]
        let _heic_permit = heic_permit;
        #[cfg(feature = "native-e2e")]
        let _observation = DecodeObservation::new();
        let check = || -> Result<(), String> {
            if cancelled() {
                return Err("CANCELLED".into());
            }
            if let Some(account) = &account {
                account.validate()?;
            }
            Ok(())
        };
        check()?;
        let metadata = std::fs::symlink_metadata(&input).map_err(|e| e.to_string())?;
        if !metadata.file_type().is_file() || metadata.len() > THUMB_SOURCE_LIMIT {
            return Err("THUMBNAIL_UNAVAILABLE".into());
        }
        let token = cache_token.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let temporary = destination.with_extension(format!("{token}.part"));
        let _partial = ActivePath::new(temporary.clone(), token.clone(), true);
        let image_input = match kind {
            ThumbnailInput::Image => input.clone(),
            #[cfg(desktop)]
            ThumbnailInput::Heic(tools) => {
                crate::heic::decode(&input, &temporary, &tools, (480, 360), check)?;
                temporary.clone()
            }
            ThumbnailInput::Video {
                executable,
                format,
                #[cfg(feature = "native-e2e")]
                fixture,
            } => {
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                drop(options.open(&temporary).map_err(|e| e.to_string())?);
                let mut command = std::process::Command::new(executable);
                command.args([
                    "-nostdin",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-max_alloc",
                    "67108864",
                    "-threads",
                    "1",
                    "-max_pixels",
                    "16777216",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-probesize",
                    "1048576",
                    "-analyzeduration",
                    "1000000",
                    "-f",
                    format,
                ]);
                if format == "mov" {
                    command.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
                }
                command
                    .arg("-i")
                    .arg(&input)
                    .args([
                        "-map",
                        "0:v:0",
                        "-an",
                        "-sn",
                        "-dn",
                        "-frames:v",
                        "1",
                        "-vf",
                        "scale=480:360:force_original_aspect_ratio=decrease",
                        "-threads",
                        "1",
                        "-c:v",
                        "mjpeg",
                        "-f",
                        "image2",
                        "-update",
                        "1",
                        "-fs",
                        "1048576",
                    ])
                    .arg(&temporary)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(feature = "native-e2e")]
                if let Some(clock) = &fixture {
                    command.env("TD_E2E_VIDEO_READY", &clock.ready)
                        .env("TD_E2E_VIDEO_READY_DELAY_MS", clock.delay_ms.to_string());
                }
                crate::process_util::hide_console_blocking(&mut command);
                #[cfg(feature = "native-e2e")]
                let spawning = std::time::Instant::now();
                let mut child = command
                    .spawn()
                    .map_err(|_| "THUMBNAIL_UNAVAILABLE: FFmpeg unavailable")?;
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                #[cfg(feature = "native-e2e")]
                let fixture_started = std::time::Instant::now();
                #[cfg(feature = "native-e2e")]
                let fixture_spawn_seconds = spawning.elapsed().as_secs_f64();
                #[cfg(feature = "native-e2e")]
                let mut fixture_ready = None;
                loop {
                    #[cfg(feature = "native-e2e")]
                    let current_deadline = if let Some(clock) = &fixture {
                        if fixture_ready.is_none() && std::fs::read_to_string(&clock.ready)
                            .is_ok_and(|value| value == child.id().to_string()) {
                            let ready = std::time::Instant::now();
                            fixture_ready = Some(ready);
                            eprintln!("Controlled video timing: spawn_seconds={fixture_spawn_seconds:.6}, readiness_seconds={:.6}", fixture_started.elapsed().as_secs_f64());
                        }
                        fixture_ready.unwrap_or(fixture_started) + Duration::from_secs(120)
                    } else { deadline };
                    #[cfg(not(feature = "native-e2e"))]
                    let current_deadline = deadline;
                    if check().is_err() || std::time::Instant::now() >= current_deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("CANCELLED: Thumbnail extraction stopped".into());
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if !status.success() {
                                return Err("THUMBNAIL_UNAVAILABLE".into());
                            }
                            break;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(error.to_string());
                        }
                    }
                }
                if std::fs::metadata(&temporary)
                    .map_err(|e| e.to_string())?
                    .len()
                    > THUMB_OUTPUT_LIMIT
                {
                    return Err("THUMBNAIL_UNAVAILABLE".into());
                }
                temporary.clone()
            }
        };
        let mut reader = image::ImageReader::open(&image_input)
            .map_err(|e| e.to_string())?
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(64 * 1024 * 1024);
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        reader.limits(limits);
        let image = reader
            .decode()
            .map_err(|_| "THUMBNAIL_UNAVAILABLE")?
            .thumbnail(480, 360)
            .to_rgb8();
        if image_input == temporary {
            std::fs::remove_file(&temporary).map_err(|e| e.to_string())?;
        }
        // Frame extraction used the private partial; encode to a separate private
        // output so reading it cannot conflict with truncating the same file.
        let output_path = destination.with_extension(format!("{}.part", uuid::Uuid::new_v4()));
        let _output_partial = ActivePath::new(output_path.clone(), token, true);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&output_path).map_err(|e| e.to_string())?;
        image
            .write_to(&mut output, image::ImageFormat::Jpeg)
            .map_err(|e| e.to_string())?;
        output.sync_all().map_err(|e| e.to_string())?;
        if output.metadata().map_err(|e| e.to_string())?.len() > THUMB_OUTPUT_LIMIT {
            return Err("THUMBNAIL_UNAVAILABLE".into());
        }
        drop(output);
        check()?;
        std::fs::rename(&output_path, &destination).map_err(|e| e.to_string())?;
        if let Err(error) = check() {
            let _ = std::fs::remove_file(&destination);
            return Err(error);
        }
        Ok(destination)
    })
    .await
    .map_err(|e| e.to_string())?
}
