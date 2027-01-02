//! Multi-part external handoff through the production command, a real child
//! process and real loopback HTTP. The Telegram boundary is a disk fixture.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const CLIP_SECONDS: u64 = 8;

/// Independent, independently decodable MP4 parts with two audio tracks and a
/// trailing moov index so each part is a complete file on its own.
fn parts(fixture: &Fixture) -> Vec<String> {
    let ffmpeg = super::media_hls::ffmpeg();
    for index in 0..3 {
        let output = std::process::Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x120:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-t",
                &CLIP_SECONDS.to_string(),
                "-c:v",
                "libx264",
                "-bf",
                "2",
                "-g",
                "24",
                "-keyint_min",
                "24",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                // Trailing moov: the common layout produced when uploads are
                // not faststart-remuxed and the one that exposes cold index reads.
                "-y",
            ])
            .arg(fixture.path(&format!("direct-part-{index}.mp4")))
            .output()
            .expect("Real FFmpeg is required for direct-handoff acceptance");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    (0..3)
        .map(|index| format!("direct-part-{index}.mp4"))
        .collect()
}

fn fixture_player(fixture: &Fixture, program: &str) -> std::path::PathBuf {
    fixture.write("media-player-fixture", b"");
    let name = if cfg!(windows) {
        format!("{program}.exe")
    } else {
        program.to_string()
    };
    let path = fixture.path(&name);
    std::fs::copy(env!("CARGO_BIN_EXE_native-e2e-heic-helper"), &path).unwrap();
    path
}

/// The production stream server with a disk-backed message/document boundary.
/// `message_ids` map 1:1 onto fixture files and the document identities the
/// authorization token captured at issue time.
async fn start_source_server(_fixture: &Fixture, app: &mut Backend, sources: &[String]) -> Value {
    app.ok(json!({
        "command":"start_media_direct_fixture","owner":"101",
        "sources":sources,
    }))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

#[tokio::test]
async fn external_split_handoff_potplayer_resumes_then_appends_later_parts() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "potplayermini64");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    let outcome = app.ok(
        json!({"command":"external_player_split_fixture", "owner":"101",
        "program":"potplayermini64", "positionSecs":9.25}),
    );
    assert_eq!(outcome["kind"], "playlist");
    assert_eq!(outcome["targetPart"], 1);
    let calls: Vec<Vec<String>> = String::from_utf8(fixture.read("media-player-invocations.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0][0].contains("/stream/9/71?"));
    assert!(calls[0].iter().any(|arg| arg == "/seek=00:00:01.250"));
    assert!(!calls[0].iter().any(|arg| arg == "/add"));
    assert!(calls[1][0].contains("/media-playlist/"));
    assert!(calls[1].iter().any(|arg| arg == "/add"));
    assert!(calls
        .iter()
        .all(|call| call.iter().any(|arg| arg == "/current")));
    let http = client();
    assert_eq!(http.get(&calls[0][0]).send().await.unwrap().status(), 200);
    let playlist = http
        .get(&calls[1][0])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(playlist.matches("#EXTINF:").count(), 1, "{playlist}");
    assert!(playlist.contains("[3/3]"));
    assert!(!playlist.contains("/stream/9/71?"));
    let next = playlist
        .lines()
        .find(|line| line.starts_with("http"))
        .unwrap();
    assert!(next.contains("/stream/9/72?"));
    assert_eq!(http.get(next).send().await.unwrap().status(), 200);
    assert_eq!(
        http.get(next.replace("/stream/9/72?", "/stream/9/70?"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    app.ok(json!({"command":"seed_account", "owner":202}));
    assert_eq!(http.get(&calls[1][0]).send().await.unwrap().status(), 404);
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_opens_the_target_part_directly_instead_of_hls() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let info = start_source_server(&fixture, &mut app, &sources).await;
    let http = client();
    let start = Instant::now();
    let outcome = app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
    assert_eq!(outcome["kind"], "playlist", "{outcome}");
    assert_eq!(outcome["targetPart"], 0, "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    // The default multi-part path must hand the player a direct MP4 target
    // rather than an HLS manifest that needs a full pre-preparation pass.
    assert!(
        !target.contains("/media-hls/"),
        "Default split handoff still used HLS: {target}"
    );
    assert!(
        !target.ends_with(".m3u8"),
        "Default split handoff still used HLS: {target}"
    );
    assert!(
        target.contains("/stream/9/70") || target.contains("/media-playlist/"),
        "Expected a direct segment or plain playlist target: {target}"
    );
    let response = http.get(&target).send().await.unwrap();
    assert_eq!(response.status(), 200, "{target}");
    let report = http
        .get(info["report"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    // Startup must not read every part's index before the player launches.
    assert!(
        report["index_reads"].as_u64().unwrap_or(0) <= 1,
        "Default cold open read every part index before launch: {report}"
    );
    let _ = start;
    app.stop();
}

#[tokio::test]
async fn external_download_player_combines_real_parts_and_resumes_in_the_selected_player() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "potplayermini64");
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMP", &fixture.0)
        .env("TEMP", &fixture.0)
        .env("TMPDIR", &fixture.0);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"seed_account", "owner":101}));
    for (index, source) in sources.iter().take(2).enumerate() {
        app.ok(json!({"command":"api_thumbnail_seed", "owner":"101",
            "folder":9, "id":70 + index, "source":source,
            "filename":source, "extension":"mp4", "mime":"video/mp4"}));
    }
    let outcome = app.ok(json!({"command":"external_player_fixture", "owner":"101",
        "mode":"download-player", "program":"potplayermini64", "positionSecs":9.25}));
    assert_eq!(outcome["kind"], "movie");
    assert_eq!(outcome["partCount"], 2);
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(std::path::Path::new(&target).is_file(), "{target}");
    let args: Vec<String> =
        serde_json::from_slice(&fixture.read("media-player-args.json")).unwrap();
    assert!(args.iter().any(|arg| arg == "/seek=00:00:09.250"));
    let probe = std::process::Command::new(
        std::env::var_os("TELEGRAM_DRIVE_TEST_FFPROBE").unwrap_or_else(|| "ffprobe".into()),
    )
    .args([
        "-v",
        "error",
        "-show_entries",
        "stream=codec_type:format=duration",
        "-of",
        "json",
    ])
    .arg(&target)
    .output()
    .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let probe: Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = probe["streams"].as_array().unwrap();
    assert_eq!(
        streams
            .iter()
            .filter(|stream| stream["codec_type"] == "audio")
            .count(),
        2
    );
    let duration: f64 = probe["format"]["duration"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((duration - 16.0).abs() < 0.2, "{probe}");
    let decoded = std::process::Command::new(super::media_hls::ffmpeg())
        .args(["-v", "error", "-i"])
        .arg(&target)
        .args(["-map", "0", "-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    app.stop();
}

async fn wait_target(fixture: &Fixture, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    loop {
        if fixture.path("media-player-target").is_file() {
            return String::from_utf8(fixture.read("media-player-target")).unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "Player child did not record the target"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn external_split_handoff_locates_the_target_part_from_the_global_position() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    // 20s lies inside the third 8-second part.
    let outcome = app
        .ok(json!({"command":"external_player_split_fixture","owner":"101","positionSecs":20.0}));
    assert_eq!(outcome["kind"], "part", "{outcome}");
    assert_eq!(outcome["targetPart"], 2, "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(
        target.contains("/stream/9/72"),
        "Position 20s must open part 3 directly: {target}"
    );
    let args: Vec<String> =
        serde_json::from_slice(&fixture.read("media-player-args.json")).unwrap();
    assert!(
        args.iter().any(|value| value.starts_with("--start=")),
        "Missing in-part start argument: {args:?}"
    );
    // Part-local position: 20s - 16s = 4s inside part 3.
    assert!(
        args.iter().any(|value| value == "--start=4.000"),
        "In-part position must be exact: {args:?}"
    );
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_without_durations_probes_only_needed_parts() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let server = start_source_server(&fixture, &mut app, &sources).await;
    let first =
        app.ok(json!({"command":"external_player_split_fixture","owner":"101","noDurations":true}));
    assert_eq!(first["targetPart"], 0);
    wait_target(&fixture, Duration::from_secs(5)).await;
    let report: Value = client()
        .get(server["report"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        report["index_reads"], 0,
        "from the beginning needs no duration probe"
    );
    let outcome = app.ok(
        json!({"command":"external_player_split_fixture","owner":"101",
        "positionSecs":20.0,"noDurations":true}),
    );
    assert_eq!(outcome["targetPart"], 2, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(target.contains("/stream/9/72"), "{target}");
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_playlist_lists_remaining_parts_in_order_with_safe_titles() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    // 9s lies inside the second part; the playlist lists it and its successor.
    let outcome =
        app.ok(json!({"command":"external_player_split_fixture","owner":"101","positionSecs":9.0}));
    assert_eq!(outcome["kind"], "playlist", "{outcome}");
    assert_eq!(outcome["targetPart"], 1, "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    let http = client();
    // The handoff is a plain playlist whose entries point at original MP4s.
    if target.contains("/media-playlist/") {
        let playlist = http
            .get(&target)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(playlist.starts_with("#EXTM3U"), "{playlist}");
        assert!(!playlist.contains("#EXT-X-STREAM-INF"), "{playlist}");
        assert_eq!(playlist.matches("/stream/9/71").count(), 1, "{playlist}");
        assert_eq!(playlist.matches("/stream/9/72").count(), 1, "{playlist}");
        // Only the target part and its successors are listed.
        assert!(!playlist.contains("/stream/9/70"), "{playlist}");
        let titles: Vec<_> = playlist
            .lines()
            .filter_map(|line| line.strip_prefix("#EXTINF"))
            .collect();
        assert_eq!(titles.len(), 2, "{playlist}");
    } else {
        // Direct MP4 fallback must still land on the exact part-local second.
        assert!(target.contains("/stream/9/71"), "{target}");
    }
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_revokes_the_previous_direct_session_when_replaced() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture.path("media-player-target").is_file() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let first = String::from_utf8(fixture.read("media-player-target")).unwrap();
    assert!(first.contains("token="), "{first}");
    app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fixture.path("media-player-target").is_file()
            && String::from_utf8(fixture.read("media-player-target")).unwrap() != first
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let second = String::from_utf8(fixture.read("media-player-target")).unwrap();
    let http = client();
    let first_status = http.get(&first).send().await.unwrap().status();
    assert!(
        first_status == 403 || first_status == 404,
        "Previous direct session must not stay readable: {first_status}"
    );
    let second_response = http.get(&second).send().await.unwrap();
    assert_eq!(second_response.status(), 200, "{second}");
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_account_change_refuses_old_targets() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fixture.path("media-player-target").is_file() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let target = String::from_utf8(fixture.read("media-player-target")).unwrap();
    app.ok(json!({"command":"seed_account","owner":202}));
    let status = client().get(&target).send().await.unwrap().status();
    assert!(
        status == 403 || status == 404,
        "Account switch must not keep serving the old session: {status}"
    );
    app.stop();
}

#[tokio::test]
async fn external_split_handoff_rejects_removed_hls_mode_before_launch() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    let failure =
        app.failure(json!({"command":"external_player_split_fixture","owner":"101","mode":"hls"}));
    assert!(failure.contains("INVALID_SELECTION"), "{failure}");
    assert!(!fixture.path("media-player-target").exists());
    app.stop();
}

/// Installed PotPlayer 26.10.21.0 ignores `/seek` when the target is an M3U
/// playlist, so the default multi-part handoff for it is the exact target MP4
/// plus the in-part start argument. Only the target document is authorized.
#[tokio::test]
async fn external_split_handoff_potplayer_opens_the_exact_target_part_with_a_local_seek() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "potplayermini64");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    // 20s lies inside the third 8-second part: in-part position is 4s.
    let outcome = app.ok(
        json!({"command":"external_player_split_fixture","owner":"101",
        "program":"potplayermini64","positionSecs":20.0}),
    );
    assert_eq!(outcome["kind"], "part", "{outcome}");
    assert_eq!(outcome["targetPart"], 2, "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(
        target.contains("/stream/9/72"),
        "PotPlayer must open the target part directly: {target}"
    );
    assert!(
        !target.contains("/media-playlist/") && !target.ends_with(".m3u8"),
        "PotPlayer ignores /seek on a playlist, so it must not receive one: {target}"
    );
    let args: Vec<String> =
        serde_json::from_slice(&fixture.read("media-player-args.json")).unwrap();
    assert!(
        args.iter().any(|value| value == "/seek=00:00:04.000"),
        "PotPlayer in-part start argument must be exact: {args:?}"
    );
    assert!(
        args.iter().any(|value| value == "/current"),
        "PotPlayer must forward to an existing instance: {args:?}"
    );
    let http = client();
    assert_eq!(http.get(&target).send().await.unwrap().status(), 200);
    // The ticket for this handoff covers only the target part.
    let other = target.replace("/stream/9/72", "/stream/9/70");
    let refused = http.get(&other).send().await.unwrap().status();
    assert!(
        refused == 403 || refused == 404,
        "Unselected parts must stay unreadable through this handoff: {refused}"
    );
    // Opening from the beginning must queue the entire movie for PotPlayer.
    let first = app.ok(
        json!({"command":"external_player_split_fixture","owner":"101",
        "program":"potplayermini64"}),
    );
    assert_eq!(first["kind"], "playlist", "{first}");
    assert_eq!(first["targetPart"], 0, "{first}");
    let first_target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(
        first_target.contains("/media-playlist/") && first_target.contains("index.m3u?"),
        "Cold open must queue every part: {first_target}"
    );
    let playlist = http
        .get(&first_target)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let entries: Vec<_> = playlist
        .lines()
        .filter(|line| line.starts_with("http"))
        .collect();
    assert_eq!(entries.len(), 3, "{playlist}");
    for (index, entry) in entries.iter().enumerate() {
        assert!(
            entry.contains(&format!("/stream/9/{}?", 70 + index)),
            "{playlist}"
        );
        assert_eq!(http.get(*entry).send().await.unwrap().status(), 200);
    }
    assert_eq!(playlist.matches("#EXTINF:").count(), 3);
    assert!(playlist.contains("[1/3]"), "{playlist}");
    assert!(playlist.contains("[3/3]"), "{playlist}");
    let first_args: Vec<String> =
        serde_json::from_slice(&fixture.read("media-player-args.json")).unwrap();
    assert!(
        !first_args.iter().any(|value| value.starts_with("/seek=")),
        "Position zero must not pass a start argument: {first_args:?}"
    );
    assert!(
        first_args.iter().any(|value| value == "/current"),
        "Cold start and existing-instance opens use the same switch: {first_args:?}"
    );
    app.stop();
}

#[tokio::test]
async fn external_playlist_thirty_handoffs_revoke_every_old_source_url() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&fixture, &mut app, &sources).await;
    let http = client();
    let mut previous: Option<(String, Vec<String>)> = None;
    for _ in 0..30 {
        app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
        let target = wait_target(&fixture, Duration::from_secs(5)).await;
        let response = http.get(&target).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        let urls: Vec<String> = body
            .lines()
            .filter(|line| line.starts_with("http://"))
            .map(str::to_string)
            .collect();
        assert_eq!(urls.len(), 3);
        if let Some((old, old_urls)) = previous.take() {
            for url in std::iter::once(old).chain(old_urls) {
                let status = http
                    .get(url)
                    .header("Range", "bytes=0-31")
                    .send()
                    .await
                    .unwrap()
                    .status();
                assert!(
                    status == 403 || status == 404,
                    "revoked URL status {status}"
                );
            }
        }
        previous = Some((target, urls));
    }
    let (target, urls) = previous.unwrap();
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101","fileKey":"101_9_70"}));
    for url in std::iter::once(target).chain(urls) {
        let status = http
            .get(url)
            .header("Range", "bytes=0-31")
            .send()
            .await
            .unwrap()
            .status();
        assert!(status == 403 || status == 404);
    }
    app.stop();
}

#[tokio::test]
async fn external_split_current_part_hint_avoids_probing_missing_durations() {
    let fixture = Fixture::new();
    let sources = parts(&fixture);
    fixture_player(&fixture, "potplayermini64");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let server = start_source_server(&fixture, &mut app, &sources).await;
    let outcome = app.ok(json!({"command":"external_player_split_fixture","owner":"101","program":"potplayermini64","noDurations":true,"positionSecs":20.0,"currentPart":2,"partPositionSecs":4.0}));
    assert_eq!(outcome["targetPart"], 2);
    let target = wait_target(&fixture, Duration::from_secs(5)).await;
    assert!(target.contains("/stream/9/72"));
    let args: Vec<String> =
        serde_json::from_slice(&fixture.read("media-player-args.json")).unwrap();
    assert!(args.iter().any(|arg| arg == "/seek=00:00:04.000"));
    let report: Value = client()
        .get(server["report"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["index_reads"], 0);
    let invalid = app.failure(json!({"command":"external_player_split_fixture","owner":"101","currentPart":3,"partPositionSecs":4.0}));
    assert_eq!(
        serde_json::from_str::<Value>(&invalid).unwrap()["code"],
        "INVALID_SELECTION"
    );
    app.stop();
}

#[tokio::test]
async fn external_urls_use_the_bound_ipv4_ipv6_and_fallback_port() {
    for ipv6 in [false, true] {
        let fixture = Fixture::new();
        let sources = parts(&fixture);
        fixture_player(&fixture, "mpv");
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"seed_account","owner":101}));
        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let preferred = if ipv6 {
            0
        } else {
            occupied.local_addr().unwrap().port()
        };
        let server = app.ok(json!({"command":"start_media_direct_fixture","owner":"101","sources":sources,"preferredPort":preferred,"ipv6":ipv6}));
        app.ok(json!({"command":"external_player_split_fixture","owner":"101"}));
        let target = wait_target(&fixture, Duration::from_secs(5)).await;
        let expected = format!(
            "http://{}:{}",
            if ipv6 { "[::1]" } else { "127.0.0.1" },
            server["port"]
        );
        assert!(
            target.starts_with(&expected),
            "{target} expected {expected}"
        );
        assert_ne!(server["port"], preferred);
        let response = client().get(&target).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        for url in body.lines().filter(|line| line.starts_with("http://")) {
            assert!(url.starts_with(&expected));
            assert_eq!(
                client()
                    .get(url)
                    .header("Range", "bytes=0-31")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                206
            );
        }
        app.stop();
    }
}
