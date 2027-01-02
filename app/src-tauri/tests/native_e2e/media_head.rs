//! Native child/actual HTTP metadata probes; no player UI or live Telegram.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::time::Duration;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}
async fn reader_report(client: &reqwest::Client, started: &Value) -> Value {
    client
        .get(started["report"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn online_media_head_returns_metadata_without_source_reads_or_bandwidth_reservations() {
    let fixture = Fixture::new();
    let bytes: Vec<_> = (0..1_200_000).map(|index| (index % 251) as u8).collect();
    fixture.write("video.bin", &bytes);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"bandwidth_set_limit","bytes":4096}));
    let started = app.ok(
        json!({"command":"start_media_reader_fixture","source":"video.bin","mime":"video/mp4"}),
    );
    let url = started["url"].as_str().unwrap();
    let client = client();
    let before = app.ok(json!({"command":"bandwidth_read"}));
    for (range, status, length, content_range) in [
        (None, 200, 1_200_000, None),
        (
            Some("bytes=37-40000"),
            206,
            39_964,
            Some("bytes 37-40000/1200000"),
        ),
        (
            Some("bytes=-23"),
            206,
            23,
            Some("bytes 1199977-1199999/1200000"),
        ),
    ] {
        let request = client.head(url);
        let response = if let Some(range) = range {
            request.header("Range", range)
        } else {
            request
        }
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), status, "HEAD {range:?}");
        assert_eq!(response.headers()["content-length"], length.to_string());
        assert_eq!(response.headers()["content-type"], "video/mp4");
        assert_eq!(response.headers()["accept-ranges"], "bytes");
        if let Some(range) = content_range {
            assert_eq!(response.headers()["content-range"], range);
        }
        assert!(response.bytes().await.unwrap().is_empty());
    }
    let observed = reader_report(&client, &started).await;
    assert_eq!(
        observed["reads"].as_array().unwrap().len(),
        0,
        "HEAD must not start the source: {observed}"
    );
    assert_eq!(observed["active"], 0);
    assert_eq!(app.ok(json!({"command":"bandwidth_read"})), before);
    let response = client
        .get(url)
        .header("Range", "bytes=0-4095")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.bytes().await.unwrap().as_ref(), &bytes[..4096]);
    assert_eq!(
        app.ok(json!({"command":"bandwidth_read"}))["down_bytes"],
        4096
    );
    app.stop();
}

#[tokio::test]
async fn online_media_head_preserves_empty_ranges_and_account_refusal() {
    let fixture = Fixture::new();
    fixture.write("empty.bin", []);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app.ok(
        json!({"command":"start_media_reader_fixture","source":"empty.bin","mime":"video/mp4"}),
    );
    let url = started["url"].as_str().unwrap();
    let client = client();
    let response = client.head(url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-length"], "0");
    assert!(response.bytes().await.unwrap().is_empty());
    for range in ["bytes=0-", "bytes=-0"] {
        let response = client
            .head(url)
            .header("Range", range)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 416);
        assert_eq!(response.headers()["content-range"], "bytes */0");
        assert!(response.bytes().await.unwrap().is_empty());
    }
    assert_eq!(
        reader_report(&client, &started).await["reads"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    app.ok(json!({"command":"seed_account","owner":202}));
    assert_eq!(client.head(url).send().await.unwrap().status(), 404);
    assert_eq!(client.get(url).send().await.unwrap().status(), 404);
    app.stop();
}

#[tokio::test]
async fn online_media_head_uses_the_actual_stream_route_and_its_authentication() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app.ok(json!({"command":"start_stream_server","preferredPort":0}));
    let url = format!("{}/stream/9/70", started["url"].as_str().unwrap());
    let client = client();
    for (suffix, status) in [
        ("", 403),
        ("?token=invalid-token", 403),
        ("?token=synthetic-e2e-stream-token", 503),
    ] {
        let response = client.head(format!("{url}{suffix}")).send().await.unwrap();
        assert_eq!(response.status(), status, "actual HEAD route {suffix}");
        assert!(response.bytes().await.unwrap().is_empty());
        assert_eq!(
            client
                .get(format!("{url}{suffix}"))
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    // No Telegram client is installed. A valid credential reaches the same
    // service-unavailable boundary as GET instead of bypassing authorization.
    app.stop();
}

#[tokio::test]
async fn online_media_head_protected_metadata_requires_a_current_vault_credential() {
    let fixture = Fixture::new();
    fixture.write("plain.bin", vec![42; 100_123]);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    app.ok(json!({"command":"vault_create","passphrase":"synthetic metadata passphrase"}));
    app.ok(json!({"command":"fixture_encrypt","source":"plain.bin","destination":"protected.bin"}));
    let started = app.ok(
        json!({"command":"start_media_fixture","source":"protected.bin","filename":"private.bin"}),
    );
    app.ok(json!({"command":"bandwidth_set_limit","bytes":1}));
    let url = format!("{}&protected=true", started["url"].as_str().unwrap());
    let client = client();
    assert_eq!(client.head(&url).send().await.unwrap().status(), 423);
    assert_eq!(
        client
            .head(format!("{url}&credential=1"))
            .send()
            .await
            .unwrap()
            .status(),
        423
    );
    let authorized = format!(
        "{url}&credential={}",
        started["credential"].as_str().unwrap()
    );
    let before = app.ok(json!({"command":"bandwidth_read"}));
    let response = client
        .head(&authorized)
        .header("Range", "bytes=17-1016")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.headers()["content-range"], "bytes 17-1016/100123");
    assert_eq!(response.headers()["content-length"], "1000");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.bytes().await.unwrap().is_empty());
    assert_eq!(app.ok(json!({"command":"bandwidth_read"})), before);
    app.ok(json!({"command":"vault_lock"}));
    assert_eq!(client.head(&authorized).send().await.unwrap().status(), 423);
    app.stop();
}
