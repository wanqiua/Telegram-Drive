//! Upload splitting journeys use real FFmpeg, filesystem bytes and the native
//! application child. Telegram responses and the available-space sensor are
//! controlled; installed-platform and live-Telegram acceptance remain separate.
use super::Backend;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

const PART_BYTES: u64 = 90_000;

struct Fixture(PathBuf, super::Fixture);

impl Fixture {
    fn new() -> Self {
        let parent = super::Fixture::new();
        let root = parent.path("application");
        std::fs::create_dir(&root).unwrap();
        std::fs::copy(
            parent.path(".native-e2e-fixture"),
            root.join(".native-e2e-fixture"),
        )
        .unwrap();
        Self(root.canonicalize().unwrap(), parent)
    }

    fn path(&self, name: &str) -> PathBuf {
        if matches!(name, "stage-one" | "stage-two") {
            self.1 .0.canonicalize().unwrap().join(name)
        } else {
            self.0.join(name)
        }
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        std::fs::write(self.path(name), bytes).unwrap();
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap()
    }
}

fn frame_hashes(path: &std::path::Path) -> Vec<String> {
    let output = Command::new(ffmpeg())
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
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
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| line.rsplit(',').next().unwrap().trim().to_owned())
        .collect()
}

fn audio_tracks(path: &std::path::Path) -> usize {
    let probe = ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let output = Command::new(probe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    metadata["streams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|stream| stream["codec_type"] == "audio")
        .count()
}

fn audio_packet_hashes(path: &std::path::Path) -> Vec<Vec<String>> {
    let probe = ffmpeg().with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let output = Command::new(probe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_streams",
            "-show_packets",
            "-show_entries",
            "stream=index:packet=stream_index,data_hash",
            "-show_data_hash",
            "SHA256",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    metadata["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stream| {
            metadata["packets"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|packet| packet["stream_index"] == stream["index"])
                .map(|packet| packet["data_hash"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

#[test]
fn terminal_task_remove_and_clear_release_only_regenerable_payloads_and_keep_upload_receipts() {
    for operation in ["task_remove", "task_clear"] {
        let fixture = Fixture::new();
        let original = source(&fixture, 18);
        let mut app = prepare(&fixture, "");
        let (stopped, payload) = retained_second_part(&mut app, "terminal-cleanup");
        let payload_path = PathBuf::from(stopped["cache_directory"].as_str().unwrap())
            .join(stopped["receipt"]["part_names"][1].as_str().unwrap());
        let mut job = super::retry_upload_fixture("terminal-cleanup", "101", "cancelled");
        job["path"] = json!(fixture.path("pipeline.mp4"));
        job["tempZipPath"] = Value::Null;
        job["folderId"] = json!(9);
        job["protectionMode"] = json!("standard");
        job["videoUploadMode"] = json!("file");
        app.ok(json!({"command":"save_transfer","job":job}));
        let receipt = app.ok(
            json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]}),
        );
        assert_eq!(std::fs::read(&payload_path).unwrap(), payload);
        app.ok(json!({"command":"split_lifecycle","operation":operation,"transfer":"terminal-cleanup"}));
        assert!(
            !payload_path.exists(),
            "Removing the terminal task left its regenerable video payload"
        );
        assert_eq!(app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]})), receipt);
        assert!(app
            .ok(json!({"command":"transfers"}))
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job["id"] != "terminal-cleanup"));
        assert_eq!(fixture.read("pipeline.mp4"), original);
        app.stop();
    }
}

#[test]
fn task_aware_staging_sweep_and_restart_maintenance_keep_live_and_legacy_caches() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    let storage = app.ok(json!({"command":"split_lifecycle","operation":"storage_get"}));
    let root = PathBuf::from(storage["directory"].as_str().unwrap());
    let make_cache = |key: &str, id: &str| {
        let directory = root.join(format!("media-split-cache-{}", &key[..32]));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join(".media-split-owner.json"), serde_json::to_vec(&json!({
            "version":1,"owner_id":101,"app_root":fixture.0,"transfer_id":id,"key_hex":key,"source":fixture.path("pipeline.mp4"),
        })).unwrap()).unwrap();
        let name = format!("tdsplit_{}_001_of_002.mp4", &key[..8]);
        std::fs::write(directory.join(&name), &original).unwrap();
        (directory, name)
    };
    let active_key = "c".repeat(64);
    let legacy_key = "d".repeat(64);
    let orphan_key = "e".repeat(64);
    let (active, active_name) = make_cache(&active_key, "active-writer");
    let (legacy, legacy_name) = make_cache(&legacy_key, "legacy-paused");
    let (orphan, _) = make_cache(&orphan_key, "orphan-with-source");
    app.ok(json!({"command":"media_split_temp_fixture","operation":"claim","ownerId":"101","keyHex":active_key}));
    let receipt = json!({"source":{"bytes":original.len(),"modified_ns":null},"source_digest":"f".repeat(64),
        "part_names":[legacy_name,"tdsplit_dddddddd_002_of_002.mp4"],"part_sizes":[original.len(),original.len()],
        "uploaded_docs":[null,null],"batch_message_ids":[null],"uncertain_batch":null});
    app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":legacy_key,"value":receipt}));
    app.ok(json!({"command":"split_lifecycle","operation":"sweep","directory":root}));
    assert_eq!(std::fs::read(active.join(&active_name)).unwrap(), original);
    assert_eq!(std::fs::read(legacy.join(&legacy_name)).unwrap(), original);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    assert_eq!(std::fs::read(active.join(&active_name)).unwrap(), original);
    assert_eq!(std::fs::read(legacy.join(&legacy_name)).unwrap(), original);
    assert!(
        !orphan.exists(),
        "A recognized orphan without recovery data was not reclaimed"
    );
    app.ok(json!({"command":"media_split_temp_fixture","operation":"release","ownerId":"101","keyHex":active_key}));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    assert!(!active.exists());
    assert_eq!(std::fs::read(legacy.join(&legacy_name)).unwrap(), original);
    assert_eq!(
        app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":legacy_key})),
        receipt
    );
    app.stop();
}

#[test]
fn a_legacy_receipt_without_a_provable_plan_never_loses_uploaded_documents_during_retry() {
    let fixture = Fixture::new();
    source(&fixture, 18);
    let mut app = prepare(&fixture, "upload_part_2");
    start(&mut app, "legacy-receipt");
    let failed = finish(&mut app, "legacy-receipt");
    let mut legacy = failed["receipt"].clone();
    assert!(legacy["uploaded_docs"][0].is_object(), "{failed}");
    legacy.as_object_mut().unwrap().remove("plan");
    app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":failed["key_hex"],"value":legacy}));
    app.ok(json!({"command":"split_lifecycle","operation":"discard_payloads","transfer":"legacy-receipt"}));
    let before = uploaded(&report(&mut app));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "legacy-receipt");
    let stopped = finish(&mut app, "legacy-receipt");
    assert!(
        stopped["error"]
            .as_str()
            .is_some_and(|error| error.contains("PLAN")
                || error.contains("LEGACY")
                || error.contains("RETAIN")
                || error.contains("CACHE")),
        "{stopped}"
    );
    assert_eq!(stopped["receipt"]["uploaded_docs"], legacy["uploaded_docs"]);
    assert_eq!(
        stopped["receipt"]["batch_message_ids"],
        legacy["batch_message_ids"]
    );
    assert_eq!(uploaded(&report(&mut app)), before);
    app.stop();
}

fn retained_second_part(app: &mut Backend, transfer: &str) -> (Value, Vec<u8>) {
    app.ok(json!({"command":"split_lifecycle","operation":"remote_hold","at":2}));
    start(app, transfer);
    let held = wait(app, transfer, |current| {
        current["remote_held"] == true && current["receipt"]["uploaded_docs"][0].is_object()
    });
    let path = PathBuf::from(held["cache_directory"].as_str().unwrap())
        .join(held["receipt"]["part_names"][1].as_str().unwrap());
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.is_empty());
    app.ok(json!({"command":"split_upload_cancel","transfer":transfer}));
    app.ok(json!({"command":"split_lifecycle","operation":"remote_release"}));
    let stopped = finish(app, transfer);
    assert!(stopped["error"].is_string(), "{stopped}");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    (stopped, bytes)
}

#[test]
fn automatic_maintenance_keeps_the_only_copy_after_the_original_is_missing_or_changed() {
    for missing in [true, false] {
        let fixture = Fixture::new();
        let original = source(&fixture, 18);
        let mut app = prepare(&fixture, "");
        let (stopped, payload) = retained_second_part(&mut app, "sole-copy");
        let path = PathBuf::from(stopped["cache_directory"].as_str().unwrap())
            .join(stopped["receipt"]["part_names"][1].as_str().unwrap());
        if missing {
            std::fs::rename(
                fixture.path("pipeline.mp4"),
                fixture.path("original-preserved.mp4"),
            )
            .unwrap();
        } else {
            let mut changed = original.clone();
            let middle = changed.len() / 2;
            changed[middle] ^= 1;
            fixture.write("pipeline.mp4", &changed);
        }
        let receipt = app.ok(
            json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]}),
        );
        app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        assert_eq!(app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]})), receipt);
        app.stop();
        let mut app = Backend::start(&fixture.0);
        app.ok(
            json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}),
        );
        start(&mut app, "sole-copy");
        let stopped = finish(&mut app, "sole-copy");
        assert!(stopped["error"].is_string(), "{stopped}");
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        app.stop();
    }
}

#[cfg(windows)]
#[test]
fn deferred_cleanup_retries_after_a_busy_file_closes_and_keeps_the_recovery_receipt() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let fixture = Fixture::new();
    source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    let (stopped, payload) = retained_second_part(&mut app, "deferred-delete");
    let path = PathBuf::from(stopped["cache_directory"].as_str().unwrap())
        .join(stopped["receipt"]["part_names"][1].as_str().unwrap());
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)
        .unwrap();
    let receipt = app
        .ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]}));
    let result = app.ok(json!({"command":"split_lifecycle","operation":"finish_cleanup","keyHex":stopped["key_hex"],"directory":stopped["cache_directory"]}));
    assert!(!result["errors"].as_array().unwrap().is_empty(), "{result}");
    assert_eq!(std::fs::read(&path).unwrap(), payload);
    assert!(pending(&fixture, stopped["key_hex"].as_str().unwrap()).is_some());
    assert_eq!(
        app.ok(
            json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]})
        ),
        receipt
    );
    drop(held);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    assert!(!path.exists());
    assert!(pending(&fixture, stopped["key_hex"].as_str().unwrap()).is_none());
    assert_eq!(
        app.ok(
            json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]})
        ),
        receipt
    );
    app.stop();
}

#[cfg(windows)]
#[test]
fn a_deferred_success_cleanup_never_downgrades_its_publication_proof_when_the_source_disappears() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let fixture = Fixture::new();
    source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    app.ok(json!({"command":"split_lifecycle","operation":"remote_hold","at":2}));
    start(&mut app, "published-cleanup");
    let held = wait(&mut app, "published-cleanup", |current| {
        current["remote_held"] == true && current["receipt"]["uploaded_docs"][0].is_object()
    });
    let directory = PathBuf::from(held["cache_directory"].as_str().unwrap());
    let marker = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(directory.join(".media-split-owner.json"))
        .unwrap();
    app.ok(json!({"command":"split_lifecycle","operation":"remote_release"}));
    let done = finish(&mut app, "published-cleanup");
    assert!(done["error"].is_null(), "{done}");
    let key = done["key_hex"].as_str().unwrap();
    assert_eq!(pending(&fixture, key).unwrap()["published"], true);
    let remote = report(&mut app);
    std::fs::rename(
        fixture.path("pipeline.mp4"),
        fixture.path("original-preserved.mp4"),
    )
    .unwrap();
    app.ok(json!({"command":"split_lifecycle","operation":"finish_cleanup","keyHex":key,"directory":directory}));
    assert_eq!(
        pending(&fixture, key).unwrap()["published"],
        true,
        "Generic cleanup erased durable publication success"
    );
    assert_eq!(report(&mut app)["rows"], remote["rows"]);
    drop(marker);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    assert!(!directory.exists());
    assert!(pending(&fixture, key).is_none());
    assert!(fixture.path("original-preserved.mp4").is_file());
    assert_eq!(report(&mut app)["rows"], remote["rows"]);
    app.stop();
}

fn pending(fixture: &Fixture, key: &str) -> Option<Value> {
    let entries = std::fs::read_dir(fixture.path(".media-split-temp-cleanups")).ok()?;
    entries
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .find(|value| value["key_hex"] == key)
}

#[test]
fn aggregate_capacity_is_shared_across_two_selected_roots_on_the_same_real_volume() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    app.ok(json!({"command":"split_lifecycle","operation":"remote_hold","at":2}));
    start(&mut app, "volume-first");
    let first = wait(&mut app, "volume-first", |current| {
        current["remote_held"] == true && current["receipt"]["uploaded_docs"][0].is_object()
    });
    let capacity = 256 * 1024;
    assert!(
        first["remaining_payload_bytes"].as_u64().unwrap() < capacity,
        "{first}"
    );
    sensor(&fixture, 64 * 1024 * 1024, capacity);
    std::fs::create_dir(fixture.path("stage-two")).unwrap();
    app.ok(json!({"command":"split_lifecycle","operation":"storage_set","directory":fixture.path("stage-two"),"maxCacheGb":4,"reserveGb":1}));
    start(&mut app, "volume-second");
    let second = wait(&mut app, "volume-second", |current| {
        current["finished"] == true
    });
    assert!(
        PathBuf::from(second["cache_directory"].as_str().unwrap())
            .starts_with(fixture.path("stage-two")),
        "{second}"
    );
    assert!(
        first["remaining_payload_bytes"].as_u64().unwrap()
            + second["remaining_payload_bytes"].as_u64().unwrap()
            <= capacity,
        "Cross-root work exceeded the shared cache ceiling"
    );
    let second = finish(&mut app, "volume-second");
    assert!(
        second["error"]
            .as_str()
            .is_some_and(|error| error.contains("CAPACITY")
                || error.contains("SPACE")
                || error.contains("DISK")),
        "{second}"
    );
    app.ok(json!({"command":"split_lifecycle","operation":"remote_release"}));
    let first = finish(&mut app, "volume-first");
    assert_eq!(first["remaining_payload_bytes"], 0, "{first}");
    assert_eq!(second["remaining_payload_bytes"], 0, "{second}");
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

fn ffmpeg() -> PathBuf {
    std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

fn source(fixture: &Fixture, seconds: u32) -> Vec<u8> {
    source_with_b_frames(fixture, seconds, 0)
}

fn source_with_b_frames(fixture: &Fixture, seconds: u32, b_frames: u32) -> Vec<u8> {
    let output = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=24",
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
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "24",
            "-keyint_min",
            "24",
            "-sc_threshold",
            "0",
            "-bf",
        ])
        .arg(b_frames.to_string())
        .args([
            "-b:v",
            "192k",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-movflags",
            "+faststart",
            "-y",
            "-t",
        ])
        .arg(seconds.to_string())
        .arg(fixture.path("pipeline.mp4"))
        .output()
        .expect("Real FFmpeg is required");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fixture.read("pipeline.mp4");
    assert!(bytes.len() as u64 > PART_BYTES);
    bytes
}

fn sensor(fixture: &Fixture, available: u64, max_cache: u64) {
    fixture.write(
        "media-split-capacity-fixture.json",
        serde_json::to_vec(&json!({
            "available_bytes":available, "max_cache_bytes":max_cache, "reserve_bytes":4096,
        }))
        .unwrap(),
    );
}

fn prepare(fixture: &Fixture, fault: &str) -> Backend {
    sensor(fixture, 64 * 1024 * 1024, 4 * 1024 * 1024);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    std::fs::create_dir(fixture.path("stage-one")).unwrap();
    app.ok(json!({"command":"split_lifecycle","operation":"storage_set","owner":"101","directory":fixture.path("stage-one"),"maxCacheGb":4,"reserveGb":1}));
    app.ok(
        json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":fault}),
    );
    app
}

fn start(app: &mut Backend, transfer: &str) {
    app.ok(json!({"command":"split_upload_start","source":"pipeline.mp4","transfer":transfer,"owner":"101","videoMode":"file"}));
}

fn status(app: &mut Backend, transfer: &str) -> Value {
    app.ok(json!({"command":"split_upload_status","transfer":transfer}))
}

fn finish(app: &mut Backend, transfer: &str) -> Value {
    app.ok(json!({"command":"split_upload_finish","transfer":transfer}))
}

fn wait(app: &mut Backend, transfer: &str, mut condition: impl FnMut(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let current = status(app, transfer);
        if condition(&current) {
            return current;
        }
        if current["finished"] == true {
            let stopped = finish(app, transfer);
            panic!("Split journey stopped before reaching its boundary: {stopped}");
        }
        assert!(
            Instant::now() < deadline,
            "Split journey did not reach its boundary: {current}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn report(app: &mut Backend) -> Value {
    app.ok(json!({"command":"split_remote_report"}))
}

fn uploaded(report: &Value) -> Vec<Value> {
    report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "upload_bytes")
        .cloned()
        .collect()
}

#[test]
fn split_upload_keeps_at_most_two_payloads_and_releases_each_confirmed_document() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    app.ok(json!({"command":"split_lifecycle","operation":"remote_hold","at":2}));
    start(&mut app, "bounded-upload");
    let held = wait(&mut app, "bounded-upload", |current| {
        current["remote_held"] == true
    });
    let receipt = &held["receipt"];
    assert_eq!(receipt["plan"]["version"], 1, "{held}");
    assert!(
        receipt["plan"]["parts"].as_array().unwrap().len() >= 3,
        "{held}"
    );
    assert!(receipt["uploaded_docs"][0].is_object(), "{held}");
    let first = receipt["part_names"][0].as_str().unwrap();
    assert!(
        !PathBuf::from(held["cache_directory"].as_str().unwrap())
            .join(first)
            .exists(),
        "A confirmed document still occupies its local payload"
    );
    assert!(held["peak_payload_files"].as_u64().unwrap() <= 2, "{held}");
    assert!(
        held["peak_payload_bytes"].as_u64().unwrap() <= PART_BYTES * 2,
        "{held}"
    );
    app.ok(json!({"command":"split_lifecycle","operation":"remote_release"}));
    let done = finish(&mut app, "bounded-upload");
    assert!(done["error"].is_null(), "{done}");
    assert!(
        done["result"]
            .as_str()
            .is_some_and(|id| id.parse::<i32>().is_ok_and(|id| id > 0)),
        "{done}"
    );
    assert!(done["peak_payload_files"].as_u64().unwrap() <= 2, "{done}");
    assert!(
        done["peak_payload_bytes"].as_u64().unwrap() <= PART_BYTES * 2,
        "{done}"
    );
    assert_eq!(done["remaining_payload_bytes"], 0, "{done}");
    assert_eq!(fixture.read("pipeline.mp4"), original);
    let remote = report(&mut app);
    assert!(uploaded(&remote).len() >= 3, "{remote}");
    let expected_frames = frame_hashes(&fixture.path("pipeline.mp4"));
    let expected_audio = audio_packet_hashes(&fixture.path("pipeline.mp4"));
    let mut audio = vec![Vec::new(); expected_audio.len()];
    let mut frames = Vec::new();
    for part in uploaded(&remote) {
        let part = fixture.path(part["payload_path"].as_str().unwrap());
        assert_eq!(
            audio_tracks(&part),
            2,
            "An uploaded part dropped an audio stream"
        );
        frames.extend(frame_hashes(&part));
        for (index, packets) in audio_packet_hashes(&part).into_iter().enumerate() {
            audio[index].extend(packets);
        }
    }
    assert_eq!(
        frames, expected_frames,
        "Per-part remux lost, repeated or changed video frames"
    );
    assert_eq!(
        audio, expected_audio,
        "Per-part remux lost, repeated or changed audio packets"
    );
    app.stop();
}

#[test]
fn split_upload_preserves_reordered_video_frames_and_both_audio_packet_sequences() {
    let fixture = Fixture::new();
    let original = source_with_b_frames(&fixture, 12, 2);
    let expected_frames = frame_hashes(&fixture.path("pipeline.mp4"));
    let expected_audio = audio_packet_hashes(&fixture.path("pipeline.mp4"));
    let mut app = prepare(&fixture, "");
    start(&mut app, "b-frame-continuity");
    let done = finish(&mut app, "b-frame-continuity");
    assert!(done["error"].is_null(), "{done}");
    let mut frames = Vec::new();
    let mut audio = vec![Vec::new(); expected_audio.len()];
    for part in uploaded(&report(&mut app)) {
        let path = fixture.path(part["payload_path"].as_str().unwrap());
        frames.extend(frame_hashes(&path));
        let tracks = audio_packet_hashes(&path);
        assert_eq!(tracks.len(), expected_audio.len());
        for (index, packets) in tracks.into_iter().enumerate() {
            audio[index].extend(packets);
        }
    }
    assert_eq!(frames, expected_frames);
    assert_eq!(audio, expected_audio);
    assert_eq!(done["remaining_payload_bytes"], 0);
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

#[test]
fn audio_only_split_upload_keeps_every_packet_and_releases_staging_payloads() {
    let fixture = Fixture::new();
    let output = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-t",
            "18",
        ])
        .arg(fixture.path("pipeline.mp3"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let original = fixture.read("pipeline.mp3");
    assert!(original.len() as u64 > PART_BYTES);
    let expected_audio = audio_packet_hashes(&fixture.path("pipeline.mp3"));
    let mut app = prepare(&fixture, "");
    app.ok(json!({"command":"split_upload_start","source":"pipeline.mp3","transfer":"audio-continuity","owner":"101","videoMode":"file"}));
    let done = finish(&mut app, "audio-continuity");
    assert!(done["error"].is_null(), "{done}");
    let mut audio = vec![Vec::new(); expected_audio.len()];
    for part in uploaded(&report(&mut app)) {
        let tracks = audio_packet_hashes(&fixture.path(part["payload_path"].as_str().unwrap()));
        assert_eq!(tracks.len(), expected_audio.len());
        for (index, packets) in tracks.into_iter().enumerate() {
            audio[index].extend(packets);
        }
    }
    assert_eq!(audio, expected_audio);
    assert_eq!(done["remaining_payload_bytes"], 0);
    assert_eq!(fixture.read("pipeline.mp3"), original);
    app.stop();
}

#[test]
fn failed_split_upload_releases_regenerable_payloads_and_retries_only_unuploaded_parts() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "upload_part_2");
    start(&mut app, "partial-recovery");
    let failed = finish(&mut app, "partial-recovery");
    assert!(failed["error"].is_string(), "{failed}");
    let old_receipt = failed["receipt"].clone();
    assert!(old_receipt["uploaded_docs"][0].is_object(), "{failed}");
    assert!(
        old_receipt["uploaded_docs"]
            .as_array()
            .unwrap()
            .iter()
            .any(Value::is_null),
        "{failed}"
    );
    assert_eq!(failed["remaining_payload_bytes"], 0, "{failed}");
    let before = uploaded(&report(&mut app));
    app.ok(json!({"command":"split_lifecycle","operation":"discard_payloads","transfer":"partial-recovery"}));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "partial-recovery");
    let done = finish(&mut app, "partial-recovery");
    assert!(done["error"].is_null(), "{done}");
    let after = uploaded(&report(&mut app));
    let first_name = old_receipt["part_names"][0].as_str().unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|event| event["name"] == first_name)
            .count(),
        before
            .iter()
            .filter(|event| event["name"] == first_name)
            .count()
    );
    assert!(after.len() > before.len());
    assert_eq!(fixture.read("pipeline.mp4"), original);
    assert_eq!(done["remaining_payload_bytes"], 0, "{done}");
    app.stop();
}

#[test]
fn uncertain_publication_after_restart_reconciles_without_source_bytes_or_duplicate_messages() {
    let fixture = Fixture::new();
    source(&fixture, 18);
    let mut app = prepare(&fixture, "reply_lost");
    start(&mut app, "uncertain-publication");
    let failed = finish(&mut app, "uncertain-publication");
    assert!(failed["error"].is_string(), "{failed}");
    assert!(failed["receipt"]["uncertain_batch"].is_number(), "{failed}");
    let before = report(&mut app);
    app.ok(json!({"command":"split_lifecycle","operation":"discard_payloads","transfer":"uncertain-publication"}));
    app.stop();
    std::fs::rename(
        fixture.path("pipeline.mp4"),
        fixture.path("original-preserved.mp4"),
    )
    .unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "uncertain-publication");
    let done = finish(&mut app, "uncertain-publication");
    assert!(done["error"].is_null(), "{done}");
    let after = report(&mut app);
    assert_eq!(uploaded(&after), uploaded(&before));
    let rows = after["rows"].as_array().unwrap();
    for existing in before["rows"].as_array().unwrap() {
        assert_eq!(
            rows.iter().filter(|row| *row == existing).count(),
            1,
            "Reconciliation changed or duplicated a published message"
        );
    }
    assert_eq!(
        rows.len(),
        failed["receipt"]["part_names"].as_array().unwrap().len()
    );
    let mut documents = std::collections::HashSet::new();
    let mut messages = std::collections::HashSet::new();
    for row in rows {
        assert!(documents.insert(row["document"].as_i64().unwrap()));
        assert!(messages.insert(row["id"].as_i64().unwrap()));
    }
    assert!(fixture.path("original-preserved.mp4").is_file());
    app.stop();
}

#[test]
fn an_invalid_persisted_packet_plan_preserves_the_receipt_and_remaining_source_copy() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    let (stopped, payload) = retained_second_part(&mut app, "invalid-packet-plan");
    let mut invalid = stopped["receipt"].clone();
    invalid["plan"]["parts"][1]["ranges"][0]["stream"] = json!(999);
    let path = PathBuf::from(stopped["cache_directory"].as_str().unwrap())
        .join(invalid["part_names"][1].as_str().unwrap());
    app.ok(json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"],"value":invalid}));
    let remote_before = report(&mut app);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    assert_eq!(std::fs::read(&path).unwrap(), payload);
    start(&mut app, "invalid-packet-plan");
    let done = finish(&mut app, "invalid-packet-plan");
    assert!(
        done["error"]
            .as_str()
            .is_some_and(|error| error.contains("PLAN_INVALID")),
        "{done}"
    );
    assert_eq!(
        app.ok(
            json!({"command":"split_lifecycle","operation":"receipt","keyHex":stopped["key_hex"]})
        ),
        invalid
    );
    assert_eq!(std::fs::read(&path).unwrap(), payload);
    assert_eq!(report(&mut app), remote_before);
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

#[test]
fn file_reference_recovery_preserves_confirmed_batch_ids_and_only_regenerates_the_unconfirmed_batch(
) {
    let fixture = Fixture::new();
    let original = source(&fixture, 60);
    let mut app = prepare(&fixture, "file_reference_after_first");
    start(&mut app, "later-batch-reference");
    let failed = finish(&mut app, "later-batch-reference");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("FILE_REFERENCE")),
        "{failed}"
    );
    let receipt = &failed["receipt"];
    assert!(
        receipt["part_names"].as_array().unwrap().len() > 10,
        "{failed}"
    );
    let first_ids = receipt["batch_message_ids"][0].clone();
    assert!(first_ids.is_array(), "{failed}");
    let first_count = first_ids.as_array().unwrap().len();
    let before = uploaded(&report(&mut app));
    app.ok(json!({"command":"split_lifecycle","operation":"discard_payloads","transfer":"later-batch-reference"}));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "later-batch-reference");
    let done = finish(&mut app, "later-batch-reference");
    assert!(done["error"].is_null(), "{done}");
    let after = report(&mut app);
    for name in receipt["part_names"]
        .as_array()
        .unwrap()
        .iter()
        .take(first_count)
    {
        assert_eq!(
            uploaded(&after)
                .iter()
                .filter(|event| event["name"] == *name)
                .count(),
            before.iter().filter(|event| event["name"] == *name).count(),
            "A confirmed batch was uploaded again"
        );
    }
    let published_first = after["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "send_group")
        .unwrap();
    assert_eq!(published_first["ids"], first_ids);
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

#[test]
fn a_running_real_splitter_is_killed_and_reaped_before_cancellation_releases_temporary_payloads() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    app.ok(json!({"command":"split_lifecycle","operation":"slow","enabled":true}));
    start(&mut app, "cancel-real-ffmpeg");
    let running = wait(&mut app, "cancel-real-ffmpeg", |current| {
        current["ffmpeg_pid"].as_u64().is_some_and(|pid| pid > 0)
            && current["remaining_payload_bytes"].as_u64().unwrap_or(0) > 0
    });
    let pid = running["ffmpeg_pid"].as_u64().unwrap() as u32;
    assert_process_live(pid);
    app.ok(json!({"command":"split_upload_cancel","transfer":"cancel-real-ffmpeg"}));
    let done = finish(&mut app, "cancel-real-ffmpeg");
    assert!(
        done["error"]
            .as_str()
            .is_some_and(|error| error.contains("cancel")),
        "{done}"
    );
    assert_process_stopped(pid);
    assert_eq!(done["remaining_payload_bytes"], 0, "{done}");
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

#[test]
fn space_admission_and_a_mid_write_capacity_loss_fail_cleanly_without_filling_the_host_volume() {
    let fixture = Fixture::new();
    let original = source(&fixture, 18);
    let mut app = prepare(&fixture, "");
    sensor(&fixture, 0, 4 * 1024 * 1024);
    start(&mut app, "space-admission");
    let failed = finish(&mut app, "space-admission");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("SPACE")
                || error.contains("DISK")
                || error.contains("CAPACITY")),
        "{failed}"
    );
    assert_eq!(failed["remaining_payload_bytes"], 0, "{failed}");
    assert!(uploaded(&report(&mut app)).is_empty());
    sensor(&fixture, 64 * 1024 * 1024, 4 * 1024 * 1024);
    app.ok(json!({"command":"split_lifecycle","operation":"slow","enabled":true}));
    start(&mut app, "space-loss");
    let running = wait(&mut app, "space-loss", |current| {
        current["ffmpeg_pid"].as_u64().is_some_and(|pid| pid > 0)
            && current["remaining_payload_bytes"].as_u64().unwrap_or(0) > 0
    });
    let pid = running["ffmpeg_pid"].as_u64().unwrap() as u32;
    sensor(&fixture, 0, 4 * 1024 * 1024);
    let failed = finish(&mut app, "space-loss");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("SPACE")
                || error.contains("DISK")
                || error.contains("CAPACITY")),
        "{failed}"
    );
    assert_process_stopped(pid);
    assert_eq!(failed["remaining_payload_bytes"], 0, "{failed}");
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

#[test]
fn selected_staging_directory_persists_and_reset_keeps_old_root_recovery_discoverable() {
    let fixture = Fixture::new();
    source(&fixture, 18);
    let mut app = prepare(&fixture, "upload_part_2");
    let configured =
        app.ok(json!({"command":"split_lifecycle","operation":"storage_get","owner":"101"}));
    assert!(PathBuf::from(configured["directory"].as_str().unwrap())
        .starts_with(fixture.path("stage-one")));
    start(&mut app, "old-root-recovery");
    let failed = finish(&mut app, "old-root-recovery");
    assert!(failed["receipt"]["plan"].is_object(), "{failed}");
    let key = failed["key_hex"].clone();
    let receipt = failed["receipt"].clone();
    let old_root = configured["directory"].clone();
    app.stop();
    let mut app = Backend::start(&fixture.0);
    assert_eq!(
        app.ok(json!({"command":"split_lifecycle","operation":"storage_get","owner":"101"}))
            ["directory"],
        old_root
    );
    let reset = app.ok(json!({"command":"split_lifecycle","operation":"storage_set","owner":"101","directory":null,"maxCacheGb":4,"reserveGb":1}));
    assert_eq!(reset["uses_system_temp"], true, "{reset}");
    let roots = app.ok(json!({"command":"split_lifecycle","operation":"known_roots"}));
    assert!(
        roots.as_array().unwrap().contains(&old_root),
        "Reset discarded a root containing recoverable upload metadata: {roots}"
    );
    let status = app
        .ok(json!({"command":"split_lifecycle","operation":"receipt","owner":"101","keyHex":key}));
    assert_eq!(status, receipt);
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "old-root-recovery");
    let done = finish(&mut app, "old-root-recovery");
    assert!(done["error"].is_null(), "{done}");
    app.stop();
}

#[test]
fn the_system_staging_root_is_counted_once_after_an_upload_records_its_canonical_path() {
    let fixture = Fixture::new();
    let original = source(&fixture, 12);
    sensor(&fixture, 64 * 1024 * 1024, 4 * 1024 * 1024);
    let scratch = fixture.1.path("system-temp");
    std::fs::create_dir(&scratch).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMPDIR", &scratch)
        .env("TMP", &scratch)
        .env("TEMP", &scratch);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_lifecycle","operation":"storage_set","directory":null,"maxCacheGb":4,"reserveGb":1}));
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":"upload_part_2"}));
    start(&mut app, "system-root-history");
    let stopped = finish(&mut app, "system-root-history");
    assert!(stopped["error"].is_string(), "{stopped}");
    let directory = PathBuf::from(stopped["cache_directory"].as_str().unwrap());
    assert!(
        directory.starts_with(scratch.canonicalize().unwrap()),
        "{stopped}"
    );
    let roots = app.ok(json!({"command":"split_lifecycle","operation":"known_roots"}));
    assert_eq!(roots.as_array().unwrap().len(), 1, "{roots}");
    assert_eq!(
        PathBuf::from(roots[0].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        directory.parent().unwrap()
    );
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.ok(json!({"command":"split_lifecycle","operation":"maintenance"}));
    app.stop();
}

#[cfg(windows)]
fn check_staging_acl(path: &std::path::Path, script: &str) {
    let result = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            r#"$ErrorActionPreference = 'Stop'
            $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
            $acl = [IO.Directory]::GetAccessControl($env:STAGING_FIXTURE)
            {script}"#
        ))
        .env("STAGING_FIXTURE", path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(windows)]
#[test]
fn windows_new_staging_root_is_private_to_the_user_and_reusable_for_split_uploads() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.1 .0);
    let root = app.ok(json!({"command":"staging_root","parent":"stage-one"}));
    app.stop();
    let base = fixture.1.path("stage-one");
    let staging = base.join(root["name"].as_str().unwrap());
    check_staging_acl(
        &staging,
        r#"
        if ($acl.GetOwner([System.Security.Principal.SecurityIdentifier]) -ne $user) { throw 'Unexpected staging owner' }
        if (!$acl.AreAccessRulesProtected) { throw 'Staging inherited its parent permissions' }
        foreach ($rule in $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
            if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin @($user.Value, 'S-1-5-18')) { throw 'Unexpected staging access' }
        }
    "#,
    );
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let saved =
        app.ok(json!({"command":"split_lifecycle","operation":"storage_set","directory":base}));
    assert_eq!(
        PathBuf::from(saved["directory"].as_str().unwrap()),
        staging.canonicalize().unwrap()
    );
    app.stop();
}

#[test]
fn a_selected_staging_root_uploads_with_an_existing_inherited_permission_system_root() {
    let fixture = Fixture::new();
    let original = source(&fixture, 12);
    sensor(&fixture, 64 * 1024 * 1024, 4 * 1024 * 1024);
    let scratch = fixture.1.path("legacy-system-temp");
    std::fs::create_dir(&scratch).unwrap();
    #[cfg(windows)]
    let leaf = "telegram-drive-staging".to_owned();
    #[cfg(unix)]
    let leaf = format!("telegram-drive-staging-{}", unsafe { libc::geteuid() });
    let inherited = scratch.join(leaf);
    std::fs::create_dir(&inherited).unwrap();
    // Elevated Windows accounts can default to Administrators as owner. This
    // legacy fixture models a user-owned root that still inherits its ACL.
    #[cfg(windows)]
    check_staging_acl(
        &inherited,
        r#"
        if ($acl.GetOwner([System.Security.Principal.SecurityIdentifier]) -ne $user) {
            $acl.SetOwner($user)
            [IO.Directory]::SetAccessControl($env:STAGING_FIXTURE, $acl)
        }
        if (([IO.Directory]::GetAccessControl($env:STAGING_FIXTURE)).AreAccessRulesProtected) { throw 'Expected inherited access' }
    "#,
    );
    std::fs::create_dir(fixture.path("stage-one")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMPDIR", &scratch)
        .env("TMP", &scratch)
        .env("TEMP", &scratch);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_lifecycle","operation":"storage_set","directory":fixture.path("stage-one"),"maxCacheGb":4,"reserveGb":1}));
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":PART_BYTES,"fault":""}));
    start(&mut app, "legacy-root-permissions");
    let done = finish(&mut app, "legacy-root-permissions");
    assert!(done["error"].is_null(), "{done}");
    assert_eq!(done["remaining_payload_bytes"], 0);
    assert_eq!(fixture.read("pipeline.mp4"), original);
    app.stop();
}

fn assert_process_live(pid: u32) {
    assert!(
        process_live(pid),
        "The real FFmpeg child was not alive: {pid}"
    );
}
fn assert_process_stopped(pid: u32) {
    assert!(
        !process_live(pid),
        "The real FFmpeg child was not reaped: {pid}"
    );
}
fn process_live(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0;
        let observed = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        observed != 0 && code == 259
    }
}
