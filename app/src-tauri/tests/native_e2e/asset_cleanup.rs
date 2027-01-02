//! Real decoder cancellation and cache clear share the source cleanup boundary.
use super::*;

#[test]
fn clearing_thumbnails_serializes_canceled_source_unlink_and_preserves_pins() {
    let fixture = Fixture::new();
    thumbnail_video_fixture(&fixture, "frame-wait");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let limit = 2 * 1024 * 1024
        + std::fs::metadata(fixture.path("video.bin")).unwrap().len()
        + std::fs::metadata(fixture.path("ffmpeg-frame.jpg"))
            .unwrap()
            .len();
    app.ok(json!({
        "command":"asset_limits", "previews":1_000_000, "thumbnails":limit,
        "cleanupRace":true, "owner":"101"
    }));
    app.ok(json!({
        "command":"asset_start", "owner":"101", "source":"video.bin",
        "thumbnail":true, "video":true, "ffmpeg":ffmpeg_helper_name(), "fixtureVideoClock":true
    }));
    let deadline = Instant::now() + VIDEO_FIXTURE_READINESS;
    while !fixture.path("ffmpeg-frame-ready").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_video_fixture_child_alive(&fixture);
    let second = app.ok(json!({
        "command":"asset_read", "owner":"101", "id":2, "source":"video.bin",
        "thumbnail":true, "thumbnailSource":"ffmpeg-frame.jpg", "video":true,
        "ffmpeg":ffmpeg_helper_name()
    }));
    let pinned = PathBuf::from(second["path"].as_str().unwrap());
    assert!(pinned.is_file());
    std::fs::write(pinned.with_extension("pin"), b"pinned").unwrap();
    assert_video_fixture_child_alive(&fixture);

    app.ok(json!({"command":"asset_clear","owner":"101","category":"thumbnails"}));
    assert!(app
        .failure(json!({"command":"asset_finish"}))
        .contains("CANCELLED"));
    let observed = app.ok(json!({"command":"asset_status","cleanupRace":true}));
    assert_eq!(observed["unregistered"], true, "{observed}");
    assert_eq!(observed["clearEntered"], true, "{observed}");
    assert_eq!(observed["snapshot"], true, "{observed}");
    assert_eq!(observed["removed"], true, "{observed}");
    assert_eq!(observed["error"], Value::Null, "{observed}");
    assert!(!Path::new(observed["path"].as_str().unwrap()).exists());
    assert!(pinned.is_file());
    assert!(pinned.with_extension("pin").is_file());
    assert_decoder_stopped(&fixture);

    let next = app.ok(json!({
        "command":"asset_read", "owner":"101", "id":3, "source":"video.bin",
        "thumbnail":true, "thumbnailSource":"ffmpeg-frame.jpg", "video":true,
        "ffmpeg":ffmpeg_helper_name()
    }));
    let next = PathBuf::from(next["path"].as_str().unwrap());
    assert!(next.is_file());
    assert_ne!(next, pinned, "The I/O control needs a separate cache file");
    assert!(
        !next.with_extension("pin").exists(),
        "The I/O control must be unpinned"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let _busy = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&next)
            .unwrap();
        let failure =
            app.failure(json!({"command":"asset_clear","owner":"101","category":"thumbnails"}));
        assert!(failure.contains("os error 32"), "{failure}");
        assert!(next.is_file(), "A failed delete must preserve the file");
    }
    app.stop();
}

fn assert_decoder_stopped(fixture: &Fixture) {
    let pid: u32 = std::fs::read_to_string(fixture.path("ffmpeg-pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    #[cfg(unix)]
    assert!(!Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success());
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !handle.is_null() {
            let mut code = 0;
            let observed = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            assert!(
                observed != 0 && code != 259,
                "The controlled decoder is still alive"
            );
        }
    }
}
