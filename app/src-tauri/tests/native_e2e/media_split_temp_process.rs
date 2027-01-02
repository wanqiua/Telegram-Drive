//! Independent native-process journeys using real FFmpeg media splitting,
//! persisted ownership/receipts, manual cleanup and an inactive profile DB.
//! Telegram upload/publication is controlled; installed-app acceptance remains separate.
use super::{retry_upload_fixture, Backend, Fixture};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const CLEANUP: &str = "media_split_temp_fixture";
const SOURCE: &str = "owned-original.mp4";
const OWNER_FILE: &str = ".media-split-owner.json";

fn ffmpeg() -> PathBuf {
    std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

fn real_source(fixture: &Fixture) -> u64 {
    let output = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=12",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "8",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-g",
            "12",
            "-keyint_min",
            "12",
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
        .arg(fixture.path(SOURCE))
        .output()
        .expect("Real FFmpeg is required");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.path(SOURCE).metadata().unwrap().len()
}

fn child(fixture: &Fixture) -> Backend {
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    // Both the real uploader and cleanup protocol resolve the same private staging.
    command
        .env("TEMP", &fixture.0)
        .env("TMP", &fixture.0)
        .env("TMPDIR", &fixture.0)
        .env("TELEGRAM_DRIVE_TEST_FFMPEG", ffmpeg());
    Backend::start_with(&fixture.0, command)
}

fn request(operation: &str) -> Value {
    json!({"command":CLEANUP,"operation":operation,"ownerId":"101"})
}

fn staged_directories(root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            (entry.file_type().unwrap().is_dir()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("media-split-cache-"))
            .then(|| entry.path())
        })
        .collect()
}

fn snapshot(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            (
                entry.file_name().to_str().unwrap().to_string(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

fn receipt(fixture: &Fixture) -> (String, Value) {
    let database = sqlite::Connection::open_with_flags(
        fixture.path("workspace/101/workspace.db"),
        sqlite::OpenFlags::new().with_read_only(),
    )
    .unwrap();
    let mut statement = database
        .prepare("SELECT id,value FROM workspace_records WHERE kind='media-split-v2'")
        .unwrap();
    assert_eq!(statement.next().unwrap(), sqlite::State::Row);
    let id = statement.read::<String, _>(0).unwrap();
    let value = serde_json::from_str(&statement.read::<String, _>(1).unwrap()).unwrap();
    assert_eq!(statement.next().unwrap(), sqlite::State::Done);
    (id, value)
}

#[test]
fn split_temp_real_ffmpeg_upload_keeps_owner_marker_and_recovery_bytes_through_failure_cleanup_and_restart(
) {
    let fixture = Fixture::new();
    let size = real_source(&fixture);
    let original = fixture.read(SOURCE);
    let original_hash = Sha256::digest(&original);
    let mut app = child(&fixture);
    app.ok(json!({"command":"seed_account","owner":101}));
    let status = app.ok(request("status"));
    let staging = PathBuf::from(status["directory"].as_str().unwrap());
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":(size*3/5).max(4096),"fault":"reply_lost"}));
    let error = app.failure(
        json!({"command":"split_upload","productionEntry":true,"source":SOURCE,"videoMode":"file"}),
    );
    assert!(error.contains("reply lost"), "{error}");
    let directories = staged_directories(&staging);
    assert_eq!(directories.len(), 1);
    let cache = &directories[0];
    let saved = snapshot(cache);
    let marker =
        serde_json::from_slice::<Value>(&std::fs::read(cache.join(OWNER_FILE)).unwrap()).unwrap();
    assert_eq!(marker["owner_id"], 101);
    assert_eq!(
        PathBuf::from(marker["app_root"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        fixture.0.canonicalize().unwrap()
    );
    assert_eq!(
        PathBuf::from(marker["source"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        fixture.path(SOURCE).canonicalize().unwrap()
    );
    assert_eq!(marker["transfer_id"], "synthetic-split-upload");
    let key = marker["key_hex"].as_str().unwrap();
    assert_eq!(key.len(), 64);
    assert_eq!(
        cache.file_name().unwrap().to_str().unwrap(),
        format!("media-split-cache-{}", &key[..32])
    );
    let mut total_duration = 0.0;
    let mut media_count = 0;
    let remote_before = app.ok(json!({"command":"split_remote_report"}));
    for part in remote_before["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "upload_bytes")
    {
        let name = part["name"].as_str().unwrap();
        media_count += 1;
        assert!(name.starts_with(&format!("tdsplit_{}", &key[..8])));
        let probe = Command::new(ffmpeg().with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        }))
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type:format=duration",
            "-of",
            "json",
        ])
        .arg(fixture.path(part["payload_path"].as_str().unwrap()))
        .output()
        .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let metadata: Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert!(metadata["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stream| stream["codec_type"] == "video"));
        assert!(metadata["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stream| stream["codec_type"] == "audio"));
        total_duration += metadata["format"]["duration"]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap();
    }
    assert!(media_count >= 2);
    assert!(
        saved.iter().all(|(name, _)| name == OWNER_FILE),
        "Uploaded payloads should already be released"
    );
    assert!((7.8..9.0).contains(&total_duration), "{total_duration}");
    let (receipt_id, saved_receipt) = receipt(&fixture);
    assert_eq!(receipt_id, format!("media:{key}"));
    assert!(saved_receipt["uploaded_docs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|document| !document.is_null()));
    assert_eq!(saved_receipt["uncertain_batch"], 0);
    // The failed uploader has released its actual OS lease before manual operations.
    app.ok(json!({"command":CLEANUP,"operation":"claim","ownerId":"101","keyHex":key}));
    app.ok(json!({"command":CLEANUP,"operation":"release","ownerId":"101","keyHex":key}));
    let status = app.ok(request("status"));
    assert_eq!(status["reclaimable_bytes"], 0);
    assert_eq!(status["retained_entries"], 1);
    let result = app.ok(request("clear"));
    assert_eq!(result["freed_bytes"], 0);
    assert_eq!(result["removed_entries"], 0);
    assert_eq!(snapshot(cache), saved);
    assert_eq!(receipt(&fixture).1, saved_receipt);
    assert_eq!(Sha256::digest(fixture.read(SOURCE)), original_hash);
    app.stop();
    let mut app = child(&fixture);
    let clear = app.ok(request("clear"));
    assert_eq!(clear["freed_bytes"], 0);
    assert_eq!(snapshot(cache), saved);
    app.ok(json!({"command":"split_remote_start"}));
    app.ok(
        json!({"command":"split_upload","productionEntry":true,"source":SOURCE,"videoMode":"file"}),
    );
    assert!(
        !cache.exists(),
        "Confirmed publication should remove its actual staging"
    );
    let remote_after = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(remote_after["rows"], remote_before["rows"]);
    assert_eq!(remote_after["events"], remote_before["events"]);
    assert_eq!(Sha256::digest(fixture.read(SOURCE)), original_hash);
    let status = app.ok(request("status"));
    assert_eq!(status["entry_count"], 0);
    app.stop();
}

fn owner_directory(fixture: &Fixture, staging: &Path, key: &str, transfer: &str) -> PathBuf {
    let path = staging.join(format!("media-split-cache-{}", &key[..32]));
    std::fs::create_dir(&path).unwrap();
    let owner = json!({"version":1,"owner_id":101,"app_root":fixture.0,"transfer_id":transfer,
        "key_hex":key,"source":fixture.path(SOURCE)});
    std::fs::write(path.join(OWNER_FILE), serde_json::to_vec(&owner).unwrap()).unwrap();
    std::fs::write(
        path.join(format!("tdsplit_{}_001_of_002.mp4", &key[..8])),
        b"generated retained media",
    )
    .unwrap();
    path
}

#[test]
fn split_temp_reads_inactive_profile_database_without_recovering_or_mutating_its_queue() {
    let fixture = Fixture::new();
    fixture.write(SOURCE, b"original outside disposable staging");
    let mut app = child(&fixture);
    app.ok(json!({"command":"seed_account","owner":101}));
    let staging = PathBuf::from(app.ok(request("status"))["directory"].as_str().unwrap());
    app.stop();
    let profile = json!({"primary_owner":101,"active_owner":101,"profiles":[
        {"owner_id":101,"display_name":"Primary","username":null,"api_id":0,
        "session_rel_path":"telegram.session","shares_db_rel_path":"shares.db","transfers_db_rel_path":"transfers.db",
        "vault_rel_path":"encryption/vault.v2","last_active_at":1},
        {"owner_id":202,"display_name":"Inactive","username":null,"api_id":0,
        "session_rel_path":"profiles/202/telegram.session","shares_db_rel_path":"profiles/202/shares.db",
        "transfers_db_rel_path":"profiles/202/transfers.db","vault_rel_path":"profiles/202/vault.v2","last_active_at":1}
    ]});
    std::fs::create_dir_all(fixture.path("profiles/202")).unwrap();
    fixture.write("profiles.json", serde_json::to_vec(&profile).unwrap());
    // Legacy queues may contain jobs from another login. Their old-owner source
    // must stay protected even while this profile is inactive and unmounted.
    let mut job = retry_upload_fixture("inactive-paused-source", "101", "paused");
    job["path"] = json!(fixture.path(SOURCE));
    job["tempZipPath"] = Value::Null;
    job["folderId"] = json!(9);
    job["protectionMode"] = json!("standard");
    let payload = serde_json::to_string(&job).unwrap();
    {
        let database = sqlite::open(fixture.path("profiles/202/transfers.db")).unwrap();
        database
            .execute("CREATE TABLE transfer_jobs (payload_json TEXT NOT NULL)")
            .unwrap();
        let mut insert = database
            .prepare("INSERT INTO transfer_jobs(payload_json) VALUES (?)")
            .unwrap();
        insert.bind((1, payload.as_str())).unwrap();
        assert_eq!(insert.next().unwrap(), sqlite::State::Done);
    }
    let retained = owner_directory(
        &fixture,
        &staging,
        &"9".repeat(64),
        "inactive-paused-source",
    );
    let disposable = owner_directory(
        &fixture,
        &staging,
        &"a".repeat(64),
        "unclaimed-failed-source",
    );
    let saved = snapshot(&retained);
    let source = fixture.read(SOURCE);
    let mut app = child(&fixture);
    let status = app.ok(request("status"));
    assert_eq!(status["retained_entries"], 1, "{status}");
    assert_eq!(status["reclaimable_entries"], 1, "{status}");
    let result = app.ok(request("clear"));
    assert_eq!(result["removed_entries"], 1, "{result}");
    assert!(!disposable.exists());
    assert_eq!(snapshot(&retained), saved);
    assert_eq!(fixture.read(SOURCE), source);
    let database = sqlite::Connection::open_with_flags(
        fixture.path("profiles/202/transfers.db"),
        sqlite::OpenFlags::new().with_read_only(),
    )
    .unwrap();
    let mut query = database
        .prepare("SELECT payload_json FROM transfer_jobs")
        .unwrap();
    assert_eq!(query.next().unwrap(), sqlite::State::Row);
    assert_eq!(query.read::<String, _>(0).unwrap(), payload);
    assert_eq!(query.next().unwrap(), sqlite::State::Done);
    assert_eq!(
        fixture.read("profiles.json"),
        serde_json::to_vec(&profile).unwrap()
    );
    app.stop();
}
