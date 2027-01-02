//! Virtual merged MP4 through the production handoff command and loopback
//! HTTP. FFmpeg produces the real split parts; only Telegram and the external
//! player executable are fixtures.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::{
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn ffmpeg() -> PathBuf {
    super::media_hls::ffmpeg()
}

fn ffprobe_path() -> PathBuf {
    ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    })
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap()
}

fn fixture_player(fixture: &Fixture, program: &str) -> PathBuf {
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

fn run_ffmpeg(args: &[&str], output: &Path) {
    let result = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error", "-y"])
        .args(args)
        .arg(output)
        .output()
        .expect("FFmpeg is required");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn generate_source(
    fixture: &Fixture,
    name: &str,
    seconds: u32,
    width: u32,
    height: u32,
    audio_tracks: usize,
) -> PathBuf {
    let mut args: Vec<String> = vec![
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("testsrc2=size={width}x{height}:rate=24"),
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        "anoisesrc=color=white:amplitude=0.12:seed=11:sample_rate=48000".into(),
    ];
    if audio_tracks > 1 {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "anoisesrc=color=white:amplitude=0.12:seed=29:sample_rate=48000".into(),
        ]);
    }
    args.extend(["-map".into(), "0:v".into(), "-map".into(), "1:a".into()]);
    if audio_tracks > 1 {
        args.extend(["-map".into(), "2:a".into()]);
    }
    args.extend([
        "-t".into(),
        seconds.to_string(),
        "-c:v".into(),
        "libx264".into(),
        "-bf".into(),
        "2".into(),
        "-g".into(),
        "48".into(),
        "-keyint_min".into(),
        "48".into(),
        "-sc_threshold".into(),
        "0".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-b:v".into(),
        "700k".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "96k".into(),
    ]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path = fixture.path(name);
    run_ffmpeg(&refs, &path);
    path
}

/// Split a real source through the production upload/splitting logic and
/// assert the requested part count. The upload limit is derived from the source
/// size so the production planner arrives at exactly 2 or 3 balanced parts.
fn production_parts(
    fixture: &Fixture,
    app: &mut Backend,
    source_name: &str,
    wanted: usize,
) -> Vec<String> {
    let size = std::fs::metadata(fixture.path(source_name)).unwrap().len();
    let limit = match wanted {
        2 => size * 3 / 5,
        3 => size * 2 / 5,
        other => panic!("Unsupported production part count {other}"),
    };
    let split = app.ok(json!({
        "command":"media_split_fixture",
        "source": source_name,
        "ffmpeg": ffmpeg(),
        "limit": limit,
    }));
    let paths = split["paths"].as_array().unwrap();
    assert_eq!(
        paths.len(),
        wanted,
        "production splitter produced {} parts instead of {wanted}: {split}",
        paths.len()
    );
    paths
        .iter()
        .map(|value| {
            PathBuf::from(value.as_str().unwrap())
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

/// Lossless remux of each production part with its trailing `moov` index.
/// `-copyts` keeps the original edit lists and audio priming timestamps.
fn tail_moov_parts(fixture: &Fixture, sources: &[String], prefix: &str) -> Vec<String> {
    sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let name = format!("{prefix}-{index}.mp4");
            let result = Command::new(ffmpeg())
                .args(["-hide_banner", "-v", "error", "-y", "-copyts", "-i"])
                .arg(fixture.path(source))
                .args(["-map", "0", "-c", "copy"])
                .arg(fixture.path(&name))
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            name
        })
        .collect()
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

#[derive(Debug, Clone)]
struct BoxInfo {
    kind: [u8; 4],
    start: usize,
    header: usize,
    size: u64,
}

fn box_at(data: &[u8], at: usize) -> Option<BoxInfo> {
    if at + 8 > data.len() {
        return None;
    }
    let size32 = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as u64;
    let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap();
    let (size, header) = if size32 == 1 {
        if at + 16 > data.len() {
            return None;
        }
        (
            u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()),
            16usize,
        )
    } else if size32 == 0 {
        ((data.len() - at) as u64, 8usize)
    } else {
        (size32, 8usize)
    };
    (size >= header as u64).then_some(BoxInfo {
        kind,
        start: at,
        header,
        size,
    })
}

fn top_boxes(bytes: &[u8]) -> Vec<BoxInfo> {
    let mut boxes = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        let info = box_at(bytes, at).expect("valid box header");
        let end = at + info.size as usize;
        assert!(end <= bytes.len(), "box {:?} exceeds file", info.kind);
        boxes.push(info.clone());
        at = end;
    }
    assert_eq!(at, bytes.len(), "trailing bytes after top-level boxes");
    boxes
}

/// Parse the complete boxes in a prefix of a much larger file.
fn prefix_boxes(prefix: &[u8]) -> Vec<BoxInfo> {
    let mut boxes = Vec::new();
    let mut at = 0usize;
    while at < prefix.len() {
        let Some(info) = box_at(prefix, at) else {
            break;
        };
        if info.size > (prefix.len() - at) as u64 {
            boxes.push(info);
            break;
        }
        let end = at + info.size as usize;
        boxes.push(info.clone());
        at = end;
    }
    boxes
}

fn mdat_payload(bytes: &[u8]) -> &[u8] {
    let boxes = top_boxes(bytes);
    let mdat = boxes
        .iter()
        .find(|item| &item.kind == b"mdat")
        .expect("mdat box");
    &bytes[mdat.start + mdat.header..mdat.start + mdat.size as usize]
}

fn box_kinds(path: &Path) -> Vec<String> {
    let bytes = std::fs::read(path).unwrap();
    top_boxes(&bytes)
        .iter()
        .map(|item| std::str::from_utf8(&item.kind).unwrap().to_string())
        .collect()
}

fn ffmpeg_output(before_input: &[&str], input: &Path, after_input: &[&str]) -> Vec<u8> {
    let output = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error"])
        .args(before_input)
        .arg("-i")
        .arg(input)
        .args(after_input)
        .output()
        .expect("FFmpeg is required");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn frame_hashes(bytes: &[u8]) -> Vec<String> {
    String::from_utf8(bytes.to_vec())
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.split(',').next_back().unwrap().trim().to_string())
        .collect()
}

fn probe_json(path: &Path, args: &[&str]) -> Value {
    let output = Command::new(ffprobe_path())
        .args(["-v", "error"])
        .args(args)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn probe_duration(path: &Path) -> f64 {
    let output = Command::new(ffprobe_path())
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn keyframe_times(path: &Path) -> Vec<f64> {
    let output = Command::new(ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-skip_frame",
            "nokey",
            "-show_entries",
            "frame=best_effort_timestamp_time",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty() && *line != "N/A")
        .map(|line| line.trim().parse::<f64>().unwrap())
        .collect()
}

async fn start_source_server(app: &mut Backend, sources: &[String], hold_index: bool) -> Value {
    app.ok(json!({
        "command":"start_media_direct_fixture",
        "owner":"101",
        "sources":sources,
        "holdIndex":hold_index,
    }))
}

async fn handoff_full(app: &mut Backend, part_count: usize) -> Value {
    app.ok(json!({
        "command":"external_player_split_fixture",
        "owner":"101",
        "mode":"full",
        "program":"mpv",
        "partCount":part_count,
    }))
}

async fn read_report(http: &reqwest::Client, url: &str) -> Value {
    http.get(url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()
}

async fn wait_report(
    http: &reqwest::Client,
    url: &str,
    label: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let value = read_report(http, url).await;
        if predicate(&value) {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label}: {value}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn verify_full_representation(
    fixture: &Fixture,
    http: &reqwest::Client,
    target: &str,
    sources: &[String],
) -> Vec<u8> {
    let head = http.head(target).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-type"], "video/mp4");
    assert_eq!(head.headers()["accept-ranges"], "bytes");
    let total: u64 = head.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();

    let full = http.get(target).send().await.unwrap();
    assert_eq!(full.status(), 200);
    let bytes = full.bytes().await.unwrap().to_vec();
    assert_eq!(bytes.len() as u64, total);

    // Layout is exactly ftyp + moov + mdat and the payload is the exact
    // concatenation of each source part's original mdat payload.
    let boxes = top_boxes(&bytes);
    let kinds: Vec<_> = boxes
        .iter()
        .map(|item| std::str::from_utf8(&item.kind).unwrap())
        .collect();
    assert_eq!(kinds, vec!["ftyp", "moov", "mdat"], "{kinds:?}");
    let mut expected_payload = Vec::new();
    for source in sources {
        expected_payload
            .extend_from_slice(mdat_payload(&std::fs::read(fixture.path(source)).unwrap()));
    }
    assert_eq!(mdat_payload(&bytes), expected_payload.as_slice());
    let mdat_start = boxes[2].start;

    let ranges: Vec<(String, usize, usize)> = vec![
        ("bytes=0-1023".into(), 0, 1024),
        (
            format!("bytes={}-{}", mdat_start - 100, mdat_start + 100),
            mdat_start - 100,
            mdat_start + 101,
        ),
        (
            format!("bytes={}-{}", mdat_start - 5, mdat_start + 2_000_000),
            mdat_start - 5,
            (mdat_start + 2_000_001).min(bytes.len()),
        ),
        (
            format!("bytes={}-", bytes.len() - 2048),
            bytes.len() - 2048,
            bytes.len(),
        ),
        (
            "bytes=-700".into(),
            bytes.len().saturating_sub(700),
            bytes.len(),
        ),
    ];
    for (header, start, end) in ranges {
        let response = http
            .get(target)
            .header("Range", &header)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 206, "{header}");
        assert_eq!(
            response.headers()["content-range"],
            format!("bytes {start}-{}/{total}", end - 1),
            "{header}"
        );
        let body = response.bytes().await.unwrap();
        assert_eq!(body.as_ref(), &bytes[start..end], "{header}");
    }
    let unsatisfiable = http
        .get(target)
        .header("Range", format!("bytes={}-", bytes.len()))
        .send()
        .await
        .unwrap();
    assert_eq!(unsatisfiable.status(), 416);
    assert_eq!(
        unsatisfiable.headers()["content-range"],
        format!("bytes */{}", bytes.len())
    );
    bytes
}

async fn assert_virtual_matches_source(
    fixture: &Fixture,
    bytes: &[u8],
    source: &Path,
    expected_audio_tracks: usize,
    audio_padding_samples: usize,
) {
    let virtual_path = fixture.path("virtual-merged.mp4");
    std::fs::write(&virtual_path, bytes).unwrap();

    let probe = probe_json(
        &virtual_path,
        &[
            "-show_entries",
            "stream=codec_type,codec_name,channels,duration",
            "-of",
            "json",
        ],
    );
    let streams = probe["streams"].as_array().unwrap();
    assert_eq!(
        streams
            .iter()
            .filter(|stream| stream["codec_type"] == "video")
            .count(),
        1
    );
    assert_eq!(
        streams
            .iter()
            .filter(|stream| stream["codec_type"] == "audio" && stream["codec_name"] == "aac")
            .count(),
        expected_audio_tracks,
        "expected AAC audio tracks must be preserved: {probe}"
    );
    for stream in streams {
        if stream["codec_type"] == "video" {
            assert_eq!(stream["codec_name"], "h264");
        }
    }
    let source_duration = probe_duration(source);
    let virtual_duration = probe_duration(&virtual_path);
    assert!(
        (virtual_duration - source_duration).abs() < 0.01,
        "virtual={virtual_duration} source={source_duration}"
    );

    let reference_video = frame_hashes(&ffmpeg_output(
        &[],
        source,
        &["-map", "0:v:0", "-f", "framemd5", "-"],
    ));
    let virtual_video = frame_hashes(&ffmpeg_output(
        &[],
        &virtual_path,
        &["-map", "0:v:0", "-f", "framemd5", "-"],
    ));
    assert_eq!(virtual_video.len(), reference_video.len());
    assert_eq!(virtual_video, reference_video, "video frame order changed");

    for track in 0..expected_audio_tracks {
        let expected = ffmpeg_output(
            &[],
            source,
            &[
                "-map",
                &format!("0:a:{track}"),
                "-f",
                "s16le",
                "-acodec",
                "pcm_s16le",
                "-",
            ],
        );
        let decoded = ffmpeg_output(
            &[],
            &virtual_path,
            &[
                "-map",
                &format!("0:a:{track}"),
                "-f",
                "s16le",
                "-acodec",
                "pcm_s16le",
                "-",
            ],
        );
        let mismatch = decoded
            .iter()
            .zip(expected.iter())
            .position(|(left, right)| left != right);
        assert!(
            decoded.len() >= expected.len()
                && decoded.len() - expected.len() <= audio_padding_samples * 2
                && mismatch.is_none(),
            "audio track {track} differs: virtual_len={} source_len={} first_mismatch_sample={:?}",
            decoded.len(),
            expected.len(),
            mismatch.map(|index| index / 2)
        );
    }

    let reference_keys = keyframe_times(source);
    let virtual_keys = keyframe_times(&virtual_path);
    assert_eq!(
        virtual_keys.len(),
        reference_keys.len(),
        "keyframe count differs"
    );
    for (left, right) in virtual_keys.iter().zip(reference_keys.iter()) {
        assert!(
            (left - right).abs() < 0.002,
            "keyframe time differs: virtual={left} source={right}"
        );
    }

    // Keyframe-accurate seeking across each part and across both boundaries.
    for position in [0.5_f64, 4.3, 8.6, 10.4] {
        let seconds = format!("{position}");
        let reference = frame_hashes(&ffmpeg_output(
            &["-ss", &seconds],
            source,
            &["-map", "0:v:0", "-frames:v", "8", "-f", "framemd5", "-"],
        ));
        let virtual_frames = frame_hashes(&ffmpeg_output(
            &["-ss", &seconds],
            &virtual_path,
            &["-map", "0:v:0", "-frames:v", "8", "-f", "framemd5", "-"],
        ));
        assert!(!reference.is_empty(), "no frames decoded at {position}");
        assert_eq!(
            virtual_frames, reference,
            "decoded frames after seek at {position} differ"
        );
    }
}

#[tokio::test]
async fn virtual_full_movie_merges_three_production_parts_head_moov_and_matches_source() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let source = generate_source(&fixture, "virtual-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "virtual-source.mp4", 3);
    for part in &sources {
        let kinds = box_kinds(&fixture.path(part));
        let moov = kinds.iter().position(|kind| kind == "moov").unwrap();
        let mdat = kinds.iter().position(|kind| kind == "mdat").unwrap();
        assert!(
            moov < mdat,
            "production part must have head moov: {kinds:?}"
        );
        assert_eq!(kinds.first().map(String::as_str), Some("ftyp"));
    }

    start_source_server(&mut app, &sources, false).await;
    let outcome = handoff_full(&mut app, 3).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    assert!(
        target.contains("/media-virtual/") && target.contains(".mp4?token="),
        "Expected one virtual MP4 URL: {target}"
    );
    assert!(!target.contains("/media-hls/") && !target.contains(".m3u8"));

    let http = client();
    let bytes = verify_full_representation(&fixture, &http, &target, &sources).await;
    assert_virtual_matches_source(&fixture, &bytes, &source, 2, 0).await;

    let unauthorized = target
        .split_once("token=")
        .map(|(prefix, _)| format!("{prefix}token=wrong"))
        .unwrap();
    let status = http.get(&unauthorized).send().await.unwrap().status();
    assert!(status == 403 || status == 404, "wrong token: {status}");
    app.stop();
}

#[tokio::test]
async fn virtual_full_movie_supports_two_production_parts_with_trailing_moov() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let source = generate_source(&fixture, "tail-source.mp4", 12, 320, 240, 2);
    let head_parts = production_parts(&fixture, &mut app, "tail-source.mp4", 2);
    let sources = tail_moov_parts(&fixture, &head_parts, "tail-part");
    for part in &sources {
        let kinds = box_kinds(&fixture.path(part));
        let moov = kinds.iter().position(|kind| kind == "moov").unwrap();
        let mdat = kinds.iter().position(|kind| kind == "mdat").unwrap();
        assert!(
            mdat < moov,
            "tail-moov variant must place moov after mdat: {kinds:?}"
        );
        assert_eq!(kinds.last().map(String::as_str), Some("moov"));
    }

    start_source_server(&mut app, &sources, false).await;
    let outcome = handoff_full(&mut app, 2).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    assert_eq!(outcome["partCount"], 2, "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    let http = client();
    let bytes = verify_full_representation(&fixture, &http, &target, &sources).await;
    assert_virtual_matches_source(&fixture, &bytes, &source, 2, 0).await;
    app.stop();
}

#[tokio::test]
async fn virtual_full_movie_supports_ntsc_production_parts() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let source = fixture.path("ntsc.mp4");
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24000/1001",
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=seed=11:sample_rate=44100",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-t",
            "24",
            "-c:v",
            "libx264",
            "-bf",
            "2",
            "-g",
            "48",
            "-keyint_min",
            "48",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "700k",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
        ],
        &source,
    );
    let sources = production_parts(&fixture, &mut app, "ntsc.mp4", 3);
    start_source_server(&mut app, &sources, false).await;
    assert_eq!(handoff_full(&mut app, 3).await["kind"], "movie");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    let bytes = verify_full_representation(&fixture, &client(), &target, &sources).await;
    // MP4 movie-time rounding can retain one final 44.1 kHz sample.
    assert_virtual_matches_source(&fixture, &bytes, &source, 2, 1).await;
    app.stop();
}

#[tokio::test]
async fn virtual_full_movie_supports_parts_with_different_movie_timescales() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let source = generate_source(&fixture, "timescale-source.mp4", 12, 320, 240, 2);
    let parts = production_parts(&fixture, &mut app, "timescale-source.mp4", 3);
    let sources: Vec<_> = parts
        .iter()
        .zip(["48000", "96000", "144000"])
        .enumerate()
        .map(|(index, (part, scale))| {
            let name = format!("timescale-{index}.mp4");
            let result = Command::new(ffmpeg())
                .args(["-hide_banner", "-v", "error", "-y", "-copyts", "-i"])
                .arg(fixture.path(part))
                .args(["-map", "0", "-c", "copy", "-movie_timescale", scale])
                .arg(fixture.path(&name))
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            name
        })
        .collect();

    start_source_server(&mut app, &sources, false).await;
    assert_eq!(handoff_full(&mut app, 3).await["kind"], "movie");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    let bytes = verify_full_representation(&fixture, &client(), &target, &sources).await;
    assert_virtual_matches_source(&fixture, &bytes, &source, 2, 0).await;
    app.stop();
}

#[tokio::test]
async fn virtual_full_movie_accepts_top_level_user_metadata() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let source = generate_source(&fixture, "metadata.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "metadata.mp4", 3);
    for part in &sources {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(fixture.path(part))
            .unwrap();
        // Valid top-level user data and UUID boxes leave every media offset intact.
        file.write_all(&8u32.to_be_bytes()).unwrap();
        file.write_all(b"udta").unwrap();
        file.write_all(&24u32.to_be_bytes()).unwrap();
        file.write_all(b"uuid").unwrap();
        file.write_all(&[0x42; 16]).unwrap();
    }
    start_source_server(&mut app, &sources, false).await;
    assert_eq!(handoff_full(&mut app, 3).await["kind"], "movie");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    let bytes = verify_full_representation(&fixture, &client(), &target, &sources).await;
    assert_virtual_matches_source(&fixture, &bytes, &source, 2, 0).await;
    app.stop();
}

async fn assert_rejected(sources: Vec<String>, fixture: &Fixture, expected_code: &str) -> Value {
    fixture_player(fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    start_source_server(&mut app, &sources, false).await;
    let failure = app.failure(json!({
        "command":"external_player_split_fixture",
        "owner":"101",
        "mode":"full",
        "program":"mpv",
        "partCount":sources.len(),
    }));
    let parsed: Value = serde_json::from_str(&failure).unwrap_or(Value::Null);
    assert_eq!(parsed["code"], expected_code, "failure={failure}");
    assert!(
        !fixture.path("media-player-target").is_file(),
        "rejected virtual movie must not launch the player"
    );
    let report = app.ok(json!({"command":"media_virtual_report"}));
    assert!(
        report["indexes"].as_array().unwrap().is_empty(),
        "rejected build must not publish an index: {report}"
    );
    assert_eq!(report["sessions"], 0, "{report}");
    app.stop();
    parsed
}

#[tokio::test]
async fn virtual_rejects_fragmented_mp4_without_publishing_a_url() {
    let fixture = Fixture::new();
    generate_source(&fixture, "frag-source.mp4", 8, 320, 240, 2);
    let fragmented = fixture.path("frag-0.mp4");
    run_ffmpeg(
        &[
            "-i",
            fixture.path("frag-source.mp4").to_str().unwrap(),
            "-map",
            "0",
            "-c",
            "copy",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
        ],
        &fragmented,
    );
    std::fs::copy(&fragmented, fixture.path("frag-1.mp4")).unwrap();
    assert_rejected(
        vec!["frag-0.mp4".into(), "frag-1.mp4".into()],
        &fixture,
        "VIRTUAL_FRAGMENTED",
    )
    .await;
}

#[tokio::test]
async fn virtual_rejects_multi_video_subtitle_and_unsupported_codec_parts() {
    let multi = Fixture::new();
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=24",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=24",
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=white:amplitude=0.1:sample_rate=48000",
            "-map",
            "0:v",
            "-map",
            "1:v",
            "-map",
            "2:a",
            "-t",
            "6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
        &multi.path("multi-0.mp4"),
    );
    std::fs::copy(multi.path("multi-0.mp4"), multi.path("multi-1.mp4")).unwrap();
    assert_rejected(
        vec!["multi-0.mp4".into(), "multi-1.mp4".into()],
        &multi,
        "VIRTUAL_TRACKS_UNSUPPORTED",
    )
    .await;

    let subtitle = Fixture::new();
    generate_source(&subtitle, "sub-source.mp4", 8, 320, 240, 1);
    std::fs::write(
        subtitle.path("subs.srt"),
        b"1\n00:00:00,000 --> 00:00:07,000\nsynthetic subtitle\n",
    )
    .unwrap();
    let sub_part = subtitle.path("sub-0.mp4");
    let result = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error", "-y", "-i"])
        .arg(subtitle.path("sub-source.mp4"))
        .arg("-i")
        .arg(subtitle.path("subs.srt"))
        .args([
            "-map", "0:v", "-map", "0:a", "-map", "1:s", "-c:v", "copy", "-c:a", "copy", "-c:s",
            "mov_text",
        ])
        .arg(&sub_part)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(&sub_part, subtitle.path("sub-1.mp4")).unwrap();
    assert_rejected(
        vec!["sub-0.mp4".into(), "sub-1.mp4".into()],
        &subtitle,
        "VIRTUAL_TRACKS_UNSUPPORTED",
    )
    .await;

    let codec = Fixture::new();
    let mp3_part = codec.path("mp3-0.mp4");
    let result = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=24",
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=white:amplitude=0.1:sample_rate=48000",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-t",
            "6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
        ])
        .arg(&mp3_part)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::copy(&mp3_part, codec.path("mp3-1.mp4")).unwrap();
    assert_rejected(
        vec!["mp3-0.mp4".into(), "mp3-1.mp4".into()],
        &codec,
        "VIRTUAL_CODEC_UNSUPPORTED",
    )
    .await;
}

#[tokio::test]
async fn virtual_rejects_mismatched_codec_configuration_between_parts() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    generate_source(&fixture, "wide.mp4", 8, 320, 240, 2);
    generate_source(&fixture, "narrow.mp4", 8, 160, 120, 2);
    assert_rejected(
        vec!["wide.mp4".into(), "narrow.mp4".into()],
        &fixture,
        "VIRTUAL_CONFIG_MISMATCH",
    )
    .await;
}

#[tokio::test]
async fn virtual_rejects_unsupported_edit_lists_and_truncated_parts() {
    let edit_fixture = Fixture::new();
    fixture_player(&edit_fixture, "mpv");
    let mut app = Backend::start(&edit_fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&edit_fixture, "edit-source.mp4", 12, 320, 240, 2);
    let edit_parts = production_parts(&edit_fixture, &mut app, "edit-source.mp4", 2);
    app.stop();
    patch_first_edit_list_to_empty_only(&edit_fixture.path(&edit_parts[0]));
    assert_rejected(edit_parts, &edit_fixture, "VIRTUAL_STRUCTURE_UNSUPPORTED").await;

    let truncated = Fixture::new();
    fixture_player(&truncated, "mpv");
    let mut app = Backend::start(&truncated.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&truncated, "short-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&truncated, &mut app, "short-source.mp4", 2);
    app.stop();
    let first = truncated.path(&sources[0]);
    let length = std::fs::metadata(&first).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&first)
        .unwrap()
        .set_len(length - 64)
        .unwrap();
    assert_rejected(sources, &truncated, "VIRTUAL_STRUCTURE_UNSUPPORTED").await;
}

fn patch_first_edit_list_to_empty_only(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let mut patched = false;
    for index in 0..bytes.len().saturating_sub(24) {
        if &bytes[index..index + 4] != b"elst" {
            continue;
        }
        let version = bytes[index + 4];
        let entry_count =
            u32::from_be_bytes(bytes[index + 8..index + 12].try_into().unwrap()) as usize;
        if entry_count == 0 {
            continue;
        }
        // Turn the presented media edit into an empty edit as well, leaving a
        // list that only skips media. Production parts normally start with a
        // legitimate leading empty edit, so patching the first entry is a no-op.
        let entry_size = if version == 1 { 20 } else { 12 };
        let mut offset = index + 12;
        for _ in 0..entry_count {
            if version == 1 {
                let media_time = offset + 8;
                if i64::from_be_bytes(bytes[media_time..media_time + 8].try_into().unwrap()) >= 0 {
                    bytes[media_time..media_time + 8].copy_from_slice(&(-1i64).to_be_bytes());
                    patched = true;
                    break;
                }
            } else {
                let media_time = offset + 4;
                if i32::from_be_bytes(bytes[media_time..media_time + 4].try_into().unwrap()) >= 0 {
                    bytes[media_time..media_time + 4].copy_from_slice(&(-1i32).to_be_bytes());
                    patched = true;
                    break;
                }
            }
            offset += entry_size;
        }
        if patched {
            break;
        }
    }
    assert!(
        patched,
        "production part did not contain a media edit in its first edit list"
    );
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
async fn virtual_cache_hits_skip_rebuilding_and_head_never_reads_media_payload() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "cache-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "cache-source.mp4", 2);
    let server = start_source_server(&mut app, &sources, false).await;
    let http = client();
    let report_url = server["report"].as_str().unwrap().to_string();

    let first = handoff_full(&mut app, 2).await;
    assert_eq!(first["kind"], "movie", "{first}");
    let first_target = wait_target(&fixture, Duration::from_secs(15)).await;
    let report_after_first = read_report(&http, &report_url).await;
    let reads_after_first = report_after_first["index_reads"].as_u64().unwrap();
    assert!(reads_after_first > 0, "{report_after_first}");
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 1, "{cache}");
    assert_eq!(cache["building"], 0, "{cache}");

    std::fs::remove_file(fixture.path("media-player-target")).unwrap();
    let second = handoff_full(&mut app, 2).await;
    assert_eq!(second["kind"], "movie", "{second}");
    let second_target = wait_target(&fixture, Duration::from_secs(15)).await;
    assert_ne!(second_target, first_target);
    let report_after_second = read_report(&http, &report_url).await;
    assert_eq!(
        report_after_second["index_reads"].as_u64().unwrap(),
        reads_after_first,
        "cache hit rebuilt the index: {report_after_second}"
    );
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 1, "{cache}");
    assert_eq!(cache["sessions"], 1, "{cache}");

    let head = http.head(&second_target).send().await.unwrap();
    assert_eq!(head.status(), 200);
    let total: u64 = head.headers()["content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(total > 0);
    let report_after_head = read_report(&http, &report_url).await;
    assert_eq!(
        report_after_head["index_reads"].as_u64().unwrap(),
        reads_after_first,
        "HEAD read source payload bytes: {report_after_head}"
    );

    // A new successful handoff revokes the previous external session.
    let old_status = http
        .get(&first_target)
        .header("Range", "bytes=0-31")
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        old_status == 403 || old_status == 404,
        "previous virtual session stayed readable: {old_status}"
    );
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
    let cleared_status = http
        .get(&second_target)
        .header("Range", "bytes=0-31")
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        cleared_status == 403 || cleared_status == 404,
        "cleared session stayed readable: {cleared_status}"
    );
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 0, "{cache}");
    assert_eq!(cache["sessions"], 0, "{cache}");
    app.stop();
}

#[tokio::test]
async fn virtual_shared_build_cancels_one_waiter_without_aborting_the_other() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "shared-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "shared-source.mp4", 3);
    let server = start_source_server(&mut app, &sources, true).await;
    let http = client();
    let report_url = server["report"].as_str().unwrap().to_string();

    app.ok(json!({
        "command":"external_player_split_begin_fixture","id":"a","owner":"101",
        "mode":"full","program":"mpv","partCount":3,"requestId":"req-a"
    }));
    app.ok(json!({
        "command":"external_player_split_begin_fixture","id":"b","owner":"101",
        "mode":"full","program":"mpv","partCount":3,"requestId":"req-b"
    }));
    wait_report(&http, &report_url, "first metadata read", |value| {
        value["reads_entered"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let report = read_report(&http, &report_url).await;
    assert_eq!(
        report["reads_entered"], 1,
        "second request started a duplicate build instead of sharing: {report}"
    );

    app.ok(json!({
        "command":"external_player_cancel_fixture","owner":"101","requestId":"req-a"
    }));
    let cancelled = app.failure(json!({"command":"external_player_task_finish","id":"a"}));
    assert!(cancelled.contains("CANCELLED"), "{cancelled}");

    app.ok(json!({"command":"release_media_direct_fixture"}));
    let outcome = app.ok(json!({"command":"external_player_task_finish","id":"b"}));
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    assert_eq!(outcome["partCount"], 3, "{outcome}");
    wait_target(&fixture, Duration::from_secs(15)).await;
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 1, "{cache}");
    assert_eq!(cache["building"], 0, "{cache}");
    app.stop();
}

#[tokio::test]
async fn virtual_last_waiter_cancel_timeout_and_clear_never_publish_cache() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "orphan-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "orphan-source.mp4", 2);
    let server = start_source_server(&mut app, &sources, true).await;
    let http = client();
    let report_url = server["report"].as_str().unwrap().to_string();

    // A single cancelled waiter cancels the shared build and never publishes.
    app.ok(json!({
        "command":"external_player_split_begin_fixture","id":"cancel","owner":"101",
        "mode":"full","program":"mpv","partCount":2,"requestId":"req-cancel"
    }));
    wait_report(&http, &report_url, "cancelled build read", |value| {
        value["reads_entered"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    app.ok(json!({
        "command":"external_player_cancel_fixture","owner":"101","requestId":"req-cancel"
    }));
    let cancelled = app.failure(json!({"command":"external_player_task_finish","id":"cancel"}));
    assert!(cancelled.contains("CANCELLED"), "{cancelled}");
    app.ok(json!({"command":"release_media_direct_fixture"}));
    wait_cache(&mut app, |cache| {
        cache["building"] == 0 && cache["indexes"].as_array().unwrap().is_empty()
    });
    assert_eq!(
        app.ok(json!({"command":"media_virtual_report"}))["sessions"],
        0
    );

    // A timeout returns a retryable error and also leaves no published index.
    start_source_server(&mut app, &sources, true).await;
    app.ok(json!({"command":"media_virtual_timeout_fixture","ms":150}));
    let timed_out = app.failure(json!({
        "command":"external_player_split_fixture","owner":"101","mode":"full",
        "program":"mpv","partCount":2
    }));
    let parsed: Value = serde_json::from_str(&timed_out).unwrap_or(Value::Null);
    assert_eq!(parsed["code"], "VIRTUAL_TIMEOUT", "{timed_out}");
    assert!(!fixture.path("media-player-target").is_file());
    app.ok(json!({"command":"release_media_direct_fixture"}));
    app.ok(json!({"command":"media_virtual_timeout_fixture","ms":null}));
    wait_cache(&mut app, |cache| {
        cache["building"] == 0 && cache["indexes"].as_array().unwrap().is_empty()
    });

    // Retrying after the timeout succeeds and publishes the index.
    let outcome = handoff_full(&mut app, 2).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    wait_target(&fixture, Duration::from_secs(15)).await;
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 1, "{cache}");

    // Clearing while another build is in flight fences it from publishing.
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
    let server = start_source_server(&mut app, &sources, true).await;
    let report_url = server["report"].as_str().unwrap().to_string();
    app.ok(json!({
        "command":"external_player_split_begin_fixture","id":"fenced","owner":"101",
        "mode":"full","program":"mpv","partCount":2,"requestId":"req-fenced"
    }));
    wait_report(&http, &report_url, "fenced build read", |value| {
        value["reads_entered"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
    // The cancelled player must finish even while the upstream read is blocked.
    let fenced = app.failure(json!({"command":"external_player_task_finish","id":"fenced"}));
    assert_eq!(
        serde_json::from_str::<Value>(&fenced).unwrap_or(Value::Null)["code"],
        "CANCELLED",
        "{fenced}"
    );
    app.ok(json!({"command":"release_media_direct_fixture"}));
    wait_cache(&mut app, |cache| {
        cache["building"] == 0 && cache["indexes"].as_array().unwrap().is_empty()
    });
    assert_eq!(
        app.ok(json!({"command":"media_virtual_report"}))["sessions"],
        0
    );
    app.stop();
}

fn wait_cache(app: &mut Backend, predicate: impl Fn(&Value) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let cache = app.ok(json!({"command":"media_virtual_report"}));
        if predicate(&cache) && cache["source_tickets"] == 0 {
            return;
        }
        assert!(Instant::now() < deadline, "cache did not settle: {cache}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test]
async fn virtual_thirty_failed_builds_release_temporary_source_tickets() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "failure.mp4", 12, 320, 240, 2);
    let mut sources = production_parts(&fixture, &mut app, "failure.mp4", 2);
    fixture.write("corrupt-part.mp4", b"broken");
    sources[1] = "corrupt-part.mp4".into();
    start_source_server(&mut app, &sources, false).await;
    for _ in 0..30 {
        let error = app.failure(json!({"command":"external_player_split_fixture","owner":"101","mode":"full","partCount":2}));
        assert_eq!(
            serde_json::from_str::<Value>(&error).unwrap()["code"],
            "VIRTUAL_STRUCTURE_UNSUPPORTED"
        );
        assert_eq!(
            app.ok(json!({"command":"media_virtual_report"}))["source_tickets"],
            0
        );
    }
    assert!(!fixture.path("media-player-target").is_file());
    app.stop();
}

#[tokio::test]
async fn virtual_source_replacement_and_account_switch_revoke_sessions() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "replace-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "replace-source.mp4", 2);
    start_source_server(&mut app, &sources, false).await;
    let outcome = handoff_full(&mut app, 2).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(15)).await;
    let http = client();
    assert_eq!(
        http.get(&target)
            .header("Range", "bytes=0-63")
            .send()
            .await
            .unwrap()
            .status(),
        206
    );

    app.ok(json!({"command":"replace_direct_document_fixture"}));
    let replaced = http
        .get(&target)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap();
    assert_eq!(
        replaced.status(),
        409,
        "replaced document identity must not serve old bytes"
    );
    let after_close = http
        .get(&target)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        after_close == 403 || after_close == 404,
        "closed replaced session stayed readable: {after_close}"
    );
    app.stop();

    let account_fixture = Fixture::new();
    fixture_player(&account_fixture, "mpv");
    let mut app = Backend::start(&account_fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&account_fixture, "account-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&account_fixture, &mut app, "account-source.mp4", 2);
    start_source_server(&mut app, &sources, false).await;
    let outcome = handoff_full(&mut app, 2).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    let target = wait_target(&account_fixture, Duration::from_secs(15)).await;
    app.ok(json!({"command":"seed_account","owner":202}));
    let status = http
        .get(&target)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        status == 403 || status == 404,
        "account switch kept old virtual session readable: {status}"
    );
    // seed_account swaps only the synthetic SQLite file. Exercise the actual
    // account lifecycle notification before checking retained-client cleanup.
    app.ok(json!({"command":"workspace_suspend"}));
    app.ok(json!({"command":"workspace_resume"}));
    let report = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(
        report["source_snapshots"], 0,
        "old verified clients must be released"
    );
    assert_eq!(report["source_tickets"], 0);
    app.stop();
}

// ── Sparse large-file support for >4 GiB offsets and size limits ───────────

fn be_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn be_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn transform_box_header(bytes: &[u8], at: usize) -> (u64, usize, [u8; 4]) {
    let size32 = be_u32(bytes, at) as u64;
    let kind: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
    if size32 == 1 {
        (be_u64(bytes, at + 8), 16, kind)
    } else if size32 == 0 {
        ((bytes.len() - at) as u64, 8, kind)
    } else {
        (size32, 8, kind)
    }
}

fn count_stco_entries(raw: &[u8]) -> usize {
    if raw.len() < 8 {
        return 0;
    }
    let (size, header, kind) = transform_box_header(raw, 0);
    let end = (size as usize).min(raw.len());
    if &kind == b"stco" {
        return be_u32(raw, 12) as usize;
    }
    if matches!(&kind, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl") {
        let mut at = header;
        let mut total = 0;
        while at + 8 <= end {
            let (child_size, child_header, _) = transform_box_header(&raw[..end], at);
            if child_size < child_header as u64 || at + child_size as usize > end {
                break;
            }
            total += count_stco_entries(&raw[at..at + child_size as usize]);
            at += child_size as usize;
        }
        return total;
    }
    0
}

fn rewrite_offsets_box(raw: &[u8], shift: u64) -> Vec<u8> {
    let kind = &raw[4..8];
    let wide = kind == b"co64";
    let count = be_u32(raw, 12) as usize;
    let mut out = Vec::with_capacity(16 + count * 8);
    put_u32(&mut out, (16 + count * 8) as u32);
    out.extend_from_slice(b"co64");
    out.extend_from_slice(&raw[8..12]);
    put_u32(&mut out, count as u32);
    for index in 0..count {
        let value = if wide {
            be_u64(raw, 16 + index * 8)
        } else {
            be_u32(raw, 16 + index * 4) as u64
        };
        put_u64(&mut out, value + shift);
    }
    out
}

fn rewrite_offsets(raw: &[u8], shift: u64) -> Vec<u8> {
    let (size, header, kind) = transform_box_header(raw, 0);
    let end = (size as usize).min(raw.len());
    if &kind == b"stco" || &kind == b"co64" {
        return rewrite_offsets_box(&raw[..end], shift);
    }
    if !matches!(&kind, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl") {
        return raw[..end].to_vec();
    }
    let mut body = Vec::new();
    let mut at = header;
    while at + 8 <= end {
        let (child_size, child_header, _) = transform_box_header(&raw[..end], at);
        if child_size < child_header as u64 || at + child_size as usize > end {
            break;
        }
        body.extend_from_slice(&rewrite_offsets(&raw[at..at + child_size as usize], shift));
        at += child_size as usize;
    }
    assert_eq!(at, end, "unexpected trailing bytes inside moov container");
    let mut out = Vec::with_capacity(header + body.len());
    if header == 8 {
        put_u32(&mut out, (8 + body.len()) as u32);
        out.extend_from_slice(&kind);
    } else {
        put_u32(&mut out, 1);
        out.extend_from_slice(&kind);
        put_u64(&mut out, (16 + body.len()) as u64);
    }
    out.extend_from_slice(&body);
    out
}

#[cfg(windows)]
fn mark_sparse(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            handle: *mut core::ffi::c_void,
            code: u32,
            in_buffer: *const core::ffi::c_void,
            in_size: u32,
            out_buffer: *mut core::ffi::c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut core::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn mark_sparse(_file: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

/// Build a valid sparse MP4 from a production part whose `mdat` box declares
/// exactly `target_payload_len` bytes. The original sample payload is placed
/// at the very end and all chunk offsets are rewritten to 64-bit offsets.
fn make_sparse_part(source: &Path, destination: &Path, target_payload_len: u64) -> Vec<u8> {
    let bytes = std::fs::read(source).unwrap();
    let boxes = top_boxes(&bytes);
    let ftyp_box = boxes.iter().find(|item| &item.kind == b"ftyp").unwrap();
    let ftyp = &bytes[ftyp_box.start..ftyp_box.start + ftyp_box.size as usize];
    let moov_box = boxes.iter().find(|item| &item.kind == b"moov").unwrap();
    let moov = &bytes[moov_box.start..moov_box.start + moov_box.size as usize];
    let mdat_box = boxes.iter().find(|item| &item.kind == b"mdat").unwrap();
    let original_payload_start = (mdat_box.start + mdat_box.header) as u64;
    let original_payload =
        &bytes[original_payload_start as usize..mdat_box.start + mdat_box.size as usize];
    assert!(target_payload_len >= original_payload.len() as u64);
    let delta = target_payload_len - original_payload.len() as u64;
    let extra = count_stco_entries(moov) * 4;
    let new_moov_len = moov.len() + extra;
    let new_payload_start = (ftyp.len() + new_moov_len + 16) as u64;
    let shift = new_payload_start + delta - original_payload_start;
    let rewritten = rewrite_offsets(moov, shift);
    assert_eq!(rewritten.len(), new_moov_len);

    let mut header = Vec::new();
    header.extend_from_slice(ftyp);
    header.extend_from_slice(&rewritten);
    put_u32(&mut header, 1);
    header.extend_from_slice(b"mdat");
    put_u64(&mut header, 16 + target_payload_len);

    let mut file = std::fs::File::create(destination).unwrap();
    mark_sparse(&file).unwrap();
    file.write_all(&header).unwrap();
    file.seek(SeekFrom::Start(header.len() as u64 + delta))
        .unwrap();
    file.write_all(original_payload).unwrap();
    file.flush().unwrap();
    assert_eq!(
        std::fs::metadata(destination).unwrap().len(),
        header.len() as u64 + target_payload_len
    );
    header
}

#[tokio::test]
async fn virtual_rejects_total_size_beyond_limit() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "limit-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "limit-source.mp4", 2);
    app.stop();
    let target_payload = 40u64 * 1024 * 1024 * 1024;
    // Keep each part's own edit list and sample alignment: two copies of the
    // first part would be rejected for its leading empty edit before the size
    // limit applies.
    for (index, source) in sources.iter().enumerate().take(2) {
        let name = format!("huge-part-{index}.mp4");
        let header = make_sparse_part(&fixture.path(source), &fixture.path(&name), target_payload);
        assert_eq!(
            std::fs::metadata(fixture.path(&name)).unwrap().len(),
            header.len() as u64 + target_payload,
            "synthetic sparse size must be logical, not truncated"
        );
    }
    assert_rejected(
        vec!["huge-part-0.mp4".into(), "huge-part-1.mp4".into()],
        &fixture,
        "VIRTUAL_TOO_LARGE",
    )
    .await;
}

#[tokio::test]
async fn virtual_four_gib_offsets_use_co64_and_extended_mdat() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "large-source.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "large-source.mp4", 2);
    let part0_bytes = std::fs::read(fixture.path(&sources[0])).unwrap();
    let part1_bytes = std::fs::read(fixture.path(&sources[1])).unwrap();
    let part0_payload = mdat_payload(&part0_bytes).to_vec();
    let part1_payload = mdat_payload(&part1_bytes).to_vec();
    let four_gib = 4u64 * 1024 * 1024 * 1024;
    let header = make_sparse_part(
        &fixture.path(&sources[0]),
        &fixture.path("large-part-0.mp4"),
        four_gib,
    );
    let server_sources = vec!["large-part-0.mp4".to_string(), sources[1].clone()];
    start_source_server(&mut app, &server_sources, false).await;
    let outcome = handoff_full(&mut app, 2).await;
    assert_eq!(outcome["kind"], "movie", "{outcome}");
    let target = wait_target(&fixture, Duration::from_secs(20)).await;
    let http = client();

    let prefix = http
        .get(&target)
        .header("Range", "bytes=0-131071")
        .send()
        .await
        .unwrap();
    assert_eq!(prefix.status(), 206);
    let prefix = prefix.bytes().await.unwrap();
    let boxes = prefix_boxes(&prefix);
    let kinds: Vec<_> = boxes
        .iter()
        .map(|item| std::str::from_utf8(&item.kind).unwrap())
        .collect();
    assert_eq!(kinds, vec!["ftyp", "moov", "mdat"], "{kinds:?}");
    let mdat = boxes.iter().find(|item| &item.kind == b"mdat").unwrap();
    assert_eq!(mdat.header, 16, "mdat must use the 64-bit extended header");
    let declared_mdat = be_u64(&prefix, mdat.start + 8);
    let virtual_payload_len = four_gib + part1_payload.len() as u64;
    assert_eq!(declared_mdat, 16 + virtual_payload_len);
    let header_len = mdat.start as u64 + 16;
    let moov = &prefix[boxes[1].start..boxes[1].start + boxes[1].size as usize];
    assert!(
        moov.windows(4).any(|window| window == b"co64"),
        "large movie must use co64 chunk offsets"
    );
    assert!(
        !moov.windows(4).any(|window| window == b"stco"),
        "large movie must not leave 32-bit stco tables"
    );
    let total = header_len + virtual_payload_len;
    assert!(total > four_gib);
    let head = http.head(&target).send().await.unwrap();
    assert_eq!(
        head.headers()["content-length"].to_str().unwrap(),
        total.to_string()
    );

    // Cross the 4 GiB virtual offset: the sparse prefix maps to the zero
    // extension of the first part, followed by its original sample payload and
    // then the second part's payload.
    let boundary = header_len + four_gib;
    let start = boundary - 64;
    let response = http
        .get(&target)
        .header("Range", format!("bytes={start}-{}", boundary + 255))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    let body = response.bytes().await.unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(&part0_payload[part0_payload.len() - 64..]);
    expected.extend_from_slice(&part1_payload[..256]);
    assert_eq!(body.as_ref(), expected.as_slice());

    let suffix = http
        .get(&target)
        .header("Range", "bytes=-1024")
        .send()
        .await
        .unwrap();
    assert_eq!(suffix.status(), 206);
    let suffix = suffix.bytes().await.unwrap();
    assert_eq!(
        suffix.as_ref(),
        &part1_payload[part1_payload.len() - 1024..]
    );
    assert!(!header.is_empty());

    // Revoking while a large response is streaming must end the body early.
    let streaming = http
        .get(&target)
        .header("Range", "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(streaming.status(), 206);
    let mut stream = streaming.bytes_stream();
    let first = tokio::time::timeout(
        Duration::from_secs(10),
        futures::StreamExt::next(&mut stream),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(!first.is_empty());
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
    let mut received = first.len() as u64;
    let mut ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(
            Duration::from_secs(2),
            futures::StreamExt::next(&mut stream),
        )
        .await
        {
            Ok(Some(Ok(chunk))) => received += chunk.len() as u64,
            Ok(Some(Err(_))) | Ok(None) => {
                ended = true;
                break;
            }
            Err(_) => break,
        }
    }
    assert!(
        ended && received < total,
        "revoked response must stop before sending the whole movie: ended={ended} received={received} total={total}"
    );
    app.stop();
}

#[tokio::test]
async fn virtual_thirty_cold_builds_and_mixed_handoffs_release_tickets() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    fixture_player(&fixture, "potplayermini64");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "repeat.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "repeat.mp4", 2);
    start_source_server(&mut app, &sources, false).await;
    let http = client();
    for _ in 0..30 {
        assert_eq!(handoff_full(&mut app, 2).await["kind"], "movie");
        assert_eq!(
            app.ok(json!({"command":"media_virtual_report"}))["source_tickets"],
            0
        );
        let target = wait_target(&fixture, Duration::from_secs(10)).await;
        assert_eq!(http.head(&target).send().await.unwrap().status(), 200);
        app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
        assert_eq!(http.head(&target).send().await.unwrap().status(), 404);
        for program in ["mpv", "potplayermini64"] {
            app.ok(json!({"command":"external_player_split_fixture","owner":"101","program":program,"partCount":2}));
            wait_target(&fixture, Duration::from_secs(5)).await;
        }
    }
    app.stop();
}

#[tokio::test]
async fn virtual_clearing_unrelated_file_preserves_inflight_build() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "scoped.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "scoped.mp4", 2);
    let server = start_source_server(&mut app, &sources, true).await;
    let http = client();
    app.ok(json!({"command":"external_player_split_begin_fixture","id":"scoped","owner":"101","mode":"full","partCount":2}));
    wait_report(
        &http,
        server["report"].as_str().unwrap(),
        "held metadata",
        |value| value["reads_entered"].as_u64().unwrap_or(0) > 0,
    )
    .await;
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101","fileKey":"101_9_999"}));
    app.ok(json!({"command":"release_media_direct_fixture"}));
    assert_eq!(
        app.ok(json!({"command":"external_player_task_finish","id":"scoped"}))["kind"],
        "movie"
    );
    app.stop();
}

#[tokio::test]
async fn virtual_two_movies_building_clear_only_one_movie() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "two.mp4", 12, 320, 240, 2);
    let parts = production_parts(&fixture, &mut app, "two.mp4", 2);
    let sources = vec![
        parts[0].clone(),
        parts[1].clone(),
        parts[0].clone(),
        parts[1].clone(),
    ];
    let server = start_source_server(&mut app, &sources, true).await;
    for (id, start) in [("movie-a", 70), ("movie-b", 72)] {
        app.ok(json!({"command":"external_player_split_begin_fixture","id":id,"owner":"101","mode":"full","partCount":2,"messageStart":start}));
    }
    wait_report(
        &client(),
        server["report"].as_str().unwrap(),
        "two held builds",
        |value| value["reads_entered"].as_u64().unwrap_or(0) >= 2,
    )
    .await;
    app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101","fileKey":"101_9_70"}));
    app.ok(json!({"command":"release_media_direct_fixture"}));
    let cancelled = app.failure(json!({"command":"external_player_task_finish","id":"movie-a"}));
    assert!(cancelled.contains("CANCELLED"), "{cancelled}");
    assert_eq!(
        app.ok(json!({"command":"external_player_task_finish","id":"movie-b"}))["kind"],
        "movie"
    );
    let cache = app.ok(json!({"command":"media_virtual_report"}));
    assert_eq!(cache["indexes"].as_array().unwrap().len(), 1);
    assert_eq!(cache["indexes"][0]["parts"][0][0], 72);
    app.stop();
}

#[tokio::test]
async fn virtual_ranges_reuse_resolution_and_retry_temporary_network_failure() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "resolve.mp4", 12, 320, 240, 2);
    let sources = production_parts(&fixture, &mut app, "resolve.mp4", 2);
    let server = start_source_server(&mut app, &sources, false).await;
    handoff_full(&mut app, 2).await;
    let target = wait_target(&fixture, Duration::from_secs(10)).await;
    let http = client();
    let report = server["report"].as_str().unwrap();
    let before = read_report(&http, report).await["resolutions"]
        .as_u64()
        .unwrap();
    assert_eq!(before, 2, "one remote resolution per part at creation");
    for _ in 0..5 {
        assert_eq!(http.head(&target).send().await.unwrap().status(), 200);
        for range in ["bytes=0-63", "bytes=-1024"] {
            let response = http
                .get(&target)
                .header("Range", range)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 206);
            assert!(!response.bytes().await.unwrap().is_empty());
        }
    }
    assert_eq!(read_report(&http, report).await["resolutions"], before);
    app.ok(json!({"command":"expire_direct_resolution_fixture","owner":"101"}));
    assert_eq!(http.head(&target).send().await.unwrap().status(), 200);
    let header = http
        .get(&target)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap();
    assert_eq!(header.status(), 206);
    header.bytes().await.unwrap();
    assert_eq!(read_report(&http, report).await["resolutions"], before);
    let tail = http
        .get(&target)
        .header("Range", "bytes=-1024")
        .send()
        .await
        .unwrap();
    assert_eq!(tail.status(), 206);
    tail.bytes().await.unwrap();
    assert_eq!(
        read_report(&http, report).await["resolutions"],
        before + 1,
        "only the part covering the Range is resolved after cache expiry"
    );
    // A replaced connection must revalidate just the requested source, rather
    // than pairing an old document with a new, unverified client.
    app.ok(json!({"command":"invalidate_direct_connection_fixture"}));
    let tail = http
        .get(&target)
        .header("Range", "bytes=-1024")
        .send()
        .await
        .unwrap();
    assert_eq!(tail.status(), 206);
    tail.bytes().await.unwrap();
    assert_eq!(read_report(&http, report).await["resolutions"], before + 2);
    // An actual upstream read failure expires only that source snapshot.
    let source_path = fixture.path(sources.last().unwrap());
    let held_path = fixture.path("temporarily-unavailable.mp4");
    std::fs::rename(&source_path, &held_path).unwrap();
    if let Ok(response) = http
        .get(&target)
        .header("Range", "bytes=-1024")
        .send()
        .await
    {
        assert!(response.bytes().await.is_err());
    }
    std::fs::rename(&held_path, &source_path).unwrap();
    let recovered = http
        .get(&target)
        .header("Range", "bytes=-1024")
        .send()
        .await
        .unwrap();
    assert_eq!(recovered.status(), 206);
    assert_eq!(recovered.bytes().await.unwrap().len(), 1024);
    assert_eq!(read_report(&http, report).await["resolutions"], before + 3);
    app.ok(json!({"command":"fail_direct_resolution_fixture","fail":true}));
    assert_eq!(http.head(&target).send().await.unwrap().status(), 503);
    app.ok(json!({"command":"fail_direct_resolution_fixture","fail":false}));
    assert_eq!(http.head(&target).send().await.unwrap().status(), 200);
    // Decode the actual online URL, including input seeks across the split.
    for seconds in [0.0, 5.8, 6.2, 10.0] {
        let result = Command::new(ffmpeg())
            .args([
                "-v",
                "error",
                "-ss",
                &seconds.to_string(),
                "-i",
                &target,
                "-t",
                "0.5",
                "-map",
                "0:v",
                "-f",
                "framemd5",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!frame_hashes(&result.stdout).is_empty());
        let reference = ffmpeg_output(
            &["-ss", &seconds.to_string()],
            &fixture.path("resolve.mp4"),
            &["-t", "0.5", "-map", "0:v", "-f", "framemd5", "-"],
        );
        assert_eq!(
            frame_hashes(&result.stdout),
            frame_hashes(&reference),
            "HTTP seek at {seconds}"
        );
    }
    for track in 0..2 {
        let map = format!("0:a:{track}");
        let decoded = Command::new(ffmpeg())
            .args([
                "-v",
                "error",
                "-i",
                &target,
                "-map",
                &map,
                "-f",
                "s16le",
                "-acodec",
                "pcm_s16le",
                "-",
            ])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let reference = ffmpeg_output(
            &[],
            &fixture.path("resolve.mp4"),
            &["-map", &map, "-f", "s16le", "-acodec", "pcm_s16le", "-"],
        );
        assert_eq!(decoded.stdout, reference, "HTTP audio track {track}");
    }
    app.stop();
}

#[tokio::test]
async fn virtual_metadata_budget_is_cumulative_across_parts() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    generate_source(&fixture, "budget.mp4", 12, 320, 240, 2);
    let parts = production_parts(&fixture, &mut app, "budget.mp4", 2);
    let tail = tail_moov_parts(&fixture, &parts, "budget-tail");
    let mut sources = Vec::new();
    for index in 0..4 {
        let mut bytes = std::fs::read(fixture.path(&tail[index % 2])).unwrap();
        let moov = top_boxes(&bytes)
            .into_iter()
            .find(|item| &item.kind == b"moov")
            .unwrap();
        assert_eq!(moov.start + moov.size as usize, bytes.len());
        let padding = 25 * 1024 * 1024;
        bytes[moov.start..moov.start + 4]
            .copy_from_slice(&((moov.size as usize + padding) as u32).to_be_bytes());
        bytes.extend_from_slice(&(padding as u32).to_be_bytes());
        bytes.extend_from_slice(b"free");
        bytes.resize(bytes.len() + padding - 8, 0);
        let name = format!("budget-{index}.mp4");
        std::fs::write(fixture.path(&name), bytes).unwrap();
        sources.push(name);
    }
    start_source_server(&mut app, &sources, false).await;
    let failure = app.failure(json!({"command":"external_player_split_fixture","owner":"101","mode":"full","partCount":4}));
    assert_eq!(
        serde_json::from_str::<Value>(&failure).unwrap()["code"],
        "VIRTUAL_TOO_LARGE"
    );
    assert!(!fixture.path("media-player-target").is_file());
    app.stop();
}

// Add an explicit all-sync table to an all-intra part. Its successor retains
// MP4's equivalent implicit all-sync representation (no stss box).
fn explicit_sync_box(raw: &[u8]) -> Vec<u8> {
    let (size, header, kind) = transform_box_header(raw, 0);
    let end = size as usize;
    if !matches!(&kind, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl") {
        return raw.to_vec();
    }
    let mut body = Vec::new();
    let mut at = header;
    let mut samples = None;
    while at < end {
        let (child_size, _, child_kind) = transform_box_header(raw, at);
        let child = &raw[at..at + child_size as usize];
        if &child_kind == b"stsz" {
            samples = Some(be_u32(child, 16));
        }
        if &child_kind != b"stss" {
            body.extend(explicit_sync_box(child));
        }
        at += child_size as usize;
    }
    if &kind == b"stbl" {
        let count = samples.unwrap();
        put_u32(&mut body, 16 + count * 4);
        body.extend_from_slice(b"stss");
        put_u32(&mut body, 0);
        put_u32(&mut body, count);
        for sample in 1..=count {
            put_u32(&mut body, sample);
        }
    }
    let mut out = Vec::new();
    put_u32(&mut out, 8 + body.len() as u32);
    out.extend_from_slice(&kind);
    out.extend(body);
    out
}

#[tokio::test]
async fn virtual_mixed_explicit_and_implicit_sync_tables_decode_and_seek_over_http() {
    let fixture = Fixture::new();
    fixture_player(&fixture, "mpv");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24",
            "-t",
            "12",
            "-c:v",
            "libx264",
            "-g",
            "1",
            "-pix_fmt",
            "yuv420p",
        ],
        &fixture.path("intra.mp4"),
    );
    let parts = production_parts(&fixture, &mut app, "intra.mp4", 2);
    let mut sources = tail_moov_parts(&fixture, &parts, "intra-tail");
    let bytes = std::fs::read(fixture.path(&sources[0])).unwrap();
    let moov = top_boxes(&bytes)
        .into_iter()
        .find(|item| &item.kind == b"moov")
        .unwrap();
    let mut explicit = bytes[..moov.start].to_vec();
    explicit.extend(explicit_sync_box(&bytes[moov.start..]));
    std::fs::write(fixture.path("intra-explicit.mp4"), explicit).unwrap();
    sources[0] = "intra-explicit.mp4".into();
    for order in [
        sources.clone(),
        vec![sources[1].clone(), sources[0].clone()],
    ] {
        app.ok(json!({"command":"media_virtual_clear_fixture","owner":"101"}));
        start_source_server(&mut app, &order, false).await;
        handoff_full(&mut app, 2).await;
        let target = wait_target(&fixture, Duration::from_secs(10)).await;
        let output = Command::new(ffprobe_path())
            .args([
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "packet=flags",
                "-of",
                "json",
                &target,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let packets: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(packets["packets"].as_array().unwrap().len(), 288);
        assert!(packets["packets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|packet| packet["flags"].as_str().unwrap().contains('K')));
        for seconds in [5.8, 6.2, 10.0] {
            let decoded = Command::new(ffmpeg())
                .args([
                    "-v",
                    "error",
                    "-ss",
                    &seconds.to_string(),
                    "-i",
                    &target,
                    "-t",
                    "0.5",
                    "-f",
                    "framemd5",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                decoded.status.success(),
                "{}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            assert!(!frame_hashes(&decoded.stdout).is_empty());
        }
    }
    app.stop();
}
