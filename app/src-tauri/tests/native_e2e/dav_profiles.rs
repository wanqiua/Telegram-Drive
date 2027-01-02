//! Real profile startup, retained sessions, HTTP listing and native restart.
use super::*;

fn seed_catalog(app: &mut Backend) {
    app.ok(json!({
        "command":"api_seed_catalog",
        "folders":[{"id":null,"name":"Saved Messages"}],
        "files":[{"id":1,"folder":null,"name":"File 1.pdf","size":100,
            "created":"2026-10-01T00:00:00Z","mime":"application/pdf"}],
    }));
}

fn start_dav(app: &mut Backend, startup: bool) -> Value {
    app.ok(json!({
        "command":"start_webdav","token":"e".repeat(64),"catalogFixture":true,
        "retainSession":true,"profileStartup":startup,
    }))
}

async fn listing(client: &reqwest::Client, server: &Value) -> String {
    let response = client
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
            format!(
                "{}/dav/{}/Saved%20Messages/",
                server["url"].as_str().unwrap(),
                "e".repeat(64)
            ),
        )
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    response.text().await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webdav_profile_startup_binds_a_real_profile_and_survives_native_restart() {
    let fixture = Fixture::new();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    seed_catalog(&mut app);
    let server = start_dav(&mut app, true);
    let before = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(
        before["profileBound"], true,
        "Explicit fixture startup must run the production profile bootstrap"
    );
    let profile: Value = serde_json::from_slice(&fixture.read("profiles.json")).unwrap();
    assert_eq!(profile["primary_owner"], 101);
    assert_eq!(profile["active_owner"], 101);
    assert!(listing(&client, &server).await.contains("File%201.pdf"));
    let after = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(
        after["profileFallbackReads"],
        before["profileFallbackReads"]
    );
    assert_eq!(after["fallbackReads"], before["fallbackReads"]);
    app.stop();

    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    seed_catalog(&mut app);
    let server = start_dav(&mut app, true);
    let before = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(before["profileBound"], true);
    assert!(listing(&client, &server).await.contains("File%201.pdf"));
    let after = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(
        after["profileFallbackReads"],
        before["profileFallbackReads"]
    );
    app.ok(json!({"command":"capture_account","owner":"101"}));
    #[cfg(windows)]
    assert_retained_session_refuses_replacement(&fixture, &mut app);
    assert_eq!(app.ok(json!({"command":"release_retained_sessions"})), 1);
    let saved = fixture.read("profiles.json");
    // The synthetic replacement is durable, but a foreign session cannot
    // become the active owner of the already bound primary profile.
    assert!(app
        .failure(json!({"command":"seed_account","owner":202}))
        .contains("ACCOUNT_CHANGED"));
    assert!(app
        .failure(json!({"command":"validate_account"}))
        .contains("ACCOUNT_CHANGED"));
    assert!(!listing(&client, &server).await.contains("File%201.pdf"));
    // The real bootstrap rejects a session substituted into another saved profile.
    assert!(app
        .failure(json!({
            "command":"start_webdav","token":"e".repeat(64),"catalogFixture":true,
            "retainSession":true,"profileStartup":true,
        }))
        .contains("ACCOUNT_CHANGED"));
    assert_eq!(fixture.read("profiles.json"), saved);
    app.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webdav_profile_legacy_fixture_remains_unbound_and_observes_direct_index_damage() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    seed_catalog(&mut app);
    start_dav(&mut app, false);
    app.ok(json!({"command":"capture_account","owner":"101"}));
    let before = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(before["profileBound"], false);
    assert!(!fixture.path("profiles.json").exists());
    fixture.write("profiles.json", b"{invalid profile index");
    assert!(app
        .failure(json!({"command":"validate_account"}))
        .contains("ACCOUNT_UNAVAILABLE"));
    let after = app.ok(json!({"command":"account_validation_status"}));
    assert_eq!(after["profileBound"], false);
    assert!(
        after["profileFallbackReads"].as_u64().unwrap()
            > before["profileFallbackReads"].as_u64().unwrap()
    );
    app.stop();
}
