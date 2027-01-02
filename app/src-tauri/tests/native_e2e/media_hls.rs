//! Real FFmpeg, a native child, and loopback source/HLS HTTP lifecycles.
//! Only Telegram transport and the external player executable are controlled.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Command, time::Duration};

pub(super) fn ffmpeg() -> PathBuf {
    std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

pub(super) fn sources(fixture: &Fixture) -> Vec<String> {
    let mut sources = Vec::new();
    for index in 0..3 {
        let name = format!("hls-source-{index}.mp4");
        let output = Command::new(ffmpeg())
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
                "8",
                "-c:v",
                "libx264",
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
                "-movflags",
                "+faststart",
                "-y",
            ])
            .arg(fixture.path(&name))
            .output()
            .expect("Real FFmpeg is required for HLS acceptance");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // A legal unneeded box proves startup/seek do not cache complete sources.
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(fixture.path(&name))
            .unwrap();
        let size = file.seek(SeekFrom::End(0)).unwrap();
        file.write_all(&33_554_432u32.to_be_bytes()).unwrap();
        file.write_all(b"free").unwrap();
        file.set_len(size + 33_554_432).unwrap();
        sources.push(name);
    }
    sources
}

fn start(fixture: &Fixture) -> (Backend, Value) {
    let sources = sources(fixture);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let info = app.ok(json!({"command":"start_media_hls_fixture", "owner":"101",
        "sources":sources,"ffmpeg":ffmpeg()}));
    (app, info)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap()
}

fn segment_urls(playlist_url: &str, playlist: &str) -> Vec<String> {
    let base = reqwest::Url::parse(playlist_url).unwrap();
    playlist
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| base.join(line).unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn unified_hls_native_process_streams_and_seeks_across_three_sources_without_full_cache() {
    let fixture = Fixture::new();
    let (mut app, info) = start(&fixture);
    let http = client();
    let url = info["playlist_url"].as_str().unwrap();
    let response = http.get(url).send().await.unwrap();
    assert_eq!(response.status(), 200, "{info}");
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .contains("mpegurl"));
    let playlist = response.text().await.unwrap();
    assert!(playlist.starts_with("#EXTM3U\n"), "{playlist}");
    assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD"), "{playlist}");
    assert!(playlist.contains("#EXT-X-ENDLIST"), "{playlist}");
    assert_eq!(playlist.matches("#EXT-X-DISCONTINUITY\n").count(), 2);
    let duration: f64 = playlist
        .lines()
        .filter_map(|line| line.strip_prefix("#EXTINF:"))
        .map(|line| line.trim_end_matches(',').parse::<f64>().unwrap())
        .sum();
    assert!((duration - 24.0).abs() < 0.2, "{duration}: {playlist}");
    assert!((info["duration_secs"].as_f64().unwrap() - duration).abs() < 0.001);
    let segments = segment_urls(url, &playlist);
    assert!(segments.len() >= 6, "{playlist}");
    // Request a later source first: user seeking must not walk earlier sources.
    for (index, segment) in [segments.len() - 1, 0, 2]
        .into_iter()
        .map(|i| (i, &segments[i]))
    {
        let response = http.get(segment).send().await.unwrap();
        assert_eq!(response.status(), 200, "{index}: {segment}");
        let bytes = response.bytes().await.unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(
            bytes[0], 0x47,
            "A real MPEG-TS transport packet is required"
        );
        fixture.write(&format!("received-{index}.ts"), &bytes);
        let probe = Command::new(ffmpeg().with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        }))
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "json",
        ])
        .arg(fixture.path(&format!("received-{index}.ts")))
        .output()
        .unwrap();
        assert!(probe.status.success());
        let metadata: Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert_eq!(
            metadata["streams"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|stream| stream["codec_type"] == "audio")
                .count(),
            2
        );
        let output = Command::new(ffmpeg())
            .args(["-v", "error", "-i"])
            .arg(fixture.path(&format!("received-{index}.ts")))
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(url)
        .args(["-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frames = Command::new(ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    }))
    .args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-count_frames",
        "-show_entries",
        "stream=nb_read_frames",
        "-of",
        "json",
    ])
    .arg(url)
    .output()
    .unwrap();
    assert!(
        frames.status.success(),
        "{}",
        String::from_utf8_lossy(&frames.stderr)
    );
    let frames: Value = serde_json::from_slice(&frames.stdout).unwrap();
    assert_eq!(
        frames["streams"][0]["nb_read_frames"], "576",
        "Unified HLS must preserve every source frame exactly once: {frames}"
    );
    let hashes = |input: &str| {
        let output = Command::new(ffmpeg())
            .args([
                "-v",
                "error",
                "-i",
                input,
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "framemd5",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.rsplit(',').next().unwrap().trim().to_string())
            .collect::<Vec<_>>()
    };
    let mut expected = Vec::new();
    for part in 0..3 {
        expected.extend(hashes(
            fixture
                .path(&format!("hls-source-{part}.mp4"))
                .to_str()
                .unwrap(),
        ));
    }
    assert_eq!(
        hashes(url),
        expected,
        "HLS must preserve every decoded video frame in order"
    );
    for track in 0..2 {
        let pcm = |input: &str| {
            let output = Command::new(ffmpeg())
                .args([
                    "-v",
                    "error",
                    "-i",
                    input,
                    "-map",
                    &format!("0:a:{track}"),
                    "-f",
                    "s16le",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout.len()
        };
        let expected: usize = (0..3)
            .map(|part| {
                pcm(fixture
                    .path(&format!("hls-source-{part}.mp4"))
                    .to_str()
                    .unwrap())
            })
            .sum();
        assert!(
            (pcm(url) as i64 - expected as i64).abs() < 48_000 * 2 / 5,
            "HLS audio duration changed by more than 200ms"
        );
    }
    let report = http
        .get(info["report_url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        report["source_bytes"].as_u64().unwrap() < 12 * 1024 * 1024,
        "{report}"
    );
    assert!(
        report["cache_bytes"].as_u64().unwrap() <= 32 * 1024 * 1024,
        "{report}"
    );
    assert!(
        report["remuxes"].as_u64().unwrap() <= segments.len() as u64,
        "{report}"
    );
    app.ok(json!({"command":"media_hls_close_fixture","sessionId":info["session_id"]}));
    assert_eq!(http.get(url).send().await.unwrap().status(), 404);
    app.stop();
}

#[tokio::test]
async fn unified_hls_capability_is_scoped_and_account_change_revokes_cached_and_inflight_media() {
    let fixture = Fixture::new();
    let (mut app, info) = start(&fixture);
    let http = client();
    let url = info["playlist_url"].as_str().unwrap();
    let playlist = http.get(url).send().await.unwrap().text().await.unwrap();
    let segment = segment_urls(url, &playlist)[0].clone();
    assert_eq!(http.get(&segment).send().await.unwrap().status(), 200);
    let mut unauthenticated = reqwest::Url::parse(url).unwrap();
    unauthenticated.set_query(Some("token=wrong"));
    assert_eq!(
        http.get(unauthenticated).send().await.unwrap().status(),
        403
    );
    app.ok(json!({"command":"seed_account","owner":202}));
    assert_eq!(http.get(url).send().await.unwrap().status(), 404);
    assert_eq!(http.get(&segment).send().await.unwrap().status(), 404);
    app.stop();
}

#[test]
fn unified_hls_refuses_incorrect_source_range_identity_before_starting_decoder() {
    let fixture = Fixture::new();
    let sources = sources(&fixture);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    assert!(app
        .failure(json!({"command":"start_media_hls_fixture","owner":"101",
        "sources":sources,"ffmpeg":ffmpeg(),"wrongRange":true}))
        .contains("MEDIA_HLS_RANGE_UNAVAILABLE"));
    app.stop();
}

#[tokio::test]
async fn unified_hls_pending_index_cannot_publish_after_file_cache_clear() {
    let fixture = Fixture::new();
    let sources = sources(&fixture);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let info = app.ok(
        json!({"command":"start_media_hls_fixture","owner":"101","sources":sources,
        "ffmpeg":ffmpeg(),"pending":true,"holdIndex":true,"id":"pending"}),
    );
    let http = client();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let report = http
            .get(info["report_url"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if report["held"] == true {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    app.ok(json!({"command":"media_hls_clear_fixture","owner":"101","fileKey":"101_9_70"}));
    http.post(info["release_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(app
        .failure(json!({"command":"media_hls_open_finish","id":"pending"}))
        .contains("MEDIA_HLS_CACHE_CLEARED"));
    let report = http
        .get(info["report_url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(report["source_tickets"], 0);
    app.stop();
}

#[tokio::test]
async fn unified_hls_stream_capability_refuses_same_size_replacement_document() {
    let fixture = Fixture::new();
    fixture.write("same-size.mp4", b"source-media-bytes");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let info = app.ok(
        json!({"command":"start_media_identity_fixture","owner":"101","source":"same-size.mp4"}),
    );
    let http = client();
    let url = info["url"].as_str().unwrap();
    assert_eq!(
        http.get(url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"source-media-bytes"
    );
    app.ok(json!({"command":"replace_media_identity_fixture"}));
    assert_eq!(
        http.get(url).send().await.unwrap().status(),
        409,
        "Same message/size must not authorize a different document"
    );
    app.stop();
}

#[tokio::test]
async fn unified_hls_pending_index_has_one_total_deadline_and_releases_source_capability() {
    let fixture = Fixture::new();
    let sources = sources(&fixture);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = std::time::Instant::now();
    let info = app.ok(
        json!({"command":"start_media_hls_fixture","owner":"101","sources":sources,
        "ffmpeg":ffmpeg(),"pending":true,"holdIndex":true,"id":"deadline"}),
    );
    let error = app.failure(json!({"command":"media_hls_open_finish","id":"deadline"}));
    assert!(error.contains("MEDIA_HLS_OPEN_TIMEOUT"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(18),
        "No total setup deadline"
    );
    let http = client();
    let report = http
        .get(info["report_url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(report["source_tickets"], 0);
    http.post(info["release_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    app.stop();
}

#[test]
fn unified_hls_refuses_subtitle_tracks_instead_of_discarding_them() {
    let fixture = Fixture::new();
    let mut inputs = sources(&fixture);
    fixture.write(
        "captions.srt",
        b"1\n00:00:00,000 --> 00:00:02,000\nPreserve this subtitle\n",
    );
    let output = Command::new(ffmpeg())
        .args(["-v", "error", "-i"])
        .arg(fixture.path(&inputs[0]))
        .args(["-i"])
        .arg(fixture.path("captions.srt"))
        .args([
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "-c:s",
            "mov_text",
            "-movflags",
            "+faststart",
            "-y",
        ])
        .arg(fixture.path("subtitles.mp4"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    inputs[0] = "subtitles.mp4".into();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let error = app.failure(json!({"command":"start_media_hls_fixture","owner":"101",
        "sources":inputs,"ffmpeg":ffmpeg()}));
    assert!(error.contains("MEDIA_HLS_TRACKS_UNSUPPORTED"), "{error}");
    app.stop();
}

#[tokio::test]
async fn unified_hls_private_source_keeps_exact_head_seek_suffix_and_416_contracts() {
    let fixture = Fixture::new();
    let (app, info) = start(&fixture);
    let http = client();
    let url = info["reader_url"].as_str().unwrap();
    let size = fixture.path("hls-source-0.mp4").metadata().unwrap().len();
    let response = http.head(url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-length"].to_str().unwrap(),
        size.to_string()
    );
    let response = http
        .get(url)
        .header("Range", "bytes=23-67")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(
        response.headers()["content-range"].to_str().unwrap(),
        format!("bytes 23-67/{size}")
    );
    let bytes = response.bytes().await.unwrap();
    assert_eq!(&bytes[..], &fixture.read("hls-source-0.mp4")[23..68]);
    let response = http
        .get(url)
        .header("Range", "bytes=-32")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(
        response.headers()["content-range"].to_str().unwrap(),
        format!("bytes {}-{}/{size}", size - 32, size - 1)
    );
    assert_eq!(response.bytes().await.unwrap().len(), 32);
    let response = http
        .get(url)
        .header("Range", format!("bytes={size}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 416);
    assert_eq!(
        response.headers()["content-range"].to_str().unwrap(),
        format!("bytes */{size}")
    );
    let response = http
        .get(url)
        .header("Range", "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.bytes().await.unwrap().len(), 524_288);
    app.stop();
}

#[tokio::test]
async fn unified_hls_close_clear_and_account_change_stop_a_live_real_ffmpeg_before_returning() {
    for action in ["close", "clear", "account"] {
        let fixture = Fixture::new();
        let sources = sources(&fixture);
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"seed_account","owner":101}));
        let info = app.ok(json!({"command":"start_media_hls_fixture","owner":"101",
            "sources":sources,"ffmpeg":ffmpeg(),"holdMedia":true}));
        let http = client();
        let url = info["playlist_url"].as_str().unwrap();
        let playlist = http.get(url).send().await.unwrap().text().await.unwrap();
        let segment = segment_urls(url, &playlist)[0].clone();
        let waiting = tokio::spawn({
            let http = http.clone();
            async move { http.get(segment).send().await }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let pid = loop {
            let report = http
                .get(info["report_url"].as_str().unwrap())
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            if report["held"] == true {
                break report["processes"][0]["pid"].as_u64().unwrap() as u32;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "FFmpeg never reached live held source: {report}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let mut system = sysinfo::System::new();
        assert!(
            system.refresh_process(sysinfo::Pid::from_u32(pid)),
            "A real active decoder PID is required"
        );
        match action {
            "close" => {
                app.ok(json!({"command":"media_hls_close_fixture","sessionId":info["session_id"]}));
            }
            "clear" => {
                app.ok(
                    json!({"command":"media_hls_clear_fixture","owner":"101","fileKey":"101_9_70"}),
                );
            }
            _ => {
                app.ok(json!({"command":"seed_account","owner":202}));
            }
        }
        let response = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), 404);
        assert!(
            !system.refresh_process(sysinfo::Pid::from_u32(pid)),
            "Stopped session retained FFmpeg PID {pid}"
        );
        assert_eq!(http.get(url).send().await.unwrap().status(), 404);
        let report = http
            .get(info["report_url"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(
            report["cache_bytes"].as_u64().unwrap_or(0) == 0,
            "Late remux republished cache: {report}"
        );
        let release = info["report_url"]
            .as_str()
            .unwrap()
            .trim_end_matches("/report")
            .to_string()
            + "/release";
        http.post(release).send().await.unwrap();
        app.stop();
    }
}
