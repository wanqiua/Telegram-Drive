use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf};

// Only the remote indexing input and Telegram session are synthetic. Reads
// call the production Tauri command in a separate process against real SQLite.
fn file(folder: Option<i64>, id: i64) -> Value {
    json!({
        "id": id, "folder_id": folder, "name": format!("tag-{id}.txt"),
        "size": 16, "mime_type": "text/plain", "file_ext": "txt",
        "created_at": "2026-12-22T00:00:00Z", "icon_type": "file"
    })
}

fn read(app: &mut Backend, owner: &str, keys: Value) -> Value {
    app.ok(json!({"command": "tag_values_read", "owner": owner, "keys": keys}))
}

fn database(reply: &Value, fixture: &Fixture) -> sqlite::Connection {
    let path = PathBuf::from(reply["database"].as_str().unwrap());
    assert!(
        path.starts_with(fixture.0.canonicalize().unwrap()),
        "{path:?}"
    );
    sqlite::open(path).unwrap()
}
fn tag_events(app: &mut Backend) -> Vec<Value> {
    serde_json::from_value(app.ok(json!({"command": "tag_values_events"}))).unwrap()
}
fn inventory(app: &mut Backend) -> Value {
    app.ok(json!({"command": "tag_values_inventory_list", "owner": "101"}))
}
fn start_inventory(app: &mut Backend, caption: &str) {
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_inventory_start", "owner": "101", "parts": 1,
        "names": ["Film.mp4"], "captions": [caption]
    }));
}

#[test]
fn tag_values_mixed_inventory_notifies_caption_only_changes_and_keeps_membership_only_precise() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    start_inventory(&mut app, "Film.mp4\n#old");
    let first = inventory(&mut app);
    assert_eq!(first["files"].as_array().unwrap().len(), 1);
    assert!(first["files"][0].get("tags").is_none());
    assert_eq!(
        read(&mut app, "101", json!(["9:199"]))["values"],
        json!({"9:199": ["old"]})
    );
    tag_events(&mut app);
    app.ok(json!({
        "command": "tag_values_inventory_change", "owner": "101",
        "edits": [{"id": 199, "caption": "Film.mp4"}],
        "add": [{"id": 200, "name": "Second.mp4", "caption": "Second.mp4"}]
    }));
    let mixed = inventory(&mut app);
    let old = mixed["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["id"] == 199)
        .unwrap();
    assert_eq!(
        old, &first["files"][0],
        "native metadata does not encode caption hashtags"
    );
    assert_eq!(mixed["files"].as_array().unwrap().len(), 2);
    assert_eq!(
        read(&mut app, "101", json!(["9:199", "9:200"]))["values"],
        json!({"9:199": [], "9:200": []})
    );
    let mixed_events = tag_events(&mut app);

    app.ok(json!({
        "command": "tag_values_inventory_change", "owner": "101", "delete": [200],
        "add": [{"id": 201, "name": "Third.mp4", "caption": "Third.mp4"}]
    }));
    assert_eq!(inventory(&mut app)["files"].as_array().unwrap().len(), 2);
    let membership_events = tag_events(&mut app);
    app.stop();
    assert_eq!(
        mixed_events,
        vec![json!({"ownerId": "101", "keys": ["9:199"]})]
    );
    assert!(
        membership_events.is_empty(),
        "pure membership must not invalidate old tag batches"
    );
}

#[test]
fn tag_values_refresh_emits_successful_deltas_and_unchanged_or_foreign_reads_emit_nothing() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(9), 42)], "tags": {}
    }));
    fixture.write("tag-9-42.json", br##"{"caption":"Refresh.txt\n#remote"}"##);
    app.ok(json!({"command": "tag_values_refresh", "owner": "101", "keys": ["9:42"]}));
    assert_eq!(
        read(&mut app, "101", json!(["9:42"]))["values"],
        json!({"9:42": ["remote"]})
    );
    let changed = tag_events(&mut app);
    app.ok(json!({"command": "tag_values_refresh", "owner": "101", "keys": ["9:42"]}));
    assert!(tag_events(&mut app).is_empty());
    assert!(app
        .failure(json!({
            "command": "tag_values_refresh", "owner": "202", "keys": ["9:42"]
        }))
        .contains("ACCOUNT_CHANGED"));
    assert!(tag_events(&mut app).is_empty());
    fixture.write("tag-9-42.json", br##"{"caption":"Refresh.txt"}"##);
    app.ok(json!({"command": "tag_values_refresh", "owner": "101", "keys": ["9:42"]}));
    assert_eq!(
        read(&mut app, "101", json!(["9:42"]))["values"],
        json!({"9:42": []})
    );
    let removed = tag_events(&mut app);
    app.stop();
    assert_eq!(changed, vec![json!({"ownerId": "101", "keys": ["9:42"]})]);
    assert_eq!(removed, vec![json!({"ownerId": "101", "keys": ["9:42"]})]);
}

#[test]
fn tag_values_refresh_failure_still_notifies_the_committed_successful_prefix() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(9), 42), file(Some(9), 43)], "tags": {}
    }));
    fixture.write("tag-9-42.json", br##"{"caption":"Refresh.txt\n#prefix"}"##);
    assert!(app
        .failure(json!({
            "command": "tag_values_refresh", "owner": "101", "keys": ["9:42", "9:43"]
        }))
        .contains("os error 2"));
    assert_eq!(
        read(&mut app, "101", json!(["9:42", "9:43"]))["values"],
        json!({"9:42": ["prefix"], "9:43": []})
    );
    let committed = tag_events(&mut app);
    app.stop();
    assert_eq!(committed, vec![json!({"ownerId": "101", "keys": ["9:42"]})]);
}

#[test]
fn tag_values_search_notifies_imports_before_a_later_inventory_consumer_reads_them() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    start_inventory(&mut app, "Film.mp4\n#search_first");
    let query = json!({"command": "tag_values_search", "owner": "101"});
    let first = app.request(query.clone());
    let reply = if first["ok"] == true {
        first["value"].clone()
    } else {
        // A first remote-tag import invalidates the local metadata generation.
        // Keep the real search fence, then repeat the user's same search.
        assert!(
            first["error"].as_str().unwrap().contains("SEARCH_CHANGED"),
            "{first}"
        );
        app.ok(query)
    };
    assert_eq!(reply["total"], 1, "{reply}");
    assert_eq!(reply["files"][0]["tags"], json!(["search_first"]));
    let search_events = tag_events(&mut app);
    inventory(&mut app);
    assert!(
        tag_events(&mut app).is_empty(),
        "the later reader does not re-import unchanged tags"
    );
    assert_eq!(
        read(&mut app, "101", json!(["9:199"]))["values"],
        json!({"9:199": ["search_first"]})
    );
    app.stop();
    assert_eq!(
        search_events,
        vec![json!({"ownerId": "101", "keys": ["9:199"]})]
    );
}

#[test]
fn tag_values_failed_inventory_import_never_emits_a_successful_change() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    start_inventory(&mut app, "Film.mp4\n#old");
    inventory(&mut app);
    tag_events(&mut app);
    let seeded = app.ok(json!({
        "command": "tag_values_seed", "owner": "101", "files": [], "tags": {}
    }));
    let db = database(&seeded, &fixture);
    app.ok(json!({
        "command": "tag_values_inventory_change", "owner": "101",
        "edits": [{"id": 199, "caption": "Film.mp4\n#next"}]
    }));
    db.execute("ALTER TABLE workspace_tags RENAME TO held_tag_rows")
        .unwrap();
    assert!(app
        .failure(json!({
            "command": "tag_values_inventory_list", "owner": "101"
        }))
        .contains("workspace_tags"));
    assert!(tag_events(&mut app).is_empty());
    let mut oracle = db
        .prepare("SELECT tag FROM held_tag_rows WHERE file='9:199'")
        .unwrap();
    assert_eq!(oracle.next().unwrap(), sqlite::State::Row);
    assert_eq!(oracle.read::<String, _>(0).unwrap(), "old");
    drop(oracle);
    db.execute("ALTER TABLE held_tag_rows RENAME TO workspace_tags")
        .unwrap();
    drop(db);
    inventory(&mut app);
    assert_eq!(
        read(&mut app, "101", json!(["9:199"]))["values"],
        json!({"9:199": ["next"]})
    );
    let recovered = tag_events(&mut app);
    assert!(app
        .failure(json!({
            "command": "tag_values_inventory_list", "owner": "202"
        }))
        .contains("ACCOUNT_CHANGED"));
    assert!(tag_events(&mut app).is_empty());
    app.stop();
    assert_eq!(
        recovered,
        vec![json!({"ownerId": "101", "keys": ["9:199"]})]
    );
}

// Both journeys cross production metadata readers. A real SQLite trigger
// refuses only the later tag INSERT after the earlier file has committed.
fn failed_metadata_prefix_journey(search: bool) {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_inventory_start", "owner": "101", "parts": 2,
        "names": ["First.mp4", "Second.mp4"],
        "captions": ["First.mp4\n#prefix", "Second.mp4\n#later"]
    }));
    let seeded = app.ok(json!({
        "command": "tag_values_seed", "owner": "101", "files": [], "tags": {}
    }));
    let db = database(&seeded, &fixture);
    db.execute(concat!(
        "CREATE TRIGGER reject_later_tag BEFORE INSERT ON workspace_tags ",
        "WHEN NEW.file='9:198' BEGIN ",
        "SELECT RAISE(ABORT,'RF06_SECOND_IMPORT_FAILED'); END"
    ))
    .unwrap();
    let command = if search {
        "tag_values_search"
    } else {
        "tag_values_inventory_list"
    };
    assert!(app
        .failure(json!({"command": command, "owner": "202"}))
        .contains("ACCOUNT_CHANGED"));
    assert!(tag_events(&mut app).is_empty());
    let failed = app.failure(json!({"command": command, "owner": "101"}));
    assert!(failed.contains("RF06_SECOND_IMPORT_FAILED"), "{failed}");
    assert_eq!(
        read(&mut app, "101", json!(["9:199", "9:198"]))["values"],
        json!({"9:199": ["prefix"], "9:198": []})
    );
    let mut oracle = db
        .prepare("SELECT id,value FROM workspace_records WHERE kind='remote-tags' ORDER BY id")
        .unwrap();
    assert_eq!(oracle.next().unwrap(), sqlite::State::Row);
    assert_eq!(oracle.read::<String, _>(0).unwrap(), "9:199");
    assert_eq!(
        serde_json::from_str::<Value>(&oracle.read::<String, _>(1).unwrap()).unwrap(),
        json!(["prefix"])
    );
    assert_eq!(oracle.next().unwrap(), sqlite::State::Done);
    drop(oracle);
    let prefix_events = tag_events(&mut app);
    db.execute("DROP TRIGGER reject_later_tag").unwrap();
    drop(db);
    let retry = app.request(json!({"command": command, "owner": "101"}));
    let completed = if retry["ok"] == true {
        retry["value"].clone()
    } else {
        assert!(
            search && retry["error"].as_str().unwrap().contains("SEARCH_CHANGED"),
            "{retry}"
        );
        app.ok(json!({"command": command, "owner": "101"}))
    };
    if search {
        assert_eq!(completed["total"], 2);
    } else {
        assert_eq!(completed["complete"], true);
        assert_eq!(completed["files"].as_array().unwrap().len(), 2);
    }
    assert_eq!(
        read(&mut app, "101", json!(["9:199", "9:198"]))["values"],
        json!({"9:199": ["prefix"], "9:198": ["later"]})
    );
    let retry_events = tag_events(&mut app);
    app.stop();
    assert_eq!(
        prefix_events,
        vec![json!({"ownerId": "101", "keys": ["9:199"]})],
        "an unsuccessful metadata attempt must still notify its committed prefix"
    );
    assert_eq!(
        retry_events,
        vec![json!({"ownerId": "101", "keys": ["9:198"]})],
        "the earlier successful import is unchanged on retry and cannot repair a lost notification"
    );
}

#[test]
fn tag_values_failed_listing_notifies_a_committed_prefix_before_retry() {
    failed_metadata_prefix_journey(false);
}

#[test]
fn tag_values_failed_search_notifies_a_committed_prefix_before_retry() {
    failed_metadata_prefix_journey(true);
}

#[test]
fn tag_values_batch_preserves_empty_missing_duplicate_folder_and_hidden_file_semantics() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    assert!(app
        .failure(json!({"command": "tag_values_read", "owner": "101", "keys": []}))
        .contains("ACCOUNT"));
    assert!(!fixture.path("workspace").exists());
    app.ok(json!({"command": "seed_account", "owner": 101}));
    let seeded = app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(7), 42), file(Some(9), 42), file(None, 1),
            file(Some(7), 8), file(Some(7), 9)],
        "tags": {"7:42": ["zebra", "alpha", "电影"], "9:42": ["other_folder"],
            "7:8": ["orphan_after_delete"], "7:9": ["hidden_but_indexed"],
            "saved:404": ["never_indexed"]},
        "hidden": ["7:9"]
    }));
    let db = database(&seeded, &fixture);
    db.execute("DELETE FROM workspace_files WHERE key='7:8'")
        .unwrap();
    let mut oracle = db
        .prepare("SELECT COUNT(*) FROM workspace_tags WHERE file='7:8'")
        .unwrap();
    assert_eq!(oracle.next().unwrap(), sqlite::State::Row);
    assert_eq!(oracle.read::<i64, _>(0).unwrap(), 1);
    drop(oracle);
    drop(db);

    let empty = read(&mut app, "101", json!([]));
    assert_eq!(empty["values"], json!({}));
    assert!(empty["selects"].as_u64().unwrap() <= 2);
    let one = read(&mut app, "101", json!(["saved:1"]));
    assert_eq!(one["values"], json!({"saved:1": []}));
    let values = read(
        &mut app,
        "101",
        json!([
            "9:42",
            "7:42",
            "saved:1",
            "7:42",
            "7:8",
            "7:9",
            "saved:404",
            "unknown"
        ]),
    );
    assert_eq!(
        values["values"],
        json!({
            "7:42": ["alpha", "zebra", "电影"], "9:42": ["other_folder"],
            "saved:1": [], "7:9": ["hidden_but_indexed"]
        })
    );
    let one = read(&mut app, "101", json!(["7:42"]));
    assert_eq!(one["values"], json!({"7:42": ["alpha", "zebra", "电影"]}));
    assert!(app
        .failure(json!({"command": "tag_values_read", "owner": "", "keys": ["7:42"]}))
        .contains("ACCOUNT_CHANGED"));
    app.stop();
}

#[test]
fn tag_values_500_keys_use_bounded_selects_and_501_keys_keep_the_request_limit() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    let files: Vec<_> = (1..=500).map(|id| file(Some(7), id)).collect();
    let keys: Vec<_> = (1..=500).map(|id| format!("7:{id}")).collect();
    let expected: BTreeMap<_, _> = keys
        .iter()
        .map(|key| (key.clone(), vec!["alpha", "zebra"]))
        .collect();
    app.ok(json!({
        "command": "tag_values_seed", "owner": "101", "files": files, "tags": expected
    }));
    assert_eq!(
        app.failure(json!({
            "command": "tag_values_read", "owner": "101", "keys": vec!["7:1"; 501]
        })),
        "TAG_LIMIT"
    );
    let mut counts = Vec::new();
    for run in 0..3 {
        let measured = read(&mut app, "101", json!(keys));
        assert_eq!(measured["values"], json!(expected));
        let selects = measured["selects"].as_u64().unwrap();
        eprintln!(
            "tag-values-500 run={run} selects={selects} elapsed_us={}",
            measured["elapsedUs"]
        );
        counts.push(selects);
    }
    let duplicate = read(&mut app, "101", json!(vec!["7:1"; 500]));
    assert_eq!(duplicate["values"], json!({"7:1": ["alpha", "zebra"]}));
    eprintln!(
        "tag-values-500-duplicates selects={} elapsed_us={}",
        duplicate["selects"], duplicate["elapsedUs"]
    );
    counts.push(duplicate["selects"].as_u64().unwrap());
    app.stop();
    assert!(
        counts.iter().all(|count| *count <= 2),
        "workspace SELECTs per batch: {counts:?}"
    );
}

#[test]
fn tag_values_are_account_scoped_and_survive_switch_back_and_process_restart() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(7), 42)], "tags": {"7:42": ["account_a"]}
    }));
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["account_a"]})
    );
    app.ok(json!({"command": "seed_account", "owner": 202}));
    assert!(app
        .failure(json!({"command": "tag_values_read", "owner": "101", "keys": ["7:42"]}))
        .contains("ACCOUNT_CHANGED"));
    assert_eq!(read(&mut app, "202", json!(["7:42"]))["values"], json!({}));
    app.ok(json!({
        "command": "tag_values_seed", "owner": "202",
        "files": [file(Some(7), 42)], "tags": {"7:42": ["account_b"]}
    }));
    assert_eq!(
        read(&mut app, "202", json!(["7:42"]))["values"],
        json!({"7:42": ["account_b"]})
    );
    app.ok(json!({"command": "seed_account", "owner": 101}));
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["account_a"]})
    );
    app.stop();
    let mut app = Backend::start(&fixture.0);
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["account_a"]})
    );
    app.ok(json!({"command": "seed_account", "owner": 202}));
    assert_eq!(
        read(&mut app, "202", json!(["7:42"]))["values"],
        json!({"7:42": ["account_b"]})
    );
    app.stop();
}

#[test]
fn tag_values_database_failure_is_explicit_and_does_not_erase_persisted_tags() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    let seeded = app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(7), 42)], "tags": {"7:42": ["keep"]}
    }));
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["keep"]})
    );
    let db = database(&seeded, &fixture);
    db.execute("ALTER TABLE workspace_tags RENAME TO held_tag_rows")
        .unwrap();
    assert!(app
        .failure(json!({"command": "tag_values_read", "owner": "101", "keys": ["7:42"]}))
        .contains("workspace_tags"));
    let mut oracle = db
        .prepare("SELECT tag FROM held_tag_rows WHERE file='7:42'")
        .unwrap();
    assert_eq!(oracle.next().unwrap(), sqlite::State::Row);
    assert_eq!(oracle.read::<String, _>(0).unwrap(), "keep");
    assert_eq!(oracle.next().unwrap(), sqlite::State::Done);
    drop(oracle);
    db.execute("ALTER TABLE held_tag_rows RENAME TO workspace_tags")
        .unwrap();
    drop(db);
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["keep"]})
    );
    app.stop();
}

#[test]
fn tag_values_account_replacement_after_read_refuses_the_late_reply() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command": "seed_account", "owner": 101}));
    app.ok(json!({
        "command": "tag_values_seed", "owner": "101",
        "files": [file(Some(7), 42)], "tags": {"7:42": ["old_account"]}
    }));
    assert_eq!(
        app.ok(json!({
            "command": "tag_values_start", "owner": "101", "keys": ["7:42"]
        }))["blockedBeforeAccountValidation"],
        true
    );
    app.ok(json!({"command": "seed_account", "owner": 202}));
    assert!(app
        .failure(json!({"command": "tag_values_finish"}))
        .contains("ACCOUNT_CHANGED"));
    assert_eq!(read(&mut app, "202", json!(["7:42"]))["values"], json!({}));
    app.ok(json!({"command": "seed_account", "owner": 101}));
    assert_eq!(
        read(&mut app, "101", json!(["7:42"]))["values"],
        json!({"7:42": ["old_account"]})
    );
    app.stop();
}

#[test]
fn tag_caption_edits_preserve_description_retry_restart_and_account_isolation() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    fixture.write(
        "tag-9-42.json",
        r##"{"caption":"Film.mp4\nKeep this description 🙂\n#existing","refuse":false}"##,
    );
    let request = |add: Vec<&str>, remove: Vec<&str>| json!({"command":"tag_edit","owner":"101","edit":{"key":"9:42","add":add,"remove":remove,"sync":true}});
    let reply = app.ok(request(vec!["#电影", "EXISTING"], vec![]));
    assert_eq!(reply["status"], "synced");
    let caption: Value = serde_json::from_slice(&fixture.read("tag-9-42.json")).unwrap();
    assert_eq!(
        caption["caption"],
        "Film.mp4\nKeep this description 🙂\n#existing\n#电影"
    );
    app.stop();
    let mut app = Backend::start(&fixture.0);
    app.ok(request(vec![], vec!["existing"]));
    let caption: Value = serde_json::from_slice(&fixture.read("tag-9-42.json")).unwrap();
    assert!(caption["caption"]
        .as_str()
        .unwrap()
        .contains("Keep this description 🙂"));
    assert!(!caption["caption"].as_str().unwrap().contains("#existing"));
    fixture.write(
        "tag-9-42.json",
        br##"{"caption":"Film.mp4\n#external","refuse":true}"##,
    );
    assert_eq!(app.ok(request(vec!["retry"], vec![]))["status"], "failed");
    app.ok(json!({"command":"tag_refresh","owner":"101","key":"9:42"}));
    fixture.write(
        "tag-9-42.json",
        br##"{"caption":"Film.mp4\n#external","refuse":false}"##,
    );
    assert_eq!(app.ok(request(vec!["retry"], vec![]))["status"], "synced");
    let before = fixture.read("tag-9-42.json");
    app.ok(json!({"command":"seed_account","owner":202}));
    assert!(app
        .failure(request(vec!["foreign"], vec![]))
        .contains("ACCOUNT"));
    assert_eq!(fixture.read("tag-9-42.json"), before);
    app.stop();
}
