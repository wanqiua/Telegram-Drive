//! Bounded protected-envelope placement refuses incomplete remote scans.
use super::*;

/// Longest time one scan spends fetching envelope headers from Telegram, and
/// the longest it waits for one of them. What is not reached is fetched by a
/// later scan; fetched headers are kept.
const PROTECTED_HEADER_SCAN_BUDGET: Duration = Duration::from_secs(60);
const PROTECTED_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
/// Record of a protected file that was looked at and is not a sync upload.
const UNPLACED_RECORD_KIND: &str = "sync-unplaced-v1";

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq, Hash)]
struct UnplacedEnvelope {
    folder: i64,
    message: i32,
    /// A message can be edited to hold a different document.
    document: i64,
}

enum ProtectedPlacement {
    /// The envelope was read: it either has a sync path or is not ours.
    Known(crate::commands::fs::ProtectedSyncMetadata),
    /// The vault is locked, so nothing can be said about it.
    Locked,
    /// Its header could not be fetched in this scan.
    Deferred,
}

/// Finds where protected files without a recorded path belong, by reading the
/// path their sync upload stored inside the envelope. Needed after the
/// mapping's records are lost: a reinstall, a new device, or a mapping that
/// was removed and added again.
struct ProtectedPathResolver<'a> {
    account: &'a crate::workspace::AccountGuard,
    client: &'a grammers_client::Client,
    folder: i64,
    vault_key: Option<crate::crypto::secret::SecretKey>,
    unplaced: std::collections::HashSet<UnplacedEnvelope>,
    budget: Duration,
}

impl<'a> ProtectedPathResolver<'a> {
    async fn new(
        app: &tauri::AppHandle,
        account: &'a crate::workspace::AccountGuard,
        client: &'a grammers_client::Client,
        folder: i64,
    ) -> Result<Self, String> {
        let store_account = account.clone();
        let unplaced = tokio::task::spawn_blocking(move || {
            store_account.validate()?;
            let store =
                crate::workspace::store::Store::open(&store_account.root, store_account.owner)?;
            Ok::<_, String>(
                store
                    .records::<serde_json::Value>(UNPLACED_RECORD_KIND)?
                    .into_iter()
                    .filter_map(|value| serde_json::from_value::<UnplacedEnvelope>(value).ok())
                    .collect(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        Ok(Self {
            account,
            client,
            folder,
            vault_key: app
                .state::<crate::crypto::state::CryptoState>()
                .get_current_wrapping_key()
                .ok(),
            unplaced,
            budget: PROTECTED_HEADER_SCAN_BUDGET,
        })
    }

    async fn place(
        &mut self,
        message: &grammers_client::types::Message,
        file: &RemoteFile,
    ) -> Result<ProtectedPlacement, String> {
        let marker = UnplacedEnvelope {
            folder: self.folder,
            message: file.message_id,
            document: file.media_id,
        };
        if self.unplaced.contains(&marker) {
            return Ok(ProtectedPlacement::Known(
                crate::commands::fs::ProtectedSyncMetadata {
                    sync_path: None,
                    plaintext_size: file.file_size,
                },
            ));
        }
        let Some(vault_key) = self.vault_key.as_ref() else {
            return Ok(ProtectedPlacement::Locked);
        };
        let Some(media) = message.media() else {
            return Ok(ProtectedPlacement::Deferred);
        };
        let identity = crate::workspace::envelope_cache::RemoteEnvelopeIdentity {
            owner: self.account.owner,
            folder: Some(self.folder),
            message: file.message_id,
            document: file.media_id,
            ciphertext_size: file.file_size,
        };
        // A header fetched before is read from this account's store; the
        // network is used, within the scan's budget, only for a new one.
        let budget = self.budget;
        let started = Instant::now();
        let mut fetched = false;
        let account = self.account;
        let client = self.client;
        let header = crate::workspace::envelope_cache::resolve(self.account, &identity, async {
            fetched = true;
            if budget.is_zero() {
                return Err("deferred".to_string());
            }
            tokio::time::timeout(
                PROTECTED_HEADER_TIMEOUT.min(budget),
                crate::commands::fs::probe_tdenc2_header(account, client, &media),
            )
            .await
            .map_err(|_| "deferred".to_string())?
        })
        .await;
        if fetched {
            self.budget = self.budget.saturating_sub(started.elapsed());
        }
        self.account.validate()?;
        let Ok(header) = header else {
            return Ok(ProtectedPlacement::Deferred);
        };
        let metadata = crate::commands::fs::protected_sync_metadata(&header, vault_key)?;
        if metadata.sync_path.is_none() {
            // Remembered, so later scans need neither the vault nor the header.
            let store_account = self.account.clone();
            let record = marker.clone();
            tokio::task::spawn_blocking(move || {
                store_account.validate()?;
                crate::workspace::store::Store::open(&store_account.root, store_account.owner)?
                    .put_record(
                        UNPLACED_RECORD_KIND,
                        &crate::workspace::store::file_key(
                            Some(record.folder),
                            record.message.into(),
                        ),
                        &record,
                    )
            })
            .await
            .map_err(|error| error.to_string())??;
            self.unplaced.insert(marker);
        }
        Ok(ProtectedPlacement::Known(metadata))
    }
}

pub(super) async fn scan_remote_once(
    app: &tauri::AppHandle,
    pair: &SyncPair,
    synced: &SyncedTree,
    account: &crate::workspace::AccountGuard,
    shutdown: &tokio::sync::watch::Receiver<bool>,
) -> Result<RemoteScan, String> {
    #[cfg(feature = "native-e2e")]
    if let Some(fixture) = app.try_state::<Arc<native_fixture::NativeSyncFixture>>() {
        if *shutdown.borrow() {
            return Err("Folder sync shutdown requested".into());
        }
        return fixture.scan(pair, account).await.map(|tree| RemoteScan {
            tree,
            ..Default::default()
        });
    }
    let telegram = app.state::<TelegramState>();
    let client = telegram.client.lock().await.clone().ok_or(
        "Telegram is offline; remote tree unavailable, so no reconciliation was attempted",
    )?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, Some(pair.channel_id), &telegram.peer_cache).await?;
    let known_paths = known_message_paths(synced);
    let mut protected = ProtectedPathResolver::new(app, account, &client, pair.channel_id).await?;
    let mut unidentified = 0usize;
    let mut messages = client.iter_messages(&peer);
    let mut tree = RemoteScan::default();
    let mut scanned_files = 0usize;
    while let Some(message) = messages.next().await.map_err(|error| error.to_string())? {
        account.validate()?;
        // A long history must not hold up quitting or reconfiguring a mapping.
        // An incomplete tree is never returned, so nothing is planned from it.
        if *shutdown.borrow() {
            return Err("Folder sync shutdown requested".to_string());
        }
        let Some(mut file) = remote_file_from_message(&message) else {
            continue;
        };
        scanned_files += 1;
        if scanned_files > MAX_REMOTE_FILES {
            return Err(format!(
                "Telegram channel contains more than {MAX_REMOTE_FILES} file messages; sync paused rather than building an unsafe remote tree"
            ));
        }
        if tree.skip(&file) {
            continue;
        }
        if is_protected(&file) && !known_paths.contains_key(&file.message_id) {
            match protected.place(&message, &file).await? {
                ProtectedPlacement::Known(metadata) => {
                    file.sync_path = metadata.sync_path;
                    file.plaintext_size = Some(metadata.plaintext_size);
                }
                // With the vault locked nothing protected can be uploaded or
                // opened by this mapping either; the file stays out of the
                // tree, as it always has.
                ProtectedPlacement::Locked => {}
                ProtectedPlacement::Deferred => unidentified += 1,
            }
        }
        insert_remote_file(&mut tree.tree, &file, &known_paths, &pair.preferences)?;
    }
    account.validate()?;
    // Planning without these files could upload a second copy of each. The
    // headers fetched so far are kept, so every scan gets further.
    if unidentified > 0 {
        return Err(format!(
            "{unidentified} protected file(s) in this Telegram folder are still being identified; sync continues automatically"
        ));
    }
    Ok(tree)
}
