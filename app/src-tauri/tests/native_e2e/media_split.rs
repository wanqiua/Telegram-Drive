//! Real FFmpeg source, independent demux probes, and the native process boundary.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Command};

fn cached_part(id: i32, folder: i64, index: usize, total: usize) -> Value {
    json!({
        "id":id,"folder_id":folder,"name":format!("Legacy movie - {index:03} of {total:03}.mp4"),
        "size":1000,"mime_type":"video/mp4","file_ext":"mp4","icon_type":"file",
        "created_at":"2026-12-20T00:00:00Z","encryption_state":"plain"
    })
}

#[test]
fn album_inventory_recognizes_a_captioned_first_part_without_a_number_and_preserves_different_videos(
) {
    for same in [true, false] {
        let fixture = Fixture::new();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"seed_account","owner":101}));
        let first = if same { "Movie.mp4" } else { "Other video.mp4" };
        app.ok(json!({"command":"split_remote_start","parts":2,"grouped":123,"names":[first,"Movie_002_of_002.mp4"],"captions":["Movie.mp4",""]}));
        let listing = app.ok(json!({"command":"split_remote_list"}));
        assert_eq!(
            listing["files"].as_array().unwrap().len(),
            if same { 1 } else { 2 },
            "{listing}"
        );
        if same {
            assert_eq!(
                listing["files"][0]["split_media"]["parts"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
        app.stop();
    }
}

#[test]
fn playable_video_group_publishes_its_filename_caption_on_the_primary_message() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":2,"playableVideo":true}));
    app.ok(json!({"command":"split_remote_merge","owner":"101","remove":false}));

    let report = app.ok(json!({"command":"split_remote_report"}));
    let published: Vec<_> = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"].as_i64().unwrap() >= 1000)
        .collect();
    assert_eq!(published.len(), 2, "{report}");
    assert!(
        published[0]["caption"]
            .as_str()
            .is_some_and(
                |caption| caption.contains("Legacy movie.mp4") && caption.contains("#tdsplit_")
            ),
        "{report}"
    );
    assert_eq!(published[1]["caption"], "", "{report}");
    app.stop();
}

#[test]
fn externally_deleted_video_segment_hides_the_remaining_orphaned_parts() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":2,"grouped":123}));
    assert_eq!(
        app.ok(json!({"command":"split_remote_list"}))["files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    app.ok(json!({"command":"split_remote_external_delete","ids":[199]}));
    let listing = app.ok(json!({"command":"split_remote_list"}));
    assert!(listing["files"].as_array().unwrap().is_empty(), "{listing}");
    app.stop();
}

#[test]
fn underscore_split_names_group_in_the_library_without_changing_source_messages() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let mut first = cached_part(10, 9, 1, 2);
    let mut second = cached_part(11, 9, 2, 2);
    first["name"] = json!("#象人工作室_小0_经典五花极限驷马_4K版_001_of_002.mp4");
    second["name"] = json!("#象人工作室_小0_经典五花极限驷马_4K版_002_of_002.mp4");
    app.ok(json!({"command":"workspace_seed_files","owner":"101","files":[first,second]}));
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 1);
    let file = &page["files"][0];
    assert_eq!(file["name"], "#象人工作室_小0_经典五花极限驷马_4K版.mp4");
    assert_eq!(file["size"], 2000);
    assert_eq!(file["split_media"]["parts"][0]["message_id"], 10);
    assert_eq!(file["split_media"]["parts"][1]["message_id"], 11);
    app.stop();
    let mut app = Backend::start(&fixture.0);
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 1);
    app.stop();
}

#[test]
fn cached_split_media_groups_complete_parts_and_survives_activity_and_restart() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let parts: Vec<_> = (1..=7)
        .map(|index| cached_part(100 - index as i32, 9, index, 7))
        .collect();
    app.ok(json!({"command":"workspace_seed_files","owner":"101","files":parts}));
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 1);
    let file = &page["files"][0];
    assert_eq!(file["name"], "Legacy movie.mp4");
    assert_eq!(file["size"], 7000);
    assert_eq!(file["split_media"]["parts"].as_array().unwrap().len(), 7);
    let mut activity = file.clone();
    activity.as_object_mut().unwrap().remove("split_media");
    activity.as_object_mut().unwrap().remove("part_count");
    app.ok(json!({"command":"workspace_seed_files","owner":"101","files":[activity]}));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        page["files"][0]["split_media"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    app.stop();
}

#[test]
fn cached_split_media_keeps_missing_and_ambiguous_parts_separate() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(
        json!({"command":"workspace_seed_files","owner":"101","files":[
            cached_part(10,9,1,3),cached_part(11,9,3,3),cached_part(20,10,2,3)
        ]}),
    );
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 3);
    assert!(page["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|file| file["split_media"].is_null()));
    app.ok(
        json!({"command":"workspace_seed_files","owner":"101","files":[
            cached_part(12,9,2,3),cached_part(13,9,2,3)
        ]}),
    );
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert_eq!(page["files"].as_array().unwrap().len(), 5);
    app.stop();
}

#[test]
fn split_media_zero_reupload_merge_recovers_lost_reply_after_restart_and_keeps_originals() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":7,"fault":"reply_lost"}));
    assert!(app
        .failure(json!({"command":"split_remote_merge","owner":"101","remove":false}))
        .contains("reply lost"));
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"split_remote_start"}));
    assert!(
        app.ok(json!({"command":"split_remote_merge","owner":"101","remove":false}))
            .as_i64()
            .unwrap()
            >= 1000
    );
    let report = app.ok(json!({"command":"split_remote_report"}));
    assert_eq!(
        report["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["type"] == "send_group")
            .count(),
        1
    );
    assert_eq!(report["ids"].as_array().unwrap().len(), 14);
    assert!(report["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|event| event["type"] != "delete"));
    let page = app.ok(json!({"command":"workspace_page","owner":"101"}));
    assert!(page["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|file| file["split_media"]["is_legacy_ungrouped"] == false));
    app.stop();
}

#[test]
fn split_media_zero_reupload_merge_batches_and_retries_cleanup_without_republishing() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"split_remote_start","parts":11,"fault":"delete_once"}));
    assert!(app
        .failure(json!({"command":"split_remote_merge","owner":"101","remove":true}))
        .contains("cleanup failure"));
    app.ok(json!({"command":"split_remote_merge","owner":"101","remove":true}));
    let report = app.ok(json!({"command":"split_remote_report"}));
    let sends: Vec<_> = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "send_group")
        .collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["count"], 9);
    assert_eq!(sends[1]["count"], 2);
    assert!(sends.iter().all(|event| event["videoBytesUploaded"] == 0));
    assert_eq!(report["ids"].as_array().unwrap().len(), 11);
    app.stop();
}

#[test]
fn split_media_merge_preserves_all_audio_tracks_and_cleans_private_lists() {
    let fixture = Fixture::new();
    let ffmpeg = std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let source = fixture.path("tracks.mp4");
    assert!(Command::new(&ffmpeg)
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
            "sine=frequency=440",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-g",
            "24",
            "-c:a",
            "aac",
            "-t",
            "4",
            "-movflags",
            "+faststart"
        ])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let limit = source.metadata().unwrap().len() * 3 / 5;
    let split = app.ok(json!({"command":"media_split_fixture","source":"tracks.mp4","ffmpeg":ffmpeg,"limit":limit}));
    let sources: Vec<_> = split["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            PathBuf::from(value.as_str().unwrap())
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect();
    app.ok(json!({"command":"media_merge_fixture","sources":sources,"destination":"merged.mp4","ffmpeg":ffmpeg}));
    let output = Command::new(ffmpeg.with_file_name(if cfg!(windows) {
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
    .arg(fixture.path("merged.mp4"))
    .output()
    .unwrap();
    assert!(output.status.success());
    let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        metadata["streams"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stream| stream["codec_type"] == "audio")
            .count(),
        2
    );
    assert!(!std::fs::read_dir(&fixture.0).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".td-concat-")));
    app.stop();
}
#[test]
fn large_video_and_audio_split_into_independently_playable_segments() {
    let ffmpeg = std::env::var_os("TELEGRAM_DRIVE_TEST_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    for video in [true, false] {
        let fixture = Fixture::new();
        let source = fixture.path(if video { "movie.mp4" } else { "audio.m4a" });
        let mut command = Command::new(&ffmpeg);
        command.args(["-hide_banner", "-v", "error", "-f", "lavfi"]);
        if video {
            command.args([
                "-i",
                "testsrc2=size=320x240:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-c:v",
                "libx264",
                "-g",
                "24",
                "-b:v",
                "600k",
                "-pix_fmt",
                "yuv420p",
            ]);
        } else {
            command.args(["-i", "sine=frequency=440:sample_rate=48000"]);
        }
        assert!(command
            .args([
                "-t",
                "6",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-movflags",
                "+faststart"
            ])
            .arg(&source)
            .status()
            .expect("FFmpeg is required")
            .success());
        let original = std::fs::read(&source).unwrap();
        if video {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap();
            file.seek(SeekFrom::End(0)).unwrap();
            file.write_all(&2_010_000_000u32.to_be_bytes()).unwrap();
            file.write_all(b"free").unwrap();
            file.set_len(original.len() as u64 + 2_010_000_000).unwrap();
        }
        let original_size = source.metadata().unwrap().len();
        let mut app = Backend::start(&fixture.0);
        app.ok(json!({"command":"seed_account","owner":101}));
        let reply=app.ok(json!({"command":"media_split_fixture","source":source.file_name().unwrap().to_str().unwrap(),"ffmpeg":ffmpeg,"limit":if video{1_900_000_000}else{45000}}));
        let paths = reply["paths"].as_array().unwrap();
        if video {
            assert_eq!(
                paths.len(),
                2,
                "2.01 GB source with 1.9 GB limit must split into 2 balanced parts, not 3"
            );
        } else {
            assert!(paths.len() > 1);
        }
        let mut duration = 0.0;
        for path in paths {
            let path = PathBuf::from(path.as_str().unwrap());
            assert!(path.metadata().unwrap().len() <= if video { 1_900_000_000 } else { 45000 });
            let output = Command::new(&probe)
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type:format=duration",
                    "-of",
                    "json",
                ])
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success());
            let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
            let seconds = metadata["format"]["duration"]
                .as_str()
                .unwrap()
                .parse::<f64>()
                .unwrap();
            assert!(seconds > 0.0);
            duration += seconds;
            let streams = metadata["streams"].as_array().unwrap();
            assert!(streams.iter().any(|s| s["codec_type"] == "audio"));
            if video {
                assert!(streams.iter().any(|s| s["codec_type"] == "video"));
            }
        }
        assert!((5.8..7.5).contains(&duration), "{duration}");
        assert!(app.failure(json!({"command":"media_split_fixture","source":source.file_name().unwrap().to_str().unwrap(),"ffmpeg":ffmpeg,"limit":45000,"cancel":true})).contains("cancelled"));
        use std::io::Read;
        let mut bytes = vec![0u8; original.len()];
        std::fs::File::open(&source)
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        assert_eq!(bytes, original);
        assert_eq!(source.metadata().unwrap().len(), original_size);
        app.stop();
    }
}
