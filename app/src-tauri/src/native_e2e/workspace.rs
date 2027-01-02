//! Workspace connection, paging and account journeys through production storage.
use super::*;

impl Driver {
    pub(super) async fn dispatch_workspace(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "workspace_suspend" => {
                crate::workspace::suspend();
                Ok(json!(true))
            }
            "workspace_resume" => {
                crate::workspace::resume();
                Ok(json!(true))
            }
            "workspace_seed_files" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let store = Store::open(&self.root, account.owner)?;
                let files: Vec<crate::models::FileMetadata> = serde_json::from_value(request["files"].clone()).map_err(error)?;
                for file in files { account.validate()?; store.remember_local_file(&file)?; }
                if let Some(hidden) = request["hidden"].as_array() {
                    for key in hidden {
                        let key = key.as_str().ok_or("Invalid hidden key")?;
                        store.put_record("removal", key, &json!({"key":key,"status":"pending"}))?;
                    }
                }
                if let Some(tagged) = request["tagged"].as_str() { store.tag(&[tagged.into()], "page-tag", true)?; }
                account.validate()?;
                Ok(json!(true))
            }
            "workspace_page" => {
                let page = crate::workspace::read_page_at(
                    &self.root,
                    text(&request, "owner")?,
                    request["cursor"].as_str().map(str::to_string),
                    request["limit"].as_u64().unwrap_or(256) as usize,
                )?;
                serde_json::to_value(page).map_err(error)
            }
            "workspace_marker" => {
                let root = if let Some(name) = request["root"].as_str() { child(&self.root, name)? } else { self.root.clone() };
                let store = Store::open(&root, request["owner"].as_i64().ok_or("Missing owner")?)?;
                if request["create"].as_bool().unwrap_or(false) {
                    store.db.execute("CREATE TEMP TABLE connection_marker(value TEXT); INSERT INTO connection_marker VALUES('lease')").map_err(error)?;
                    Ok(json!(true))
                } else {
                    let mut query = store.db.prepare("SELECT value FROM connection_marker").map_err(error)?;
                    query.next().map_err(error)?;
                    Ok(json!(query.read::<String,_>(0).map_err(error)?))
                }
            }
            "workspace_tx_start" => {
                if self.store_task.is_some() { return Err("Transaction already running".into()); }
                let root = self.root.clone();
                let (ready_send, ready) = tokio::sync::oneshot::channel();
                let (resume, continued) = std::sync::mpsc::channel();
                let fail = request["fail"].as_bool().unwrap_or(false);
                let metadata = request["metadata"].as_bool().unwrap_or(false);
                self.store_continue = Some(resume);
                self.store_task = Some(tokio::task::spawn_blocking(move || {
                    let store = Store::open(&root, 101)?;
                    store.transaction(|| {
                        if metadata { store.put_record("favorite", "42:1", &true)?; }
                        else { store.put_record("lease-test", "first", &1)?; }
                        let _ = ready_send.send(());
                        continued.recv().map_err(error)?;
                        if fail { return Err("Transaction interrupted".into()); }
                        store.put_record("lease-test", "second", &2)
                    })
                }));
                ready.await.map_err(error)?;
                Ok(json!(true))
            }
            "workspace_tx_read" => {
                let store = Store::open(&self.root, 101)?;
                Ok(json!([store.record::<u64>("lease-test", "first")?, store.record::<u64>("lease-test", "second")?]))
            }
            "workspace_tx_finish" => {
                self.store_continue.take().ok_or("No transaction")?.send(()).map_err(error)?;
                self.store_task.take().ok_or("No transaction")?.await.map_err(error)??;
                Ok(json!(true))
            }
            "database_mode" => {
                crate::db::with_connection(crate::db::init_db_at(&self.root)?, |connection| {
                    let mut mode = connection.prepare("PRAGMA journal_mode").map_err(error)?;
                    mode.next().map_err(error)?;
                    let mut busy = connection.prepare("PRAGMA busy_timeout").map_err(error)?;
                    busy.next().map_err(error)?;
                    Ok(json!({"journal":mode.read::<String,_>(0).map_err(error)?, "busyMs":busy.read::<i64,_>(0).map_err(error)?}))
                }).await
            }
            "database" => {
                let db = crate::db::init_db_at(&self.root)?;
                crate::db::with_connection(db, |connection| {
                    let mut query = connection
                        .prepare("SELECT MAX(version) FROM app_schema_migrations")
                        .map_err(error)?;
                    query.next().map_err(error)?;
                    Ok(json!({"version": query.read::<i64,_>(0).map_err(error)?}))
                })
                .await
            }
            "account_validation_status" => {
                let counts = crate::workspace::test_account_validation_counts();
                let profiles = crate::profiles::test_profile_binding_counts(&self.root);
                Ok(json!({
                    "fallbackReads":counts.0,"validations":counts.1,
                    "profileFallbackReads":profiles.0,"profileBound":profiles.1,
                }))
            },
            "qr_sign_in" | "password_challenge_start" => {
                let session = crate::workspace::open_session(&self.root).map_err(error)?;
                crate::workspace::register_session(&self.root, &session)?;
                // The fixture never starts a network runner.
                let pool = grammers_mtsender::SenderPool::new(session.clone(), 1);
                let app = self.sync_app()?;
                let state = app.state::<TelegramState>();
                *state.client.lock().await = Some(grammers_client::Client::new(&pool));
                *state.session.lock().await = Some(session.clone());
                let (attempt, _) = crate::commands::auth::replace_auth_attempt(&state).await;
                if request["command"] == "qr_sign_in" {
                    // Close the unused runner. Optional updates.getState fails
                    // immediately as on a disconnect, without network traffic.
                    drop(pool);
                    return fixture_qr_sign_in(app, &session, attempt, text(&request, "outcome")?).await;
                }
                *state.password_token.lock().await = Some(crate::commands::auth::PasswordChallenge::new(
                    state.sync_readiness.generation(), attempt, fixture_password_challenge("first"),
                ));
                Ok(Value::Null)
            }
            "password_challenge_submit" => {
                let outcome = text(&request, "outcome")?;
                let app = self.sync_app()?;
                let state = app.state::<TelegramState>();
                let result = crate::commands::auth::submit_two_step_password(
                    None,
                    &state,
                    async |_, token| {
                        if outcome == "accept_renewed" && token.hint() == Some("renewed") {
                            Ok(grammers_client::types::User::from_raw(
                                grammers_tl_types::types::UserEmpty { id: 101 }.into(),
                            ))
                        } else {
                            Err(grammers_client::SignInError::InvalidPassword)
                        }
                    },
                    async |_| {
                        if outcome == "cancel_during_renewal" {
                            crate::commands::cmd_auth_cancel_code(app.state()).await?;
                        }
                        Ok(fixture_password_challenge("renewed"))
                    },
                )
                .await?;
                serde_json::to_value(result).map_err(error)
            }
            "seed_account" => {
                let owner = request["owner"]
                    .as_i64()
                    .filter(|value| *value > 0)
                    .ok_or("Invalid fixture owner")?;
                let root=if let Some(root)=request["root"].as_str() {child(&self.root,root)?} else {self.profile_root(&request)?};
                if let Ok(previous) = crate::workspace::current_owner(&root) {
                    if previous != owner { crate::external_files::invalidate_account(&root, previous)?; }
                }
                let path = root.join("telegram.session");
                let staged = root.join(format!(".fixture-session-{}.sqlite", uuid::Uuid::new_v4()));
                let prepared = (|| {
                    // Populate a new synthetic login privately; owner guards
                    // can keep reading the previous account until replacement.
                    let session = SqliteSession::open(&staged).map_err(error)?;
                    session.cache_peer(&PeerInfo::User {id:owner,auth:None,bot:Some(false),is_self:Some(true)});
                    drop(session);
                    crate::workspace::with_fixture_session_file_replacement(|| {
                        crate::desktop_preferences::atomic_replace(&staged,&path)
                    }).map_err(error)?;
                    // Fence any registered old session before reporting the new owner.
                    let session=crate::workspace::open_session(&root).map_err(error)?;
                    crate::workspace::register_session(&root,&session)?;
                    Ok::<(),String>(())
                })();
                if prepared.is_err() {let _ = std::fs::remove_file(&staged);}
                prepared?;
                Ok(json!({"owner": crate::workspace::current_owner(&root)?}))
            }
            "capture_account" => {
                self.guard = Some(AccountGuard::open(&self.root, request["owner"].as_str())?);
                Ok(json!({"owner": self.guard.as_ref().unwrap().owner}))
            }
            "validate_account" => {
                self.guard
                    .as_ref()
                    .ok_or("No captured account")?
                    .validate()?;
                Ok(json!(true))
            }
            "save_collection" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let store = Store::open(&self.root, account.owner)?;
                store.save_collection(
                    &serde_json::from_value(request["collection"].clone()).map_err(error)?,
                )?;
                account.validate()?;
                serde_json::to_value(store.snapshot()?).map_err(error)
            }
            "workspace" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let snapshot = Store::open(&self.root, account.owner)?.snapshot()?;
                account.validate()?;
                serde_json::to_value(snapshot).map_err(error)
            }
            _ => Err("Unknown workspace E2E command".into()),
        }
    }
}
