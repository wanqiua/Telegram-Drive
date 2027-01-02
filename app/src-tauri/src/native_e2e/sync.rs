//! Real engine, folder scans and SQLite with a controlled Telegram tree boundary.
use super::*;

impl Driver {
    pub(super) async fn dispatch_sync_lifecycle(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        match text(&request, "command")? {
            "sync_seed" => {
                let owner = text(&request, "owner")?.to_string();
                let scanner = request["scanner"].as_str().unwrap_or("full").to_string();
                if !matches!(scanner.as_str(), "full" | "incremental") {
                    return Err("Unknown fixture scanner".into());
                }
                let db = crate::db::init_db_at(&self.root)?;
                let root = self.root.clone();
                crate::db::with_connection(db.clone(), move |connection| {
                    connection.execute(concat!(
                        "INSERT OR REPLACE INTO sync_settings(key,value) VALUES",
                        "('sync_enabled','true'),('sync_debounce_ms','250')"
                    )).map_err(error)?;
                    let mut scanner_setting = connection.prepare(
                        "INSERT OR REPLACE INTO sync_settings(key,value) VALUES('sync_scanner',?)"
                    ).map_err(error)?;
                    scanner_setting.bind((1,scanner.as_str())).map_err(error)?;
                    scanner_setting.next().map_err(error)?;
                    for id in 1..=3 {
                        let path = root.join(format!("mapping-{id}"));
                        std::fs::create_dir_all(&path).map_err(error)?;
                        let mut insert = connection.prepare(concat!(
                            "INSERT OR IGNORE INTO sync_pairs(",
                            "id,local_path,channel_id,folder_key,label,sync_direction,is_active,created_at)",
                            " VALUES(?,?,?,?,?,'bidirectional',?,1)"
                        )).map_err(error)?;
                        insert.bind((1,id)).map_err(error)?;
                        insert.bind((2,path.to_str().ok_or("Invalid fixture path")?)).map_err(error)?;
                        insert.bind((3,100+id)).map_err(error)?;
                        insert.bind((4,format!("folder-{id}").as_str())).map_err(error)?;
                        insert.bind((5,format!("Mapping {id}").as_str())).map_err(error)?;
                        insert.bind((6,i64::from(id != 3))).map_err(error)?;
                        insert.next().map_err(error)?;
                        let policy = StoredPairPolicy {
                            account_owner:Some(owner.clone()),
                            ..Default::default()
                        };
                        sync_config::write_pair_policy(connection,id,&policy)?;
                    }
                    let data = b"Keep the existing synced file across startup and reconnect.\n";
                    std::fs::write(root.join("mapping-1/keep.txt"),data).map_err(error)?;
                    let hash = format!("{:x}",Sha256::digest(data));
                    let mut insert = connection.prepare(concat!(
                        "INSERT OR REPLACE INTO sync_state(",
                        "pair_id,relative_path,local_hash,remote_hash,file_size,",
                        "local_mtime,remote_date,message_id,sync_status)",
                        " VALUES(1,'keep.txt',?,?,?,1,1,42,'synced')"
                    )).map_err(error)?;
                    insert.bind((1,hash.as_str())).map_err(error)?;
                    insert.bind((2,hash.as_str())).map_err(error)?;
                    insert.bind((3,data.len() as i64)).map_err(error)?;
                    insert.next().map_err(error)?;
                    let remote = json!({"1":{"keep.txt":{
                        "relativePath":"keep.txt","hash":hash,"fileSize":data.len(),
                        "modifiedAt":1,"messageId":42
                    }}});
                    std::fs::write(
                        root.join("sync-fixture-remote.json"),
                        serde_json::to_vec(&remote).map_err(error)?
                    ).map_err(error)?;
                    Ok(())
                }).await?;
                Ok(json!(true))
            }
            "sync_start" => {
                let app = self.sync_app()?;
                if let Some(owner) = request["readyOwner"].as_i64() {
                    app.state::<Arc<NativeSyncFixture>>().set_owner(Some(owner));
                    let readiness = &app.state::<TelegramState>().sync_readiness;
                    readiness.mark_ready(readiness.generation(), owner);
                }
                app.state::<SyncEngine>().start().await?;
                let settings =
                    sync_config::load_settings(app.state::<SyncEngine>().db.clone()).await?;
                Ok(json!({"scanner":settings.scanner}))
            }
            "sync_status" => {
                let app = self.sync_app()?;
                app.state::<Arc<NativeSyncFixture>>()
                    .snapshot(app.handle(), request["waitFor"].as_str())
                    .await
            }
            "sync_telegram" => {
                let app = self.sync_app()?;
                let fixture = app.state::<Arc<NativeSyncFixture>>();
                let readiness = &app.state::<TelegramState>().sync_readiness;
                let owner = request["owner"].as_i64();
                fixture.set_owner(owner);
                let Some(owner) = owner else {
                    return Ok(json!({"generation":readiness.invalidate()}));
                };
                let accepted = request["silent"] != true
                    && readiness.mark_ready(readiness.generation(), owner);
                Ok(json!({"accepted":accepted,"generation":readiness.generation()}))
            }
            "sync_ready_reply" => {
                let app = self.sync_app()?;
                let readiness = &app.state::<TelegramState>().sync_readiness;
                let generation = request["generation"]
                    .as_u64()
                    .ok_or("Missing reply generation")?;
                let owner = request["owner"].as_i64().ok_or("Missing reply owner")?;
                Ok(json!({"accepted":readiness.mark_ready(generation,owner)}))
            }
            "sync_wake" => {
                self.sync_app()?.emit("vault-unlocked", ()).map_err(error)?;
                Ok(json!(true))
            }
            "sync_seed_cleanup" => {
                let db = crate::db::init_db_at(&self.root)?;
                sync_config::save_pending_cleanup(
                    db,
                    2,
                    &[sync_config::PendingCleanup {
                        relative_path: "replacement.txt".into(),
                        old_message_id: 41,
                        new_message_id: 42,
                        new_document_identity: None,
                        old_remote_hash: Some("preserve-the-existing-remote-version".into()),
                    }],
                )
                .await?;
                Ok(json!(true))
            }
            "sync_pending_cleanup" => {
                let db = crate::db::init_db_at(&self.root)?;
                serde_json::to_value(sync_config::load_pending_cleanup(db, 2).await?).map_err(error)
            }
            "sync_stop" => {
                self.sync_app()?
                    .state::<SyncEngine>()
                    .shutdown_and_wait()
                    .await?;
                Ok(json!(true))
            }
            _ => Err("Unknown sync lifecycle fixture command".into()),
        }
    }

    pub(super) async fn dispatch_sync(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "sync_seed_pair" => {
                // A mapping row exactly as the application stores it. The local
                // folder is a real directory inside the fixture.
                let local = child(&self.root, text(&request, "folder")?)?;
                std::fs::create_dir_all(&local).map_err(error)?;
                let local_path = local.canonicalize().map_err(error)?;
                let local_path = local_path
                    .to_str()
                    .ok_or("Fixture path is not UTF-8")?
                    .to_string();
                let direction = request["direction"]
                    .as_str()
                    .unwrap_or("bidirectional")
                    .to_string();
                let policy = StoredPairPolicy {
                    account_owner: Some("101".into()),
                    preferences: serde_json::from_value::<sync_engine::policy::SyncPreferences>(
                        request
                            .get("preferences")
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                    )
                    .map_err(error)?
                    .validated()?,
                };
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    let mut insert = connection
                        .prepare("INSERT INTO sync_pairs (local_path, channel_id, folder_key, label, sync_direction, is_active, created_at) VALUES (?, 4242, '4242', NULL, ?, 1, 1)")
                        .map_err(error)?;
                    insert.bind((1, local_path.as_str())).map_err(error)?;
                    insert.bind((2, direction.as_str())).map_err(error)?;
                    insert.next().map_err(error)?;
                    drop(insert);
                    let mut id = connection.prepare("SELECT last_insert_rowid()").map_err(error)?;
                    id.next().map_err(error)?;
                    let id = id.read::<i64, _>(0).map_err(error)?;
                    sync_config::write_pair_policy(connection, id, &policy)?;
                    Ok(json!({"pairId": id}))
                })
                .await
            }
            "sync_set_preferences" => {
                let pair_id = request["pairId"].as_i64().ok_or("Missing pairId")?;
                let policy = StoredPairPolicy {
                    account_owner: Some("101".into()),
                    preferences: serde_json::from_value::<sync_engine::policy::SyncPreferences>(
                        request["preferences"].clone(),
                    )
                    .map_err(error)?
                    .validated()?,
                };
                sync_config::save_pair_policy(crate::db::init_db_at(&self.root)?, pair_id, &policy)
                    .await?;
                Ok(json!(true))
            }
            "sync_cycle" => {
                // Production scanning, baselining and planning against real
                // files and SQLite. Only the list of Telegram file messages is
                // supplied by the journey.
                let pair_id = request["pairId"].as_i64().ok_or("Missing pairId")?;
                let db = crate::db::init_db_at(&self.root)?;
                let pair = sync_config::load_pairs(db.clone(), false)
                    .await?
                    .into_iter()
                    .find(|pair| pair.id == pair_id)
                    .ok_or("Sync mapping was not found")?;
                let mut files: Vec<sync_engine::RemoteFile> =
                    serde_json::from_value(request["remoteFiles"].clone()).map_err(error)?;
                // A protected file is placed by the path inside its envelope,
                // read with the vault exactly as a scan does. The journey
                // supplies the envelope a scan would fetch from Telegram.
                let vault_key = self.crypto.get_current_wrapping_key().ok();
                for (file, described) in files.iter_mut().zip(
                    request["remoteFiles"]
                        .as_array()
                        .ok_or("Missing remoteFiles")?,
                ) {
                    let (Some(envelope), Some(vault_key)) =
                        (described["envelope"].as_str(), vault_key.as_ref())
                    else {
                        continue;
                    };
                    let bytes = tokio::fs::read(child(&self.root, envelope)?)
                        .await
                        .map_err(error)?;
                    let header = EnvelopeHeader::parse(&bytes).map_err(error)?;
                    let metadata = crate::commands::fs::protected_sync_metadata(
                        &bytes[..header.core.header_length as usize],
                        vault_key,
                    )?;
                    file.sync_path = metadata.sync_path;
                    file.plaintext_size = Some(metadata.plaintext_size);
                }
                let mode = match request["scanner"].as_str().unwrap_or("full") {
                    "full" => sync_engine::LocalScanMode::HashEveryFile,
                    "incremental" => sync_engine::LocalScanMode::ReuseRecordedHashes,
                    _ => return Err("Unknown scanner".into()),
                };
                let synced = sync_engine::load_synced_tree(&db, pair_id).await?;
                let remote = sync_engine::build_remote_tree(&files, &synced, &pair.preferences)?;
                let mut prepared =
                    sync_engine::prepare_reconciliation(&db, &pair, mode, synced, remote).await?;
                sync_engine::drop_settled_skips(&mut prepared);
                let summary = json!({
                    "operations": serde_json::to_value(&prepared.operations).map_err(error)?,
                    "conflicts": prepared.conflicts,
                    "hashed": prepared.hashed,
                    "reused": prepared.reused,
                    "baselined": prepared.baselined,
                    "localFiles": prepared.local.len(),
                    "remoteFiles": prepared.remote.len(),
                    "multipart_skipped": prepared.multipart_skipped,
                });
                self.planned_sync = Some((pair_id, prepared));
                Ok(summary)
            }
            "sync_execute" => {
                // Run the prepared plan across the real executor, local
                // staging, atomic publication and state writes.
                let (pair_id, mut plan) = self.planned_sync.take().ok_or("Run sync_cycle first")?;
                let db = crate::db::init_db_at(&self.root)?;
                let pair = sync_config::load_pairs(db.clone(), false)
                    .await?
                    .into_iter()
                    .find(|pair| pair.id == pair_id)
                    .ok_or("Missing pair")?;
                let settings = sync_config::load_settings(db.clone()).await?;
                let app = self.sync_app()?.handle().clone();
                let account = sync_engine::pair_account(&app, &pair)?;
                let operations = std::mem::take(&mut plan.operations);
                let results = on_heap(|| {
                    sync_engine::executor::execute(
                        &app, &db, &pair, &settings, operations, &account,
                    )
                })
                .await;
                let summary = serde_json::to_value(&results).map_err(error)?;
                sync_engine::record_results(&db, pair_id, &plan, results, &Default::default())
                    .await?;
                Ok(summary)
            }
            "sync_cleanup_seed" => {
                let pair = request["pairId"].as_i64().ok_or("Missing pairId")?;
                let old: sync_engine::RemoteFile =
                    serde_json::from_value(request["oldFile"].clone()).map_err(error)?;
                let new: sync_engine::RemoteFile =
                    serde_json::from_value(request["newFile"].clone()).map_err(error)?;
                let old_tree = sync_engine::uploaded_tree(
                    &[("replace.txt".into(), old.message_id)],
                    std::slice::from_ref(&old),
                );
                let proof = crate::upload_publication::PublicationProof {
                    message_id: new.message_id,
                    document_id: new.media_id,
                    stored_size: new.file_size,
                };
                let db = crate::db::init_db_at(&self.root)?;
                sync_config::save_pending_cleanup(
                    db,
                    pair,
                    &[sync_config::PendingCleanup {
                        relative_path: "replace.txt".into(),
                        old_message_id: old.message_id,
                        new_message_id: new.message_id,
                        old_remote_hash: old_tree
                            .get("replace.txt")
                            .map(|entry| entry.hash.clone()),
                        new_document_identity: if request["legacy"] == true {
                            None
                        } else {
                            proof.identity()
                        },
                    }],
                )
                .await?;
                Ok(json!(true))
            }
            "sync_cleanup_run" => {
                let pair = request["pairId"].as_i64().ok_or("Missing pairId")?;
                let files: Vec<sync_engine::RemoteFile> =
                    serde_json::from_value(request["remoteFiles"].clone()).map_err(error)?;
                let db = crate::db::init_db_at(&self.root)?;
                let account = AccountGuard::open(&self.root, None)?;
                let deleted = std::sync::Mutex::new(Vec::new());
                let result = sync_engine::cleanup_with(
                    &db,
                    pair,
                    &account,
                    |_| std::future::ready(Ok(files.clone())),
                    |id| {
                        deleted
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .push(id);
                        std::future::ready(Ok(()))
                    },
                )
                .await;
                Ok(json!({"deleted":deleted.into_inner().map_err(error)?,"error":result.err()}))
            }
            "sync_record" => {
                // Persist the outcome of the planned cycle. The executor's
                // results and the read-back uploaded messages stand in for
                // Telegram; an empty `uploadedFiles` models an engine that
                // stopped before it could verify its uploads.
                let (pair_id, prepared) = self.planned_sync.take().ok_or("Run sync_cycle first")?;
                let db = crate::db::init_db_at(&self.root)?;
                let results: Vec<sync_engine::executor::ExecutionResult> =
                    serde_json::from_value(request["results"].clone()).map_err(error)?;
                let uploads =
                    sync_engine::journal_uploads(&db, pair_id, &prepared.local, &results).await?;
                let uploaded_files: Vec<sync_engine::RemoteFile> = serde_json::from_value(
                    request
                        .get("uploadedFiles")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                )
                .map_err(error)?;
                let uploaded = sync_engine::uploaded_tree(&uploads, &uploaded_files);
                sync_engine::record_results(&db, pair_id, &prepared, results, &uploaded).await?;
                Ok(json!({"journaledUploads": uploads.len(), "verifiedUploads": uploaded.len()}))
            }
            "sync_state" => {
                let pair_id = request["pairId"].as_i64().ok_or("Missing pairId")?;
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, move |connection| {
                    let mut query = connection
                        .prepare("SELECT relative_path, sync_status, message_id, remote_hash, local_mtime, file_size FROM sync_state WHERE pair_id = ? ORDER BY relative_path")
                        .map_err(error)?;
                    query.bind((1, pair_id)).map_err(error)?;
                    let mut rows = Vec::new();
                    while let sqlite::State::Row = query.next().map_err(error)? {
                        rows.push(json!({
                            "path": query.read::<String, _>(0).map_err(error)?,
                            "status": query.read::<String, _>(1).map_err(error)?,
                            "messageId": query.read::<Option<i64>, _>(2).map_err(error)?,
                            "remoteHashRecorded": query.read::<Option<String>, _>(3).map_err(error)?.is_some_and(|hash| hash.starts_with("v2:")),
                            "localMtimeRecorded": query.read::<Option<i64>, _>(4).map_err(error)?.is_some(),
                            "fileSize": query.read::<i64, _>(5).map_err(error)?,
                        }));
                    }
                    Ok(json!(rows))
                })
                .await
            }
            _ => Err("Unknown sync E2E command".into()),
        }
    }
}
