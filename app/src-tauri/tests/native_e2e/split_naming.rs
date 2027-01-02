//! Split naming through real FFmpeg, the production upload, durable storage and Telegram boundary.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Command};

fn source(fixture: &Fixture, name: &str, seconds: usize) -> (PathBuf, u64) {
    let ffmpeg = std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let path = fixture.path(name);
    assert!(Command::new(&ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=12",
            "-t"
        ])
        .arg(seconds.to_string())
        .args([
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-g",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart"
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let size = path.metadata().unwrap().len();
    (ffmpeg, size)
}
fn start_upload(fixture: &Fixture, name: &str, normalize: bool, seconds: usize) -> Backend {
    let (ffmpeg, size) = source(fixture, name, seconds);
    let scratch = fixture.path("split-staging");
    std::fs::create_dir(&scratch).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .env("TMPDIR", &scratch)
        .env("TELEGRAM_DRIVE_TEST_FFMPEG", ffmpeg);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":(size*3/5).max(4096),"normalizeNames":normalize}));
    app
}
fn first_row(report: &Value) -> &Value {
    &report["rows"].as_array().unwrap()[0]
}
fn change_record(fixture: &Fixture, kind: &str, change: impl FnOnce(&mut Value)) {
    // Edit the previous child's real storage to exercise migration/corruption
    // handling after restart, rather than calling an isolated Rust helper.
    let database = sqlite::open(fixture.path("workspace/101/workspace.db")).unwrap();
    let (id, mut value) = {
        let mut statement = database
            .prepare("SELECT id,value FROM workspace_records WHERE kind=?")
            .unwrap();
        statement.bind((1, kind)).unwrap();
        assert_eq!(statement.next().unwrap(), sqlite::State::Row);
        let id = statement.read::<String, _>(0).unwrap();
        let value = serde_json::from_str(&statement.read::<String, _>(1).unwrap()).unwrap();
        assert_eq!(statement.next().unwrap(), sqlite::State::Done);
        (id, value)
    };
    change(&mut value);
    let mut statement = database
        .prepare("UPDATE workspace_records SET value=? WHERE kind=? AND id=?")
        .unwrap();
    statement
        .bind((1, serde_json::to_string(&value).unwrap().as_str()))
        .unwrap();
    statement.bind((2, kind)).unwrap();
    statement.bind((3, id.as_str())).unwrap();
    assert_eq!(statement.next().unwrap(), sqlite::State::Done);
}

#[test]
fn split_naming_new_upload_uses_short_ascii_parts_and_a_separate_full_filename_caption() {
    let fixture = Fixture::new();
    let name = format!(
        "{}{}.x264.CHS.mp4",
        "复联试播".repeat(12),
        ".1080p.NEW.SOURCE"
    );
    let mut app = start_upload(&fixture, &name, false, 6);
    app.ok(json!({"command":"split_upload","source":name}));
    let report = app.ok(json!({"command":"split_remote_report"}));
    let rows = report["rows"].as_array().unwrap();
    assert!(rows.len() >= 2);
    for (index, row) in rows.iter().enumerate() {
        let part = row["name"].as_str().unwrap();
        assert!(
            part.is_ascii()
                && part.len() < 64
                && part.starts_with("tdsplit_")
                && part.ends_with(&format!("_{:03}_of_{:03}.mp4", index + 1, rows.len())),
            "{report}"
        );
    }
    let caption = first_row(&report)["caption"].as_str().unwrap();
    assert_eq!(caption.lines().next(), Some(name.as_str()), "{report}");
    assert!(
        caption
            .lines()
            .nth(1)
            .is_some_and(|line| line.starts_with("#tdsplit_")),
        "{report}"
    );
    assert!(rows.iter().skip(1).all(|row| row["caption"] == ""));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"][0]["name"], name);
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1);
    assert_eq!(listing["files"][0]["name"], name);
    app.stop();
}

#[test]
fn split_naming_disabled_caption_keeps_the_original_in_the_durable_logical_file() {
    let fixture = Fixture::new();
    let name = "Original.filename.Mic.Audio.x264.CHS.mp4";
    let mut app = start_upload(&fixture, name, true, 6);
    app.ok(json!({"command":"split_upload","source":name,"filenameCaption":false}));
    let report = app.ok(json!({"command":"split_remote_report"}));
    let caption = first_row(&report)["caption"].as_str().unwrap();
    assert!(caption.starts_with("#tdsplit_") && caption.lines().count() == 1);
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], name);
    app.stop();
}

#[test]
fn split_naming_normalized_remote_names_preserve_mapping_but_changed_document_identity_is_rejected()
{
    let fixture = Fixture::new();
    let name = "Original.movie.with.long.details.x264.CHS.mp4";
    let mut app = start_upload(&fixture, name, true, 6);
    app.ok(json!({"command":"split_upload","source":name}));
    let remote = app.ok(json!({"command":"split_remote_report"}));
    assert!(remote["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["name"]
            .as_str()
            .unwrap()
            .starts_with("normalized_video_")));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], name);
    let id = first_row(&remote)["id"].as_i64().unwrap();
    let document = first_row(&remote)["document"].as_i64().unwrap();
    app.ok(json!({"command":"split_remote_change_metadata","id":id,"document":document+100000}));
    let rejected = app.ok(json!({"command":"split_remote_list"}));
    assert!(
        rejected["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["split_media"].is_null()),
        "{rejected}"
    );
    app.stop();
}

#[test]
fn split_naming_display_strips_only_complete_internal_markers_and_does_not_guess_unrelated_parts() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":2,"grouped":123,"names":["first.mp4","other.mp4"],"captions":["Movie #family.mp4 #tdsplit_abcdef01","Other #tdsplit_abcdef01oops.mp4"]}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    let files = listing["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{listing}");
    assert!(
        files.iter().any(|file| file["name"] == "Movie #family.mp4"),
        "{listing}"
    );
    assert!(
        files
            .iter()
            .any(|file| file["name"] == "Other #tdsplit_abcdef01oops.mp4"),
        "{listing}"
    );
    assert!(files.iter().all(|file| file["split_media"].is_null()));
    app.stop();
}

#[test]
fn split_naming_new_upload_and_legacy_formats_accept_a_last_part_caption() {
    for prefix in ["tdsplit_abcdef01", "Legacy movie"] {
        let fixture = Fixture::new();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"seed_account","owner":101}));
        let names: Vec<_> = (1..=3)
            .map(|index| format!("{prefix}_{index:03}_of_003.mp4"))
            .collect();
        app.ok(json!({"command":"split_remote_start","parts":3,"grouped":123,"names":names,"captions":["","","Original full.name.x264.CHS.mp4\n#tdsplit_abcdef01"]}));
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
        assert_eq!(
            listing["files"][0]["name"],
            "Original full.name.x264.CHS.mp4"
        );
        assert_eq!(
            listing["files"][0]["split_media"]["caption_message_id"],
            197
        );
        app.stop();
    }
}

#[test]
fn split_naming_caption_budget_and_cross_album_markers_survive_the_existing_publication_boundary() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let original = format!("{}.mp4", "电影🌟".repeat(270));
    let names: Vec<_> = (1..=11)
        .map(|index| format!("{original} - {index:03} of 011.mp4"))
        .collect();
    app.ok(json!({"command":"split_remote_start","parts":11,"names":names}));
    app.ok(json!({"command":"split_remote_merge","owner":"101","remove":false}));
    let remote = app.ok(json!({"command":"split_remote_report"}));
    let captions: Vec<_> = remote["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"].as_i64().unwrap() >= 1000)
        .map(|row| row["caption"].as_str().unwrap())
        .filter(|caption| !caption.is_empty())
        .collect();
    assert_eq!(captions.len(), 2, "{remote}");
    for caption in captions {
        assert!(
            caption.encode_utf16().count() <= 1024,
            "caption exceeded budget"
        );
        assert!(
            caption.lines().any(|line| line.starts_with("#tdsplit_")),
            "{remote}"
        );
        assert!(!caption.lines().next().unwrap().contains("#tdsplit_"));
    }
    app.stop();
}

#[test]
fn split_naming_rename_keeps_one_internal_marker_on_its_own_line_and_user_description() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":2,"names":["first.mp4","other.mp4"],"captions":["Old.mp4 #tdsplit_abcdef01\nDescription #family",""]}));
    app.ok(json!({"command":"split_remote_rename","id":199,"name":"Renamed.full.name.mp4"}));
    let remote = app.ok(json!({"command":"split_remote_report"}));
    let row = remote["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == 199)
        .unwrap();
    let caption = row["caption"].as_str().unwrap();
    assert_eq!(caption.lines().next(), Some("Renamed.full.name.mp4"));
    assert_eq!(caption.matches("#tdsplit_abcdef01").count(), 1);
    assert!(caption.lines().any(|line| line == "#tdsplit_abcdef01"));
    assert!(caption.contains("Description #family"));
    app.stop();
}

#[test]
fn split_naming_internal_marker_cleanup_keeps_an_earlier_malformed_token_intact() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(
        json!({"command":"split_remote_start","parts":2,"names":["first.mp4","other.mp4"],
        "captions":["Movie #family.mp4 #tdsplit_abcdef01oops #tdsplit_abcdef01","Other.mp4"]}),
    );
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert!(
        listing["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["name"] == "Movie #family.mp4 #tdsplit_abcdef01oops"),
        "{listing}"
    );
    app.stop();
}

#[test]
fn split_naming_remote_only_short_parts_preserve_a_filename_starting_with_a_hash() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(
        json!({"command":"split_remote_start","parts":2,"grouped":123,
        "names":["tdsplit_abcdef01_001_of_002.mp4","tdsplit_abcdef01_002_of_002.mp4"],
        "captions":["#原文件名_1080p.CHS.mp4\n#tdsplit_abcdef01",""]}),
    );
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(
        listing["files"][0]["name"], "#原文件名_1080p.CHS.mp4",
        "{listing}"
    );
    app.stop();
}

#[test]
fn split_naming_uploaded_caption_rename_survives_remote_refresh_and_restart() {
    let fixture = Fixture::new();
    let original = "Original.name.x264.CHS.mp4";
    let mut app = start_upload(&fixture, original, true, 6);
    app.ok(json!({"command":"split_upload","source":original}));
    let remote = app.ok(json!({"command":"split_remote_report"}));
    let first = first_row(&remote);
    let marker = first["caption"].as_str().unwrap().lines().nth(1).unwrap();
    app.ok(json!({"command":"tag_values_inventory_change","owner":"101",
        "edits":[{"id":first["id"],"caption":format!("Externally.renamed.mp4\n{marker}\nDescription #family")}]}));
    for _ in 0..2 {
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(
            listing["files"][0]["name"], "Externally.renamed.mp4",
            "{listing}"
        );
        assert_eq!(
            listing["files"][0]["split_media"]["parts"]
                .as_array()
                .unwrap()
                .len(),
            remote["rows"].as_array().unwrap().len()
        );
    }
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(
        listing["files"][0]["name"], "Externally.renamed.mp4",
        "{listing}"
    );
    app.stop();
}

#[test]
fn split_naming_invalid_mapping_stays_hidden_after_complete_scans_and_restart() {
    for defect in [
        "document",
        "size",
        "grouped",
        "missing",
        "empty",
        "missing_part",
        "ordinal",
    ] {
        let fixture = Fixture::new();
        let original = "Original.name.x264.CHS.mp4";
        let mut app = start_upload(&fixture, original, false, 6);
        app.ok(json!({"command":"split_upload","source":original}));
        let remote = app.ok(json!({"command":"split_remote_report"}));
        let first = first_row(&remote);
        app.ok(
            json!({"command":"tag_values_inventory_change","owner":"101",
            "add":[{"id":700,"name":"Unrelated.mp4","caption":"Unrelated.mp4"}]}),
        );
        if defect == "missing" {
            app.ok(json!({"command":"split_remote_external_delete","ids":[first["id"]]}));
        } else if ["document", "size", "grouped"].contains(&defect) {
            let value = first[defect].as_i64().unwrap() + 100_000;
            let mut change = json!({"command":"split_remote_change_metadata","id":first["id"]});
            change[defect] = json!(value);
            app.ok(change);
        } else {
            app.stop();
            change_record(&fixture, "media-split-identity-v1", |record| match defect {
                "empty" => record["parts"] = json!([]),
                "missing_part" => {
                    record["parts"].as_array_mut().unwrap().pop();
                }
                "ordinal" => record["parts"][1]["part_index"] = json!(1),
                _ => unreachable!(),
            });
            app = Backend::start(&fixture.0);
            app.ok(json!({"command":"split_remote_start"}));
        }
        for _ in 0..2 {
            let listing = app.ok(json!({"command":"split_remote_list"}));
            assert_eq!(
                listing["files"].as_array().unwrap().len(),
                1,
                "{defect}: {listing}"
            );
            assert_eq!(
                listing["files"][0]["name"], "Unrelated.mp4",
                "{defect}: {listing}"
            );
        }
        app.stop();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(
            listing["files"].as_array().unwrap().len(),
            1,
            "{defect}: {listing}"
        );
        assert_eq!(
            listing["files"][0]["name"], "Unrelated.mp4",
            "{defect}: {listing}"
        );
        app.stop();
    }
}

#[test]
fn split_naming_upload_recovers_lost_publication_without_reupload_and_reads_old_document_receipts()
{
    for omit_filename in [false, true] {
        let fixture = Fixture::new();
        let original = "Original.name.x264.CHS.mp4";
        let mut app = start_upload(&fixture, original, true, 6);
        app.ok(json!({"command":"split_remote_start","fault":"reply_lost"}));
        assert!(app
            .failure(json!({"command":"split_upload","source":original}))
            .contains("reply lost"));
        let before = app.ok(json!({"command":"split_remote_report"}));
        app.stop();
        if omit_filename {
            change_record(&fixture, "media-split-v2", |receipt| {
                for document in receipt["uploaded_docs"].as_array_mut().unwrap() {
                    document.as_object_mut().unwrap().remove("filename");
                }
                let total = receipt["part_names"].as_array().unwrap().len();
                receipt["part_names"] = json!((1..=total)
                    .map(|index| format!("Original.name.x264.CHS - {index:03} of {total:03}.mp4"))
                    .collect::<Vec<_>>());
            });
        }
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        app.ok(json!({"command":"split_upload","source":original}));
        let after = app.ok(json!({"command":"split_remote_report"}));
        assert_eq!(after["sentBytes"], before["sentBytes"], "{after}");
        assert_eq!(after["ids"], before["ids"], "{after}");
        assert_eq!(
            after["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["type"] == "send_group")
                .count(),
            1,
            "{after}"
        );
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(listing["files"][0]["name"], original, "{listing}");
        app.stop();
    }
}

#[test]
fn split_naming_duplicate_persisted_publication_identity_is_rejected_before_success() {
    let fixture = Fixture::new();
    let original = "Original.name.x264.CHS.mp4";
    let mut app = start_upload(&fixture, original, false, 6);
    app.ok(json!({"command":"split_remote_start","fault":"reply_lost"}));
    assert!(app
        .failure(json!({"command":"split_upload","source":original}))
        .contains("reply lost"));
    let before = app.ok(json!({"command":"split_remote_report"}));
    let first_id = first_row(&before)["id"].as_i64().unwrap();
    app.stop();
    change_record(&fixture, "media-split-v2", |receipt| {
        let count = receipt["uploaded_docs"].as_array().unwrap().len();
        let first_document = receipt["uploaded_docs"][0].clone();
        let size = receipt["part_sizes"][0].clone();
        receipt["uploaded_docs"] = Value::Array(vec![first_document; count]);
        receipt["part_sizes"] = Value::Array(vec![size; count]);
        receipt["batch_message_ids"] = json!([vec![first_id; count]]);
        receipt["uncertain_batch"] = Value::Null;
    });
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    assert!(app
        .failure(json!({"command":"split_upload","source":original}))
        .contains("MEDIA_SPLIT_RECEIPT_INVALID"));
    let after = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(after["sentBytes"], before["sentBytes"]);
    assert_eq!(after["ids"], before["ids"]);
    app.stop();
}

#[test]
fn split_naming_real_upload_crosses_ten_parts_and_a_fresh_remote_only_instance_recognizes_it() {
    let fixture = Fixture::new();
    let original = "Original.name.x264.CHS.mp4";
    let (ffmpeg, size) = source(&fixture, original, 30);
    let scratch = fixture.path("split-staging");
    std::fs::create_dir(&scratch).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .env("TMPDIR", &scratch)
        .env("TELEGRAM_DRIVE_TEST_FFMPEG", ffmpeg);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":(size/12).max(4096)}));
    app.ok(json!({"command":"split_upload","source":original}));
    let report = app.ok(json!({"command":"split_remote_report"}));
    let rows = report["rows"].as_array().unwrap();
    assert!(rows.len() > 10, "{report}");
    let groups: std::collections::BTreeSet<_> = rows
        .iter()
        .map(|row| row["grouped"].as_i64().unwrap())
        .collect();
    assert!(groups.len() > 1, "{report}");
    for group in &groups {
        let members: Vec<_> = rows.iter().filter(|row| row["grouped"] == *group).collect();
        assert!((2..=10).contains(&members.len()), "{report}");
        let caption = members[0]["caption"].as_str().unwrap();
        if members[0]["id"] == rows[0]["id"] {
            assert_eq!(caption.lines().next(), Some(original));
        } else {
            assert!(
                caption.starts_with("#tdsplit_") && caption.lines().count() == 1,
                "{report}"
            );
        }
        assert!(
            members.iter().skip(1).all(|row| row["caption"] == ""),
            "{report}"
        );
    }
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], original);
    assert_eq!(
        listing["files"][0]["split_media"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        rows.len()
    );
    app.stop();
    // A second synthetic installation owns no local split receipt or aliases.
    let mirrored = Fixture::new();
    std::fs::copy(
        fixture.path("split-remote.json"),
        mirrored.path("split-remote.json"),
    )
    .unwrap();
    let mut app = Backend::start(&mirrored.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start"}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], original);
    assert_eq!(
        listing["files"][0]["split_media"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        rows.len()
    );
    app.stop();
}

fn upload_entry(source: &str) -> Value {
    json!({"command":"split_upload","productionEntry":true,"source":source})
}
fn group_sends(report: &Value) -> usize {
    report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "send_group")
        .count()
}
fn lost_entry_reply(fixture: &Fixture, source: &str, normalize: bool) -> (Backend, Value) {
    let mut app = start_upload(fixture, source, normalize, 6);
    app.ok(json!({"command":"split_remote_start","fault":"reply_lost"}));
    assert!(app.failure(upload_entry(source)).contains("reply lost"));
    let before = app.ok(json!({"command":"split_remote_report"}));
    assert!(before["rows"].as_array().unwrap().len() >= 2, "{before}");
    assert_eq!(group_sends(&before), 1, "{before}");
    (app, before)
}
fn assert_remote_unchanged(app: &mut Backend, before: &Value) {
    let after = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(after["sentBytes"], before["sentBytes"], "{after}");
    assert_eq!(after["ids"], before["ids"], "{after}");
    assert_eq!(group_sends(&after), group_sends(before), "{after}");
}

#[test]
fn split_upload_recovery_rejects_damaged_receipt_shapes_without_uploading_or_publishing() {
    for defect in [
        "empty_batches",
        "extra_batches",
        "wrong_batch_length",
        "invalid_uncertain",
        "short_names",
        "extra_name",
        "short_sizes",
        "short_documents",
        "zero_size",
        "unsafe_name",
        "too_many_parts",
    ] {
        let fixture = Fixture::new();
        let original = "Original.upload.recovery.mp4";
        let (app, before) = lost_entry_reply(&fixture, original, true);
        app.stop();
        change_record(&fixture, "media-split-v2", |receipt| match defect {
            "empty_batches" => receipt["batch_message_ids"] = json!([]),
            "extra_batches" => receipt["batch_message_ids"]
                .as_array_mut()
                .unwrap()
                .push(Value::Null),
            "wrong_batch_length" => {
                receipt["batch_message_ids"] = json!([[before["ids"][0]]]);
                receipt["uncertain_batch"] = Value::Null;
            }
            "invalid_uncertain" => receipt["uncertain_batch"] = json!(99),
            "short_names" => {
                receipt["part_names"].as_array_mut().unwrap().pop();
            }
            "extra_name" => receipt["part_names"]
                .as_array_mut()
                .unwrap()
                .push(json!("extra.mp4")),
            "short_sizes" => {
                receipt["part_sizes"].as_array_mut().unwrap().pop();
            }
            "short_documents" => {
                receipt["uploaded_docs"].as_array_mut().unwrap().pop();
            }
            "zero_size" => {
                receipt["part_sizes"][0] = json!(0);
                receipt["uploaded_docs"][0]["size"] = json!(0);
            }
            "unsafe_name" => receipt["part_names"][0] = json!("../outside.mp4"),
            "too_many_parts" => {
                for field in ["part_names", "part_sizes", "uploaded_docs"] {
                    let first = receipt[field][0].clone();
                    receipt[field].as_array_mut().unwrap().resize(129, first);
                }
            }
            _ => unreachable!(),
        });
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        let error = app.failure(upload_entry(original));
        assert!(
            error.contains("MEDIA_SPLIT_RECEIPT_INVALID"),
            "{defect}: {error}"
        );
        assert_remote_unchanged(&mut app, &before);
        app.stop();
    }
}

#[test]
fn split_upload_recovery_confirms_a_lost_reply_after_the_original_is_deleted_or_moved() {
    for state in ["deleted", "moved_legacy_receipt", "confirmed"] {
        let fixture = Fixture::new();
        let original = "Original.upload.recovery.mp4";
        let (app, before) = lost_entry_reply(&fixture, original, true);
        app.stop();
        if state == "moved_legacy_receipt" {
            change_record(&fixture, "media-split-v2", |receipt| {
                for document in receipt["uploaded_docs"].as_array_mut().unwrap() {
                    document.as_object_mut().unwrap().remove("filename");
                }
                let count = receipt["part_names"].as_array().unwrap().len();
                receipt["part_names"] = json!((1..=count)
                    .map(|index| format!("Original.upload.recovery - {index:03} of {count:03}.mp4"))
                    .collect::<Vec<_>>());
            });
            std::fs::rename(fixture.path(original), fixture.path("Moved.original.mp4")).unwrap();
        } else {
            if state == "confirmed" {
                change_record(&fixture, "media-split-v2", |receipt| {
                    receipt["uncertain_batch"] = Value::Null;
                    receipt["batch_message_ids"] = json!([before["ids"]]);
                });
            }
            std::fs::remove_file(fixture.path(original)).unwrap();
        }
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        assert_eq!(
            app.ok(upload_entry(original)),
            before["ids"][0].as_i64().unwrap().to_string()
        );
        assert_remote_unchanged(&mut app, &before);
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
        assert_eq!(listing["files"][0]["name"], original, "{listing}");
        app.stop();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(listing["files"][0]["name"], original, "{listing}");
        assert_remote_unchanged(&mut app, &before);
        app.stop();
    }
}

#[test]
fn split_upload_recovery_does_not_adopt_missing_sources_from_another_scope_or_policy() {
    let fixture = Fixture::new();
    let original = "Original.upload.recovery.mp4";
    let (app, before) = lost_entry_reply(&fixture, original, false);
    app.stop();
    std::fs::remove_file(fixture.path(original)).unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    for (field, value) in [
        ("transfer", json!("different-transfer")),
        ("transfer", json!("")),
        ("folder", json!(10)),
        ("videoMode", json!("media")),
        ("protection", json!("vault")),
        ("syncPath", json!("videos/original.mp4")),
        ("source", json!("Another.original.mp4")),
        ("owner", json!("202")),
    ] {
        let mut request = upload_entry(original);
        request[field] = value;
        app.failure(request);
        assert_remote_unchanged(&mut app, &before);
    }
    // Correct scope remains recoverable after all of the refused requests.
    app.ok(upload_entry(original));
    assert_remote_unchanged(&mut app, &before);
    let saved_remote = fixture.read("split-remote.json");
    // Windows keeps the live SDK session open. Replace the synthetic account
    // only after a real child shutdown has dropped every retained handle.
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":202}));
    assert!(app.failure(upload_entry(original)).contains("ACCOUNT"));
    assert_eq!(fixture.read("split-remote.json"), saved_remote);
    app.stop();
}

#[test]
fn split_upload_recovery_keeps_first_incomplete_and_unsubmitted_uploads_source_bound() {
    for state in ["first", "incomplete", "unsubmitted"] {
        let fixture = Fixture::new();
        let original = "Original.upload.recovery.mp4";
        let mut app = start_upload(&fixture, original, false, 6);
        if state != "first" {
            app.ok(json!({"command":"split_remote_start","fault":"reply_lost"}));
            assert!(app.failure(upload_entry(original)).contains("reply lost"));
        }
        let before = app.ok(json!({"command":"split_remote_report"}));
        app.stop();
        if state != "first" {
            change_record(&fixture, "media-split-v2", |receipt| {
                receipt["uncertain_batch"] = Value::Null;
                if state == "incomplete" {
                    *receipt["uploaded_docs"]
                        .as_array_mut()
                        .unwrap()
                        .last_mut()
                        .unwrap() = Value::Null;
                }
            });
        }
        std::fs::remove_file(fixture.path(original)).unwrap();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        app.failure(upload_entry(original));
        assert_remote_unchanged(&mut app, &before);
        app.stop();
    }
}

#[test]
fn split_upload_recovery_requires_the_remote_documents_and_a_complete_group_without_the_source() {
    for defect in ["document", "size", "grouped", "missing"] {
        let fixture = Fixture::new();
        let original = "Original.upload.recovery.mp4";
        let (app, _) = lost_entry_reply(&fixture, original, true);
        app.stop();
        std::fs::remove_file(fixture.path(original)).unwrap();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"split_remote_start"}));
        let remote = app.ok(json!({"command":"split_remote_report"}));
        let first = first_row(&remote);
        if defect == "missing" {
            app.ok(json!({"command":"split_remote_external_delete","ids":[first["id"]]}));
        } else {
            let mut request = json!({"command":"split_remote_change_metadata","id":first["id"]});
            request[defect] = json!(first[defect].as_i64().unwrap() + 100_000);
            app.ok(request);
        }
        let before = app.ok(json!({"command":"split_remote_report"}));
        let error = app.failure(upload_entry(original));
        assert!(
            error.contains("MEDIA_SPLIT_PUBLICATION_UNCERTAIN"),
            "{defect}: {error}"
        );
        assert_remote_unchanged(&mut app, &before);
        app.stop();
    }
}

#[test]
fn split_upload_recovery_does_not_ignore_a_changed_readable_original() {
    let fixture = Fixture::new();
    let original = "Original.upload.recovery.mp4";
    let (app, before) = lost_entry_reply(&fixture, original, true);
    app.stop();
    let mut changed = fixture.read(original);
    changed[0] ^= 1;
    fixture.write(original, changed);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    assert!(app
        .failure(upload_entry(original))
        .contains("MEDIA_SPLIT_SOURCE_CHANGED"));
    assert_remote_unchanged(&mut app, &before);
    app.stop();
}

#[test]
fn split_upload_recovery_finishes_unpublished_later_albums_without_reuploading_or_resending_the_first(
) {
    let fixture = Fixture::new();
    let original = "Original.upload.recovery.mp4";
    let mut app = start_upload(&fixture, original, true, 30);
    let size = fixture.path(original).metadata().unwrap().len();
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":(size/12).max(4096),"normalizeNames":true,"fault":"reply_lost"}));
    assert!(app.failure(upload_entry(original)).contains("reply lost"));
    let before = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(group_sends(&before), 1, "{before}");
    app.stop();
    std::fs::remove_file(fixture.path(original)).unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    app.ok(upload_entry(original));
    let after = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(after["sentBytes"], before["sentBytes"], "{after}");
    let before_ids = before["ids"].as_array().unwrap();
    let after_ids = after["ids"].as_array().unwrap();
    assert!(
        after_ids.len() > 10 && before_ids.iter().all(|id| after_ids.contains(id)),
        "{after}"
    );
    let groups: std::collections::BTreeSet<_> = after["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["grouped"].as_i64().unwrap())
        .collect();
    assert_eq!(group_sends(&after), groups.len(), "{after}");
    assert!(groups.len() > 1, "{after}");
    let first = first_row(&before);
    let first_group: Vec<_> = after["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["grouped"] == first["grouped"])
        .collect();
    assert_eq!(first_group.len(), before_ids.len(), "{after}");
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], original);
    assert_eq!(
        listing["files"][0]["split_media"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        after_ids.len()
    );
    app.stop();
}

#[test]
fn split_upload_recovery_preserves_confirmed_albums_when_later_document_references_expire() {
    let fixture = Fixture::new();
    let original = "Original.upload.recovery.mp4";
    let mut app = start_upload(&fixture, original, true, 30);
    let size = fixture.path(original).metadata().unwrap().len();
    app.ok(json!({"command":"split_remote_start","upload":true,"partLimit":(size/12).max(4096),"normalizeNames":true,"fault":"file_reference_after_first"}));
    assert!(app
        .failure(upload_entry(original))
        .contains("FILE_REFERENCE"));
    let before = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(group_sends(&before), 1, "{before}");
    let events = before["events"].as_array().unwrap();
    let rejected = events
        .iter()
        .find(|event| event["type"] == "send_group_rejected")
        .unwrap();
    assert_eq!(rejected["reason"], "FILE_REFERENCE_EXPIRED");
    let first_count = before["rows"].as_array().unwrap().len();
    let rejected_count = rejected["count"].as_u64().unwrap() as usize;
    let uploaded: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "upload_bytes")
        .collect();
    // The splitter can produce more than two albums. Only the rejected
    // album needs fresh document references, even when a third is pending.
    let expired = &uploaded[first_count..first_count + rejected_count];
    let expired_bytes: u64 = expired
        .iter()
        .map(|event| event["size"].as_u64().unwrap())
        .sum();
    assert!(expired_bytes > 0);
    app.stop();
    // Retain the installed-app staging location through the cold restart.
    let scratch = fixture.path("split-staging");
    let mut command = Command::new(env!("CARGO_BIN_EXE_native-e2e-driver"));
    command
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .env("TMPDIR", &scratch);
    let mut app = Backend::start_with(&fixture.0, command);
    app.ok(json!({"command":"split_remote_start"}));
    app.ok(upload_entry(original));
    let after = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(
        after["sentBytes"].as_u64().unwrap(),
        before["sentBytes"].as_u64().unwrap() + expired_bytes,
    );
    let retried: Vec<_> = after["events"].as_array().unwrap()[events.len()..]
        .iter()
        .filter(|event| event["type"] == "upload_bytes")
        .collect();
    assert_eq!(retried.len(), expired.len());
    for (actual, expected) in retried.iter().zip(expired) {
        assert_eq!(actual["name"], expected["name"]);
        assert_eq!(actual["sha256"], expected["sha256"]);
    }
    assert_eq!(group_sends(&after), uploaded.len().div_ceil(10));
    assert_eq!(after["rows"].as_array().unwrap().len(), uploaded.len());
    for row in before["rows"].as_array().unwrap() {
        assert!(
            after["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|actual| actual == row),
            "{after}"
        );
    }
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert_eq!(listing["files"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(listing["files"][0]["name"], original);
    assert_eq!(
        listing["files"][0]["split_media"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        uploaded.len()
    );
    app.stop();
}
