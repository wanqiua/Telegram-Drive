//! Manual upload-split cleanup through the native child, real task/receipt stores,
//! account validation and real filesystem unlinking. No Telegram transport is
//! exercised; real installed-device cleanup acceptance remains separate.
use super::{retry_upload_fixture, Backend, Fixture};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[test]
fn split_temp_legacy_task_keys_clear_terminal_caches_without_changing_tasks_or_paused_payloads() {
    let fixture = Fixture::new();
    fixture.write(
        "original.mp4",
        b"synthetic legacy source; original bytes must remain",
    );
    let original = fixture.read("original.mp4");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let mut disposable = Vec::new();
    let mut paused = None;
    for (index, status) in ["failed", "cancelled", "completed", "paused"]
        .iter()
        .enumerate()
    {
        let id = format!("legacy-{status}");
        let mut job = retry_upload_fixture(&id, "101", status);
        job["path"] = json!(fixture.path("original.mp4"));
        job["protectionMode"] = json!("standard");
        job["tempZipPath"] = Value::Null;
        job["folderId"] = json!(9);
        job["retryAt"] = Value::Null;
        app.ok(json!({"command":"save_transfer","job":job}));
        let identity =
            app.ok(json!({"command":COMMAND,"operation":"key","ownerId":"101","job":job}));
        let key_hex = identity["key_hex"].as_str().unwrap();
        assert_eq!(key_hex.len(), 64, "{identity}");
        let path = root.join(format!("media-split-cache-{}", &key_hex[..32]));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join(format!("tdsplit_{}_001_of_002.mp4", &key_hex[..8])),
            vec![0x42; 4096 + index],
        )
        .unwrap();
        assert!(!path.join(".media-split-owner.json").exists());
        let bytes = directory_bytes(&path);
        if *status == "paused" {
            paused = Some((path, bytes));
        } else {
            disposable.push((path, bytes));
        }
    }
    let before = app.ok(json!({"command":"transfers"}));
    let expected: u64 = disposable.iter().map(|(_, bytes)| bytes).sum();
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_entries"], 3, "{status}");
    assert_eq!(status["reclaimable_bytes"], expected, "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["removed_entries"], 3, "{clear}");
    assert_eq!(clear["freed_bytes"], expected, "{clear}");
    assert_eq!(clear["failed_entries"], 0, "{clear}");
    for (path, _) in &disposable {
        assert!(!path.exists());
    }
    let (paused, bytes) = paused.unwrap();
    assert_eq!(directory_bytes(&paused), bytes);
    assert_eq!(app.ok(json!({"command":"transfers"})), before);
    assert_eq!(fixture.read("original.mp4"), original);
    app.stop();
}

#[test]
fn split_temp_keeps_the_only_remaining_source_copy_even_without_an_upload_receipt() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let only_copy = manifest_directory(
        &fixture,
        &root,
        101,
        "source-missing",
        &key('8'),
        "missing-source.mp4",
        8192,
    );
    save_job_source(
        &mut app,
        &fixture,
        "source-missing",
        "101",
        "failed",
        "missing-source.mp4",
    );
    let bytes = directory_bytes(&only_copy);
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_bytes"], 0, "{status}");
    assert_eq!(status["retained_bytes"], bytes, "{status}");
    assert_eq!(status["retained_entries"], 1, "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], 0, "{clear}");
    assert_eq!(clear["removed_entries"], 0, "{clear}");
    assert_eq!(directory_bytes(&only_copy), bytes);
    assert!(!fixture.path("missing-source.mp4").exists());
    app.stop();
}

const COMMAND: &str = "media_split_temp_fixture";

#[test]
fn split_temp_preserves_payloads_referenced_by_other_tasks_and_other_accounts() {
    let fixture = Fixture::new();
    fixture.write(
        "original.mp4",
        b"synthetic original source outside the splitter directories",
    );
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let mut preserved = Vec::new();
    for (index, (field, owner)) in [
        ("path", "101"),
        ("path", "202"),
        ("tempZipPath", "101"),
        ("tempZipPath", "202"),
        ("savePath", "101"),
        ("savePath", "202"),
    ]
    .iter()
    .enumerate()
    {
        let creator = format!("creator-{index}");
        let key_hex = format!("{index:032x}{index:032x}");
        let cache = manifest_directory(
            &fixture,
            &root,
            101,
            &creator,
            &key_hex,
            "original.mp4",
            5120 + index,
        );
        save_job(&mut app, &fixture, &creator, "101", "failed");
        let payload = cache.join("tdsplit_001_of_002.mp4");
        let source_bytes = std::fs::read(&payload).unwrap();
        let mut consumer = retry_upload_fixture(&format!("consumer-{index}"), owner, "paused");
        consumer["path"] = json!(fixture.path("original.mp4"));
        consumer["tempZipPath"] = Value::Null;
        consumer["savePath"] = Value::Null;
        consumer["protectionMode"] = json!("standard");
        // A lexical alias exercises canonical containment, rather than an exact
        // string comparison against the splitter's private payload path.
        consumer[*field] = json!(cache.join(".").join("tdsplit_001_of_002.mp4"));
        if *field == "savePath" {
            consumer["kind"] = json!("download");
            consumer["direction"] = json!("download");
        }
        app.ok(json!({"command":"save_transfer","job":consumer}));
        preserved.push((
            cache.clone(),
            directory_bytes(&cache),
            payload,
            source_bytes,
        ));
    }
    let before_jobs = app.ok(json!({"command":"transfers"}));
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_bytes"], 0, "{status}");
    assert_eq!(status["retained_entries"], preserved.len(), "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], 0, "{clear}");
    assert_eq!(clear["removed_entries"], 0, "{clear}");
    for (cache, bytes, payload, source_bytes) in &preserved {
        assert_eq!(directory_bytes(cache), *bytes);
        assert_eq!(std::fs::read(payload).unwrap(), *source_bytes);
    }
    assert_eq!(app.ok(json!({"command":"transfers"})), before_jobs);
    assert_eq!(
        fixture.read("original.mp4"),
        b"synthetic original source outside the splitter directories"
    );
    app.stop();
}

fn staging(fixture: &Fixture, app: &mut Backend) -> PathBuf {
    let status = app.ok(request("status", "101"));
    let root = PathBuf::from(status["directory"].as_str().unwrap());
    assert_eq!(
        root.parent().unwrap().canonicalize().unwrap(),
        fixture.0.canonicalize().unwrap()
    );
    root
}

fn request(operation: &str, owner: &str) -> Value {
    json!({"command":COMMAND,"operation":operation,"ownerId":owner})
}

fn key(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn manifest_directory(
    fixture: &Fixture,
    root: &Path,
    owner: i64,
    transfer: &str,
    key_hex: &str,
    source: &str,
    bytes: usize,
) -> PathBuf {
    let path = root.join(format!("media-split-cache-{}", &key_hex[..32]));
    std::fs::create_dir(&path).unwrap();
    let manifest = json!({
        "version":1,"owner_id":owner,"app_root":fixture.0,
        "transfer_id":transfer,"key_hex":key_hex,"source":fixture.path(source),
    });
    std::fs::write(
        path.join(".media-split-owner.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(path.join("tdsplit_001_of_002.mp4"), vec![0x31; bytes]).unwrap();
    path
}

fn directory_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.file_type().is_file() {
                metadata.len()
            } else if metadata.file_type().is_dir() {
                directory_bytes(&path)
            } else {
                0
            }
        })
        .sum()
}

fn save_job(app: &mut Backend, fixture: &Fixture, id: &str, owner: &str, status: &str) {
    save_job_source(app, fixture, id, owner, status, "original.mp4");
}

fn save_job_source(
    app: &mut Backend,
    fixture: &Fixture,
    id: &str,
    owner: &str,
    status: &str,
    source: &str,
) {
    let mut job = retry_upload_fixture(id, owner, status);
    job["path"] = json!(fixture.path(source));
    job["protectionMode"] = json!("standard");
    job["tempZipPath"] = Value::Null;
    job["folderId"] = json!(9);
    job["retryAt"] = Value::Null;
    app.ok(json!({"command":"save_transfer","job":job}));
}

#[test]
fn split_temp_manual_cleanup_reports_actual_bytes_and_only_removes_owned_disposable_directories() {
    let fixture = Fixture::new();
    fixture.write(
        "original.mp4",
        b"synthetic original video; preserve these exact bytes",
    );
    let original = fixture.read("original.mp4");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let safe = manifest_directory(
        &fixture,
        &root,
        101,
        "failed-one",
        &key('a'),
        "original.mp4",
        8192,
    );
    save_job(&mut app, &fixture, "failed-one", "101", "failed");
    let safe_bytes = directory_bytes(&safe);
    let unknown = root.join("media-split-cache-99999999999999999999999999999999");
    let archive = root.join("archive-preview-private");
    let url = root.join("tg_drive_url.tmp");
    let outside = fixture.path("media-split-cache-outside");
    for path in [&unknown, &archive, &outside] {
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join("preserve.bin"), b"outside cleanup ownership").unwrap();
    }
    std::fs::write(&url, b"unrelated URL upload staging").unwrap();
    let before_jobs = app.ok(json!({"command":"transfers"}));
    let status = app.ok(request("status", "101"));
    assert_eq!(status["directory"], root.to_string_lossy().as_ref());
    assert_eq!(status["reclaimable_bytes"], safe_bytes, "{status}");
    assert_eq!(status["reclaimable_entries"], 1, "{status}");
    assert!(status["errors"].is_array(), "{status}");
    assert!(safe.is_dir(), "Scanning must not unlink anything");
    let cleared = app.ok(request("clear", "101"));
    assert_eq!(cleared["freed_bytes"], safe_bytes, "{cleared}");
    assert_eq!(cleared["removed_entries"], 1, "{cleared}");
    assert_eq!(cleared["failed_entries"], 0, "{cleared}");
    assert!(!safe.exists());
    for path in [&unknown, &archive, &outside] {
        assert_eq!(
            std::fs::read(path.join("preserve.bin")).unwrap(),
            b"outside cleanup ownership"
        );
    }
    assert_eq!(std::fs::read(url).unwrap(), b"unrelated URL upload staging");
    assert_eq!(fixture.read("original.mp4"), original);
    assert_eq!(app.ok(json!({"command":"transfers"})), before_jobs);
    let again = app.ok(request("clear", "101"));
    assert_eq!(again["freed_bytes"], 0, "{again}");
    assert_eq!(again["removed_entries"], 0, "{again}");
    app.stop();
}

#[test]
fn split_temp_preserves_every_resumable_queue_state_and_live_splitter_lease() {
    let fixture = Fixture::new();
    fixture.write("original.mp4", b"synthetic resumable source");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let states = [
        "pending",
        "paused",
        "uploading",
        "cooldown",
        "waiting_for_network",
        "waiting_for_unlock",
    ];
    let mut kept = Vec::new();
    for (index, state) in states.iter().enumerate() {
        let id = format!("keep-{state}");
        let key_hex = format!("{index:032x}{index:032x}");
        let path = manifest_directory(
            &fixture,
            &root,
            101,
            &id,
            &key_hex,
            "original.mp4",
            1024 + index,
        );
        save_job(&mut app, &fixture, &id, "101", state);
        kept.push((path.clone(), directory_bytes(&path)));
    }
    let busy_key = key('b');
    let busy = manifest_directory(
        &fixture,
        &root,
        101,
        "busy-splitter",
        &busy_key,
        "original.mp4",
        4096,
    );
    let busy_bytes = directory_bytes(&busy);
    save_job(&mut app, &fixture, "busy-splitter", "101", "failed");
    app.ok(json!({"command":COMMAND,"operation":"claim","ownerId":"101","keyHex":busy_key}));
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_bytes"], 0, "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], 0, "{clear}");
    assert_eq!(clear["removed_entries"], 0, "{clear}");
    for (path, bytes) in &kept {
        assert_eq!(directory_bytes(path), *bytes);
    }
    assert!(busy.is_dir());
    app.ok(json!({"command":COMMAND,"operation":"release","ownerId":"101","keyHex":busy_key}));
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], busy_bytes, "{clear}");
    assert_eq!(clear["removed_entries"], 1, "{clear}");
    assert!(!busy.exists());
    for (path, bytes) in &kept {
        assert_eq!(directory_bytes(path), *bytes);
    }
    app.stop();
}

#[test]
fn split_temp_preserves_recovery_receipts_missing_sources_and_account_isolation_across_restart() {
    let fixture = Fixture::new();
    fixture.write("original.mp4", b"synthetic original source");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let mut retained = Vec::new();
    let mut receipts = Vec::new();
    for (byte, id, source, uncertain) in [
        ('c', "partial", "original.mp4", false),
        ('d', "uncertain", "missing-original.mp4", true),
    ] {
        let key_hex = key(byte);
        let path = manifest_directory(&fixture, &root, 101, id, &key_hex, source, 3072);
        save_job_source(&mut app, &fixture, id, "101", "failed", source);
        let receipt = json!({
            "source":{"bytes":6144,"modified_ns":1},"source_digest":"f".repeat(64),
            "part_names":["tdsplit_001_of_002.mp4","tdsplit_002_of_002.mp4"],
            "part_sizes":[3072,3072],
            "uploaded_docs":if uncertain { json!([{"id":501,"size":3072,"access_hash":7,"file_reference":[]},{"id":502,"size":3072,"access_hash":8,"file_reference":[]}]) } else { json!([{"id":501,"size":3072,"access_hash":7,"file_reference":[]},null]) },
            "batch_message_ids":[null],
            "uncertain_batch":if uncertain { json!(0) } else { Value::Null },
        });
        app.ok(json!({"command":COMMAND,"operation":"receipt","ownerId":"101","keyHex":key_hex,"value":receipt}));
        receipts.push((key_hex, receipt));
        retained.push((path.clone(), directory_bytes(&path)));
    }
    let foreign = manifest_directory(
        &fixture,
        &root,
        202,
        "foreign",
        &key('e'),
        "original.mp4",
        5120,
    );
    save_job(&mut app, &fixture, "foreign", "202", "failed");
    let foreign_bytes = directory_bytes(&foreign);
    app.stop();
    let mut app = Backend::start(&fixture.0);
    let root_after = staging(&fixture, &mut app);
    assert_eq!(root_after, root);
    let before_jobs = app.ok(json!({"command":"transfers"}));
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_bytes"], 0, "{status}");
    assert_eq!(status["retained_entries"], 2, "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], 0, "{clear}");
    for (path, bytes) in &retained {
        assert_eq!(directory_bytes(path), *bytes);
    }
    assert_eq!(directory_bytes(&foreign), foreign_bytes);
    assert_eq!(app.ok(json!({"command":"transfers"})), before_jobs);
    for (key_hex, receipt) in &receipts {
        assert_eq!(
            app.ok(
                json!({"command":COMMAND,"operation":"receipt","ownerId":"101","keyHex":key_hex})
            ),
            *receipt
        );
    }
    app.ok(json!({"command":"seed_account","owner":202}));
    assert!(app
        .failure(request("clear", "101"))
        .contains("ACCOUNT_CHANGED"));
    let clear = app.ok(request("clear", "202"));
    assert_eq!(clear["freed_bytes"], foreign_bytes, "{clear}");
    assert_eq!(clear["removed_entries"], 1, "{clear}");
    assert!(!foreign.exists());
    for (path, bytes) in &retained {
        assert_eq!(directory_bytes(path), *bytes);
    }
    app.stop();
}

#[test]
fn split_temp_rejects_manifest_scope_traversal_and_never_follows_owned_directory_links() {
    let fixture = Fixture::new();
    fixture.write("original.mp4", b"synthetic original source");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let corrupt_key = key('f');
    let corrupt = manifest_directory(
        &fixture,
        &root,
        101,
        "wrong-root",
        &corrupt_key,
        "original.mp4",
        4096,
    );
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(corrupt.join(".media-split-owner.json")).unwrap())
            .unwrap();
    manifest["app_root"] = json!(fixture.path("other-installation"));
    std::fs::write(
        corrupt.join(".media-split-owner.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let wrong_name_key = "1".repeat(64);
    let mismatched = manifest_directory(
        &fixture,
        &root,
        101,
        "wrong-name",
        &wrong_name_key,
        "original.mp4",
        6144,
    );
    let wrong_name = root.join("media-split-cache-22222222222222222222222222222222");
    std::fs::rename(&mismatched, &wrong_name).unwrap();
    let outside = fixture.path("outside-video-payload");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(
        outside.join("keep.mp4"),
        b"never follow or unlink external data",
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            &outside,
            root.join("media-split-cache-33333333333333333333333333333333"),
        )
        .unwrap();
    }
    #[cfg(windows)]
    {
        // Junction creation needs no symbolic-link privilege and is a real
        // filesystem boundary; the target is inside this private test fixture.
        let junction = root.join("media-split-cache-33333333333333333333333333333333");
        let output = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let corrupt_bytes = directory_bytes(&corrupt);
    let mismatch_bytes = directory_bytes(&wrong_name);
    let status = app.ok(request("status", "101"));
    assert_eq!(status["reclaimable_bytes"], 0, "{status}");
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["freed_bytes"], 0, "{clear}");
    assert_eq!(directory_bytes(&corrupt), corrupt_bytes);
    assert_eq!(directory_bytes(&wrong_name), mismatch_bytes);
    assert_eq!(
        std::fs::read(outside.join("keep.mp4")).unwrap(),
        b"never follow or unlink external data"
    );
    app.stop();
}

#[cfg(windows)]
#[test]
fn split_temp_failed_unlink_reports_no_freed_bytes_and_retries_after_the_real_file_handle_closes() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let fixture = Fixture::new();
    fixture.write("original.mp4", b"synthetic original source");
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let root = staging(&fixture, &mut app);
    let locked = manifest_directory(
        &fixture,
        &root,
        101,
        "locked",
        &key('7'),
        "original.mp4",
        2048,
    );
    save_job(&mut app, &fixture, "locked", "101", "failed");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(locked.join("tdsplit_001_of_002.mp4"))
        .unwrap();
    let before = directory_bytes(&locked);
    let clear = app.ok(request("clear", "101"));
    assert_eq!(clear["removed_entries"], 0, "{clear}");
    assert_eq!(clear["failed_entries"], 1, "{clear}");
    assert_eq!(
        clear["freed_bytes"],
        before - directory_bytes(&locked),
        "{clear}"
    );
    assert_eq!(
        std::fs::metadata(locked.join("tdsplit_001_of_002.mp4"))
            .unwrap()
            .len(),
        2048
    );
    assert!(!clear["errors"].as_array().unwrap().is_empty(), "{clear}");
    drop(held);
    let retry = app.ok(request("clear", "101"));
    assert_eq!(retry["removed_entries"], 1, "{retry}");
    assert_eq!(retry["failed_entries"], 0, "{retry}");
    assert!(!locked.exists());
    app.stop();
}
