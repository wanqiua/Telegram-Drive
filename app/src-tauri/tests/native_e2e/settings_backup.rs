//! Real command/KDF/store/restart journey; Saved Messages is a file-backed fixture.
use super::{Backend, Fixture};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use serde_json::{json, Value};

const PASS: &str = "synthetic settings backup passphrase";

// Produce the historical wire format independently of the application encoder.
fn historical_backup(settings: Value) -> String {
    let salt = [7u8; 16];
    let nonce = [9u8; 24];
    let params = argon2::Params::new(65_536, 3, 1, Some(32)).unwrap();
    let mut key = [0u8; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(PASS.as_bytes(), &salt, &mut key)
        .unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    let aad = format!("telegram-drive:settings-sync:v1:42:{id}");
    let plaintext = serde_json::to_vec(&json!({"schema_version":1,"settings":settings})).unwrap();
    let ciphertext = XChaCha20Poly1305::new_from_slice(&key)
        .unwrap()
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: aad.as_bytes(),
            },
        )
        .unwrap();
    format!("TDSETTINGS1:{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "version":1,"updated_at":42,"device_id":id,"salt":URL_SAFE_NO_PAD.encode(salt),
        "nonce":URL_SAFE_NO_PAD.encode(nonce),"ciphertext":URL_SAFE_NO_PAD.encode(ciphertext)
    })).unwrap()))
}

#[test]
fn old_settings_backup_restores_preferences_and_survives_restart_without_reenabling_updates() {
    let fixture = Fixture::new();
    fixture.write(
        "settings.json",
        br#"{"settings":{"language":"en","zipFolders":false,"videoFilenameCaption":false}}"#,
    );
    fixture.write(
        "backup.message",
        historical_backup(json!({"autoUpdate":true,"language":"zh-CN","zipFolders":true})),
    );
    let mut app = Backend::start(&fixture.0);
    app.ok(json!({"command":"seed_account","owner":101}));
    let restored = app.ok(
        json!({"command":"settings_backup_restore","source":"backup.message","passphrase":PASS}),
    );
    assert_eq!(restored["language"], "zh-CN");
    assert_eq!(restored["zipFolders"], true);
    assert_eq!(restored["videoFilenameCaption"], false);
    assert!(restored.get("autoUpdate").is_none());
    app.stop();
    let mut app = Backend::start(&fixture.0);
    assert_eq!(
        app.ok(json!({"command":"fixture_settings_store","operation":"get","key":"settings"})),
        restored
    );
    let before = fixture.read("settings.json");
    assert!(app.request(json!({"command":"settings_backup_restore","source":"backup.message","passphrase":"wrong synthetic passphrase"}))["error"].is_string());
    assert_eq!(fixture.read("settings.json"), before);
    fixture.write(
        "invalid.message",
        historical_backup(json!({"autoUpdate":true,"proxyPassword":"must not restore"})),
    );
    assert!(app.request(
        json!({"command":"settings_backup_restore","source":"invalid.message","passphrase":PASS})
    )["error"]
        .is_string());
    assert_eq!(fixture.read("settings.json"), before);
    app.stop();
}
