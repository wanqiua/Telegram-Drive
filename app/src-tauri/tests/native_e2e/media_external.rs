use super::{Backend, Fixture};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[tokio::test]
async fn external_player_playlist_replacement_preserves_an_independent_internal_hls_session() {
    let fixture = Fixture::new();
    fixture.write("media-player-fixture", b"");
    let executable = fixture.path(if cfg!(windows) { "mpv.exe" } else { "mpv" });
    std::fs::copy(env!("CARGO_BIN_EXE_native-e2e-heic-helper"), &executable).unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let sources = super::media_hls::sources(&fixture);
    let internal = app.ok(json!({"command":"start_media_hls_fixture","owner":"101",
        "sources":sources,"ffmpeg":super::media_hls::ffmpeg()}));
    app.ok(json!({"command":"start_media_direct_fixture","owner":"101", "sources":sources}));
    app.ok(json!({"command":"external_player_fixture","owner":"101"}));
    let start = Instant::now();
    while !fixture.path("media-player-target").is_file() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    let target = String::from_utf8(fixture.read("media-player-target")).unwrap();
    assert!(
        target.starts_with("http://127.0.0.1:") || target.starts_with("http://localhost:"),
        "{target}"
    );
    assert!(target.contains("/media-playlist/"), "{target}");
    assert!(target.contains("/index.m3u?token="), "{target}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(http.get(&target).send().await.unwrap().status(), 200);
    app.ok(json!({"command":"external_player_fixture","owner":"101"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if String::from_utf8(fixture.read("media-player-target")).unwrap() != target {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(http.get(&target).send().await.unwrap().status(), 404);
    assert_eq!(
        http.get(internal["playlist_url"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    app.ok(json!({"command":"seed_account","owner":202}));
    assert!(app
        .failure(json!({"command":"external_player_fixture","owner":"101"}))
        .contains("ACCOUNT_CHANGED"));
    app.stop();
}

// The native child runs the production command and retains a real produced file.
// Only the player is a process sink; these journeys do not establish decoding.
const AUTHENTIC_MEDIA: &[u8] = b"authenticated application-produced video";

fn local_player() -> (Fixture, Backend) {
    let fixture = Fixture::new();
    fixture.write("media-player-fixture", b"");
    fixture.write("authentic.part", AUTHENTIC_MEDIA);
    std::fs::copy(
        env!("CARGO_BIN_EXE_native-e2e-heic-helper"),
        fixture.path(if cfg!(windows) { "mpv.exe" } else { "mpv" }),
    )
    .unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"capture_account","owner":"101"}));
    app.ok(json!({
        "command":"publish_download","source":"authentic.part",
        "destination":"download.mp4","policy":"replace"
    }));
    (fixture, app)
}

fn hold_local_player(fixture: &Fixture, app: &mut Backend) {
    app.ok(json!({
        "command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","hold":true,"id":"handoff"
    }));
    let observation: serde_json::Value =
        serde_json::from_slice(&fixture.read("external-handoff.started")).unwrap();
    assert_eq!(observation["leases"], 1);
    assert_eq!(
        Path::new(observation["target"].as_str().unwrap()),
        fixture.path("download.mp4").canonicalize().unwrap()
    );
    assert!(!fixture.path("media-player-target").exists());
}

#[test]
fn external_local_dispatch_keeps_authenticated_file_through_a_real_player_child() {
    let (fixture, mut app) = local_player();
    hold_local_player(&fixture, &mut app);
    fixture.write("external-handoff.release", b"continue");
    app.ok(json!({"command":"vault_prepare_finish","id":"handoff"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture.path("media-player-target").is_file() {
        assert!(
            Instant::now() < deadline,
            "Player child did not record the target"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let target = String::from_utf8(fixture.read("media-player-target")).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), AUTHENTIC_MEDIA);
    app.stop();
}

#[test]
fn external_local_dispatch_refuses_a_file_replaced_after_initial_validation() {
    let (fixture, mut app) = local_player();
    hold_local_player(&fixture, &mut app);
    fixture.write("replacement.mp4", b"unverified replacement video");
    std::fs::rename(
        fixture.path("replacement.mp4"),
        fixture.path("download.mp4"),
    )
    .unwrap();
    fixture.write("external-handoff.release", b"continue");
    assert!(app
        .failure(json!({"command":"vault_prepare_finish","id":"handoff"}))
        .contains("FILE_OPEN_REFUSED"));
    assert!(!fixture.path("media-player-target").exists());
    assert_eq!(
        fixture.read("download.mp4"),
        b"unverified replacement video"
    );
    app.stop();
}

#[test]
fn external_local_dispatch_refuses_cache_invalidation_after_initial_validation() {
    let (fixture, mut app) = local_player();
    hold_local_player(&fixture, &mut app);
    app.ok(json!({"command":"external_player_fixture_invalidate","owner":"101"}));
    fixture.write("external-handoff.release", b"continue");
    assert!(app
        .failure(json!({"command":"vault_prepare_finish","id":"handoff"}))
        .contains("FILE_OPEN_REFUSED"));
    assert!(!fixture.path("media-player-target").exists());
    assert_eq!(fixture.read("download.mp4"), AUTHENTIC_MEDIA);
    app.stop();
}

#[test]
fn external_local_dispatch_rejects_account_change_before_player_start() {
    let (fixture, mut app) = local_player();
    hold_local_player(&fixture, &mut app);
    app.ok(json!({"command":"seed_account","owner":202}));
    fixture.write("external-handoff.release", b"continue");
    assert!(app
        .failure(json!({"command":"vault_prepare_finish","id":"handoff"}))
        .contains("ACCOUNT_CHANGED"));
    assert!(!fixture.path("media-player-target").exists());
    app.stop();
}

#[test]
fn external_player_handoff_passes_global_start_time_to_each_supported_player() {
    let (fixture, mut app) = local_player();
    for (program, expected) in [
        ("mpv", "--start=2729.250"),
        ("vlc", "--start-time=2729.250"),
        ("potplayermini64", "/seek=00:45:29.250"),
    ] {
        let name = if cfg!(windows) {
            format!("{program}.exe")
        } else {
            program.to_string()
        };
        std::fs::copy(
            env!("CARGO_BIN_EXE_native-e2e-heic-helper"),
            fixture.path(&name),
        )
        .unwrap();
        let recorded = fixture.path("media-player-args.json");
        let _ = std::fs::remove_file(&recorded);
        app.ok(json!({"command":"external_player_fixture","owner":"101",
            "localPath":"download.mp4","program":program,"mode":"online","positionSecs":2729.25}));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !recorded.is_file() {
            assert!(
                Instant::now() < deadline,
                "Player child did not receive arguments"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let args: Vec<String> = serde_json::from_slice(&std::fs::read(recorded).unwrap()).unwrap();
        assert!(
            args.iter().any(|value| value == expected),
            "Missing global start position: {args:?}"
        );
        if program == "potplayermini64" {
            assert!(
                args.iter().any(|value| value == "/current"),
                "PotPlayer must reuse an existing instance: {args:?}"
            );
        } else {
            assert!(
                !args.iter().any(|value| value == "/current"),
                "Only PotPlayer receives /current: {args:?}"
            );
        }
        assert_eq!(std::fs::read(&args[0]).unwrap(), AUTHENTIC_MEDIA);
    }
    app.stop();
}

#[test]
fn external_player_handoff_reports_fast_failure_without_exposing_the_stream_capability() {
    let (fixture, mut app) = local_player();
    fixture.write("media-player-failure", b"fail");
    let before = Instant::now();
    let failure = app.failure(json!({"command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","mode":"online","positionSecs":10}));
    assert!(
        before.elapsed() < Duration::from_secs(5),
        "Early player failure was not bounded"
    );
    let error: serde_json::Value = serde_json::from_str(&failure).expect("Structured player error");
    assert_eq!(error["stage"], "launch");
    assert_eq!(error["code"], "PLAYER_EXITED");
    assert!(!failure.contains("private-player-capability"));
    assert!(!failure.contains("http://"));
    assert!(!fixture.path("media-player-target").exists());
    app.stop();
}

#[tokio::test]
async fn external_player_handoff_online_failure_does_not_download_or_merge_sources() {
    let (fixture, mut app) = local_player();
    let sources = super::media_hls::sources(&fixture);
    fixture.write("hls-source-1.mp4", b"index is no longer a playable video");
    app.ok(json!({"command":"start_media_direct_fixture","owner":"101", "sources":sources}));
    let failure = app.failure(json!({"command":"external_player_fixture","owner":"101",
        "mode":"online","positionSecs":9.25,"streamMode":"full"}));
    let error: serde_json::Value = serde_json::from_str(&failure).expect("Structured stream error");
    assert_eq!(error["stage"], "prepare");
    assert_eq!(error["code"], "VIRTUAL_STRUCTURE_UNSUPPORTED");
    assert!(!failure.contains("http://"));
    assert!(!fixture.path("media-player-target").exists());
    assert_eq!(fixture.read("download.mp4"), AUTHENTIC_MEDIA);
    app.stop();
}

#[test]
fn external_player_handoff_refuses_stale_executable_without_touching_the_media() {
    let (fixture, mut app) = local_player();
    std::fs::remove_file(fixture.path(if cfg!(windows) { "mpv.exe" } else { "mpv" })).unwrap();
    let failure = app.failure(json!({"command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","mode":"online","positionSecs":10}));
    let error: serde_json::Value =
        serde_json::from_str(&failure).expect("Structured executable error");
    assert_eq!(error["stage"], "validate");
    assert_eq!(error["code"], "PLAYER_PATH_INVALID");
    assert!(!fixture.path("media-player-target").exists());
    assert_eq!(fixture.read("download.mp4"), AUTHENTIC_MEDIA);
    app.stop();
}

#[test]
fn external_player_handoff_cancel_prepared_download_prevents_os_dispatch() {
    let (fixture, mut app) = local_player();
    app.ok(json!({"command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","mode":"download","hold":true,"id":"handoff",
        "requestId":"handoff","positionSecs":10}));
    assert!(fixture.path("external-handoff.started").is_file());
    app.ok(json!({"command":"external_player_cancel_fixture","owner":"101","requestId":"handoff"}));
    let failure = app.failure(json!({"command":"vault_prepare_finish","id":"handoff"}));
    let error: serde_json::Value = serde_json::from_str(&failure).expect("Structured cancellation");
    assert_eq!(error["code"], "CANCELLED");
    assert!(!fixture.path("media-player-target").exists());
    assert_eq!(fixture.read("download.mp4"), AUTHENTIC_MEDIA);
    app.stop();
}

#[test]
fn external_player_handoff_cancel_before_registration_prevents_preparation_and_dispatch() {
    let (fixture, mut app) = local_player();
    let failure = app.failure(json!({"command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","mode":"online","requestId":"not-yet-started",
        "cancelBeforeOpen":true,"positionSecs":10}));
    let error: serde_json::Value =
        serde_json::from_str(&failure).expect("Structured early cancellation");
    assert_eq!(error["code"], "CANCELLED");
    assert!(!fixture.path("media-player-target").exists());
    assert!(!fixture.path("media-player-args.json").exists());
    assert_eq!(fixture.read("download.mp4"), AUTHENTIC_MEDIA);
    // A new logical request must not inherit a canceled predecessor's state.
    app.ok(json!({"command":"external_player_fixture","owner":"101",
        "localPath":"download.mp4","mode":"online","requestId":"independent-request",
        "cancelBeforeOpen":true,"cancelRequestId":"different-not-yet-started","positionSecs":10}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture.path("media-player-target").is_file() {
        assert!(
            Instant::now() < deadline,
            "Independent player request was canceled"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        std::fs::read(String::from_utf8(fixture.read("media-player-target")).unwrap()).unwrap(),
        AUTHENTIC_MEDIA
    );
    app.stop();
}
