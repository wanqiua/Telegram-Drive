//! Ordinary-media journeys through the native child, HTTP body and controlled block source.
use super::{Backend, Fixture};
use serde_json::{json, Value};
use std::time::Duration;

fn content(length: usize) -> Vec<u8> {
    (0..length).map(|index| (index % 251) as u8).collect()
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}
async fn report(client: &reqwest::Client, started: &Value) -> Value {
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
async fn online_media_reader_prefetches_bounded_blocks_in_order_without_reading_past_the_range() {
    let fixture = Fixture::new();
    let bytes = content(2_100_000);
    fixture.write("video.bin", &bytes);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started =
        app.ok(json!({"command":"start_media_reader_fixture","source":"video.bin","delayMs":40}));
    let client = client();
    let response = client
        .get(started["url"].as_str().unwrap())
        .header("Range", "bytes=37-1200004")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(
        response.headers()["content-range"],
        "bytes 37-1200004/2100000"
    );
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        &bytes[37..=1_200_004]
    );
    let observed = report(&client, &started).await;
    let reads = observed["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 3, "three bounded upstream windows: {observed}");
    assert_eq!(
        observed["peak"], 3,
        "prefetch should overlap the controlled blocks: {observed}"
    );
    assert_eq!(reads[0]["offset"], 0);
    assert_eq!(reads[0]["limit"], 524_288);
    assert_eq!(reads[1]["offset"], 524_288);
    assert_eq!(reads[2]["offset"], 1_048_576);
    assert_eq!(
        reads[2]["limit"], 262_144,
        "tail rounds to a Telegram-valid power-of-two divisor of 1 MiB"
    );
    assert_eq!(observed["active"], 0);
    app.stop();
}

#[tokio::test]
async fn online_media_reader_reads_non_power_of_two_eof_tail_and_moov_ranges_with_telegram_valid_limits(
) {
    let fixture = Fixture::new();
    let total_size = 524_288 + 514_841;
    let bytes = content(total_size);
    fixture.write("split-part.mp4", &bytes);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app
        .ok(json!({"command":"start_media_reader_fixture","source":"split-part.mp4","delayMs":5}));
    let client = client();

    let moov_end = 345_991usize;
    let moov_resp = client
        .get(started["url"].as_str().unwrap())
        .header("Range", format!("bytes=0-{moov_end}"))
        .send()
        .await
        .unwrap();
    assert_eq!(moov_resp.status(), 206);
    assert_eq!(
        moov_resp.bytes().await.unwrap().as_ref(),
        &bytes[0..=moov_end]
    );

    let tail_start = 524_288usize;
    let tail_end = total_size - 1;
    let tail_resp = client
        .get(started["url"].as_str().unwrap())
        .header("Range", format!("bytes={tail_start}-{tail_end}"))
        .send()
        .await
        .unwrap();
    assert_eq!(tail_resp.status(), 206);
    assert_eq!(
        tail_resp.bytes().await.unwrap().as_ref(),
        &bytes[tail_start..=tail_end]
    );

    let observed = report(&client, &started).await;
    let reads = observed["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 2, "two Telegram-valid reads: {observed}");
    assert_eq!(reads[0]["offset"], 0);
    assert_eq!(reads[0]["limit"], 524_288);
    assert_eq!(reads[1]["offset"], 524_288);
    assert_eq!(reads[1]["limit"], 524_288);
    assert_eq!(observed["active"], 0);
    app.stop();
}
#[tokio::test]
async fn online_media_reader_keeps_all_http_upstream_reads_under_the_global_limit() {
    let fixture = Fixture::new();
    let bytes = content(1_600_000);
    fixture.write("video.bin", &bytes);
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started =
        app.ok(json!({"command":"start_media_reader_fixture","source":"video.bin","delayMs":50}));
    let client = client();
    let responses = futures::future::join_all((0..4).map(|index| {
        let client = client.clone();
        let url = format!("{}&request={index}", started["url"].as_str().unwrap());
        async move {
            client
                .get(url)
                .header("Range", "bytes=0-1572863")
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
        }
    }))
    .await;
    assert!(responses
        .iter()
        .all(|response| response.as_ref() == &bytes[..1_572_864]));
    let observed = report(&client, &started).await;
    assert_eq!(
        observed["peak"], 6,
        "four HTTP consumers share six upstream permits: {observed}"
    );
    assert_eq!(observed["active"], 0);
    assert_eq!(observed["reads"].as_array().unwrap().len(), 12);
    app.stop();
}
#[tokio::test]
async fn online_media_reader_terminates_a_stalled_upstream_without_completing_the_http_body() {
    let fixture = Fixture::new();
    fixture.write("video.bin", content(1_600_000));
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app.ok(json!({"command":"start_media_reader_fixture","source":"video.bin","delayMs":1,"holdAfter":524288,"timeoutMs":100}));
    let client = client();
    let mut response = client
        .get(started["url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(!response.chunk().await.unwrap().unwrap().is_empty());
    let body = tokio::time::timeout(Duration::from_secs(2), response.bytes()).await;
    assert!(
        matches!(body, Ok(Err(_))),
        "application upstream timeout must fail the incomplete body"
    );
    let observed = report(&client, &started).await;
    assert_eq!(
        observed["active"], 0,
        "timed out and prefetched reads release their leases: {observed}"
    );
    assert!(observed["reads"]
        .as_array()
        .unwrap()
        .iter()
        .any(|read| read["cancelled"] == true));
    app.stop();
}
#[tokio::test]
async fn online_media_reader_drops_pending_prefetch_after_account_replacement() {
    let fixture = Fixture::new();
    fixture.write("video.bin", content(1_600_000));
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app.ok(json!({"command":"start_media_reader_fixture","source":"video.bin","delayMs":1,"holdAfter":524288}));
    let client = client();
    let mut response = client
        .get(started["url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(!response.chunk().await.unwrap().unwrap().is_empty());
    app.ok(json!({"command":"seed_account","owner":202}));
    let body = tokio::time::timeout(Duration::from_secs(2), response.bytes()).await;
    assert!(
        matches!(body, Ok(Err(_))),
        "account replacement must cancel an already awaited read"
    );
    let observed = report(&client, &started).await;
    assert_eq!(observed["active"], 0);
    assert_eq!(
        client
            .get(started["url"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    app.stop();
}

#[tokio::test]
async fn online_media_reader_exposes_range_metadata_through_the_actual_stream_server_cors() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let started = app.ok(json!({"command":"start_stream_server","preferredPort":0}));
    let base = started["url"].as_str().unwrap();
    let client = client();
    let path = format!("{base}/stream/9/70?token=synthetic-e2e-stream-token");
    let response = client
        .get(&path)
        .header("Origin", "http://tauri.localhost")
        .send()
        .await
        .unwrap();
    let exposed = response
        .headers()
        .get("access-control-expose-headers")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_lowercase();
    for header in ["content-range", "accept-ranges", "content-length"] {
        assert!(
            exposed.split(',').any(|value| value.trim() == header),
            "missing {header} from production CORS: {exposed}"
        );
    }
    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "http://tauri.localhost"
    );
    let preflight = client
        .request(reqwest::Method::OPTIONS, &path)
        .header("Origin", "http://tauri.localhost")
        .header("Access-Control-Request-Method", "GET")
        .header("Access-Control-Request-Headers", "range")
        .send()
        .await
        .unwrap();
    assert!(preflight.status().is_success());
    assert_eq!(
        preflight.headers()["access-control-allow-origin"],
        "http://tauri.localhost"
    );
    let rejected = client
        .get(&path)
        .header("Origin", "https://untrusted.invalid")
        .send()
        .await
        .unwrap();
    assert!(rejected
        .headers()
        .get("access-control-allow-origin")
        .is_none());
    app.stop();
}
