//! Exercise GitHub release discovery and streaming through a native child and local HTTP server.
use super::*;
use sha2::{Digest, Sha256};
use std::net::TcpListener;

const PACKAGE: &[u8] = b"synthetic Windows release bytes";

fn release(version: &str, kind: &str) -> Value {
    json!({
        "tag_name": format!("fork-windows-v{version}"), "draft": false, "prerelease": false,
        "assets": [{
            "name": format!("Telegram-Drive_{version}_Windows-x64-{kind}"), "state":"uploaded",
            "size":PACKAGE.len(), "digest":format!("sha256:{:x}", Sha256::digest(PACKAGE))
        }]
    })
}

fn fetch(backend: &mut Backend, releases: Value, portable: bool, install: Option<&str>) -> Value {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let task = std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            if request.is_empty() {
                break;
            }
            let response = if request.starts_with("GET /releases?") {
                serde_json::to_vec(&releases).unwrap()
            } else {
                let name = if portable {
                    "portable.zip"
                } else {
                    "setup.exe"
                };
                assert!(request.contains(&format!("/releases/download/fork-windows-v4.6.0-r10/Telegram-Drive_4.6.0-r10_Windows-x64-{name} ")));
                PACKAGE.to_vec()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            )
            .unwrap();
            stream.write_all(&response).unwrap();
        }
    });
    let reply = backend.request(
        json!({ "command":"windows_update", "port":port, "portable":portable,
        "current":"4.6.0-r9", "install":install }),
    );
    drop(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());
    task.join().unwrap();
    reply
}

#[test]
fn windows_update_selects_a_newer_stable_revision_and_verifies_each_package() {
    for (portable, kind) in [(true, "portable.zip"), (false, "setup.exe")] {
        let fixture = Fixture::new();
        let mut app = Backend::start(&fixture.0);
        let mut preview = release("5.0.0-r1", kind);
        preview["prerelease"] = json!(true);
        let mut draft = release("6.0.0-r1", kind);
        draft["draft"] = json!(true);
        let old = json!([preview, draft, release("4.6.0-r9", kind), release("4.5.9-r999", kind),
            release("4.6.0-r11-beta", kind), {"tag_name":"other-platform-v9", "draft":false, "prerelease":false, "assets":[]}]);
        assert_eq!(
            fetch(&mut app, old.clone(), portable, None),
            json!({"ok":true,"value":null})
        );
        let mut available = old;
        available
            .as_array_mut()
            .unwrap()
            .push(release("4.6.0-r10", kind));
        assert_eq!(
            fetch(&mut app, available.clone(), portable, None)["value"],
            "4.6.0-r10"
        );
        assert!(!fixture.path("update.bin").exists());
        assert_eq!(
            fetch(&mut app, available, portable, Some("4.6.0-r10"))["ok"],
            true
        );
        assert_eq!(fixture.read("update.bin"), PACKAGE);
        app.stop();
    }
}

#[test]
fn windows_update_refuses_replaced_releases_wrong_package_and_bad_digests() {
    let fixture = Fixture::new();
    let mut app = Backend::start(&fixture.0);
    let mut corrupt = release("4.6.0-r10", "setup.exe");
    corrupt["assets"][0]["digest"] = json!(format!("sha256:{}", "0".repeat(64)));
    for candidate in [
        corrupt,
        release("4.6.0-r10", "portable.zip"),
        release("4.7.0-r1", "setup.exe"),
    ] {
        assert_eq!(
            fetch(&mut app, json!([candidate]), false, Some("4.6.0-r10"))["ok"],
            false
        );
        assert!(!fixture.path("update.bin").exists());
    }
    app.stop();
}
