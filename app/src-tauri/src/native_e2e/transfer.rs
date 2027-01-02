//! Transfer and native video journeys through the child-process protocol.
use super::*;

impl Driver {
    pub(super) async fn dispatch_transfers(&mut self, request: Value) -> Result<Value, String> {
        match text(&request, "command")? {
            "video_upload_prepare" | "video_upload_start" => {
                if self.video_upload.is_some() {
                    return Err("A video upload is already running".into());
                }
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                account.validate()?;
                let source = child(&self.root, text(&request, "source")?)?;
                let name = text(&request, "source")?.to_string();
                let mode = text(&request, "mode")? == "media";
                let filename_caption = request["filenameCaption"].as_bool();
                // Only the fixture root or a single child directory can be exposed as resources.
                let resource = match request["fixtureResourceName"].as_str() {
                    Some(name) => {
                        if !matches!(
                            Path::new(name).components().next(),
                            Some(std::path::Component::Normal(_))
                        ) {
                            return Err("Expected a fixture resource directory name".into());
                        }
                        Some(child(&self.root, name)?)
                    }
                    None => (request["fixtureResource"] == true).then(|| self.root.clone()),
                };
                let transport = Arc::new(FixtureVideoUploadTransport {
                    root: self.root.clone(),
                    block_thumbnail: request["blockThumbnail"] == true,
                    block_main_upload: request["blockMainUpload"] == true,
                    fail_thumbnail: request["failThumbnail"] == true,
                    fail_publish: request["failPublish"] == true,
                    release: tokio::sync::Notify::new(),
                    thumbnail_requests: AtomicU64::new(0),
                    preparation_completed: std::sync::atomic::AtomicBool::new(false),
                    main_upload_requests: AtomicU64::new(0),
                    send_attempts: AtomicU64::new(0),
                    capture: std::sync::Mutex::new(Value::Null),
                });
                let (cancel_tx, mut cancel) = tokio::sync::oneshot::channel();
                let network = self.network.clone();
                let bandwidth = self.bandwidth.clone();
                let boundary = transport.clone();
                let task = tokio::spawn(async move {
                    let result = async {
                        let Some(video) = crate::desktop_video_upload::prepare_for_account(
                            crate::desktop_video_upload::VideoSource {
                                path: source.to_str().ok_or("Invalid source path")?,
                                upload_name: &name,
                                media_mode: mode,
                                mime_type: "video/mp4",
                            },
                            resource,
                            crate::desktop_video_upload::VideoUploadContext {
                                account: &account,
                                bandwidth: bandwidth.clone(),
                                cancel: &mut cancel,
                            },
                        )
                        .await?
                        else {
                            return Ok(json!({"video":false}));
                        };
                        boundary
                            .preparation_completed
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        // Hold the controlled main Telegram upload boundary after
                        // production preparation has admitted its preview. No file
                        // part handle or publication exists until that boundary returns.
                        boundary.main_upload_requests.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                        if boundary.block_main_upload {
                            tokio::select! {
                                biased;
                                _ = &mut cancel => return Err("Transfer cancelled".into()),
                                result = async {loop {
                                    account.validate()?;
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                } #[allow(unreachable_code)] Ok::<(),String>(())} => {result?; unreachable!()},
                                _ = boundary.release.notified() => {},
                            }
                        }
                        let length = std::fs::metadata(&source).map_err(error)?.len();
                        // File-part upload is a controlled external boundary; the
                        // main payload need not be transferred again to inspect publication.
                        let raw: grammers_tl_types::enums::InputFile = if length > 10 * 1024 * 1024
                        {
                            grammers_tl_types::types::InputFileBig {
                                id: 101,
                                parts: i32::try_from(length.div_ceil(512 * 1024)).map_err(error)?,
                                name: name.clone(),
                            }
                            .into()
                        } else {
                            grammers_tl_types::types::InputFile {
                                id: 101,
                                parts: 1,
                                name: name.clone(),
                                md5_checksum: "controlled-telegram-part".into(),
                            }
                            .into()
                        };
                        let receipt = crate::desktop_video_upload::publish(
                            &video,
                            grammers_client::types::media::Uploaded::from_raw(raw),
                            crate::desktop_video_upload::caption(&name, filename_caption),
                            boundary.as_ref(),
                            crate::desktop_video_upload::VideoUploadContext {
                                account: &account,
                                bandwidth: bandwidth.clone(),
                                cancel: &mut cancel,
                            },
                            network.clone(),
                        )
                        .await?;
                        Ok::<_, String>(json!({"video":true,"receipt":receipt}))
                    }
                    .await;
                    let mut capture = boundary.capture.lock().map_err(error)?.clone();
                    if capture.is_null() {
                        capture = json!({});
                    }
                    capture["result"] = match result {
                        Ok(value) => value,
                        Err(error) => json!({"error":error}),
                    };
                    capture["preparationCompleted"] = json!(boundary
                        .preparation_completed
                        .load(std::sync::atomic::Ordering::SeqCst));
                    capture["mainUploadRequests"] = json!(boundary
                        .main_upload_requests
                        .load(std::sync::atomic::Ordering::SeqCst));
                    capture["thumbnailRequests"] = json!(boundary
                        .thumbnail_requests
                        .load(std::sync::atomic::Ordering::SeqCst));
                    capture["sendAttempts"] = json!(boundary
                        .send_attempts
                        .load(std::sync::atomic::Ordering::SeqCst));
                    capture["thumbnail"] =
                        if boundary.root.join("video-upload-thumbnail.jpg").exists() {
                            json!("video-upload-thumbnail.jpg")
                        } else {
                            Value::Null
                        };
                    capture["upBytes"] = json!(bandwidth.checked_stats()?.up_bytes);
                    capture["pacerPending"] = json!(network.pacer.pending());
                    // Fixture-only diagnostics retain the production child-process
                    // outcome and timing when preparation fails before publication.
                    capture["processes"] = json!(crate::process_budget::observations());
                    Ok(capture)
                });
                self.video_upload = Some(FixtureVideoUploadJourney {
                    transport,
                    cancel: Some(cancel_tx),
                    task,
                });
                if text(&request, "command")? == "video_upload_start" {
                    Ok(json!(true))
                } else {
                    self.finish_video_upload().await
                }
            }
            "video_upload_observe" => {
                let journey = self
                    .video_upload
                    .as_ref()
                    .ok_or("No video upload is running")?;
                Ok(
                    json!({"thumbnailRequests":journey.transport.thumbnail_requests.load(std::sync::atomic::Ordering::SeqCst),
                    "mainUploadRequests":journey.transport.main_upload_requests.load(std::sync::atomic::Ordering::SeqCst),
                    "preparationCompleted":journey.transport.preparation_completed.load(std::sync::atomic::Ordering::SeqCst),
                    "sendAttempts":journey.transport.send_attempts.load(std::sync::atomic::Ordering::SeqCst),
                    "finished":journey.task.is_finished(),"upBytes":self.bandwidth.checked_stats()?.up_bytes,
                    "processes":crate::process_budget::observations()}),
                )
            }
            "video_upload_release" => {
                self.video_upload
                    .as_ref()
                    .ok_or("No video upload is running")?
                    .transport
                    .release
                    .notify_one();
                Ok(json!(true))
            }
            "video_upload_cancel" => {
                if let Some(sender) = self
                    .video_upload
                    .as_mut()
                    .ok_or("No video upload is running")?
                    .cancel
                    .take()
                {
                    let _ = sender.send(());
                }
                Ok(json!(true))
            }
            "video_upload_finish" => self.finish_video_upload().await,
            "upload_resumable" => self.upload_resumable(&request).await,
            "upload_session" => {
                let resumable = self.resumable(&request).await?;
                Ok(match resumable.session().await? {
                    Some(session) => json!({
                        "fileId": session.file_id,
                        "totalParts": session.total_parts,
                        "completedParts": session.completed_parts,
                        "remoteName": session.remote_name,
                        "protected": session.envelope_header.is_some(),
                    }),
                    None => Value::Null,
                })
            }
            "upload_assemble" => {
                // Join the stored parts in order, as Telegram does when the
                // file is attached to a message.
                let directory = child(&self.root, text(&request, "sink")?)?;
                let file_id = request["fileId"].as_i64().ok_or("Missing fileId")?;
                let total_parts = request["totalParts"].as_i64().ok_or("Missing totalParts")?;
                let mut assembled = Vec::new();
                for part in 0..total_parts {
                    assembled.extend(
                        tokio::fs::read(directory.join(format!("{file_id}-{part}.part")))
                            .await
                            .map_err(|_| format!("Part {part} was never stored"))?,
                    );
                }
                let bytes = assembled.len();
                tokio::fs::write(
                    child(&self.root, text(&request, "destination")?)?,
                    assembled,
                )
                .await
                .map_err(error)?;
                Ok(json!({"bytes": bytes}))
            }
            "publish_download" => {
                let source = child(&self.root, text(&request, "source")?)?;
                let destination = child(&self.root, text(&request, "destination")?)?;
                let policy = serde_json::from_value(request["policy"].clone()).map_err(error)?;
                let result = download_destination::publish_download_file(
                    source,
                    destination,
                    policy,
                    self.guard.clone(),
                )
                .await?;
                serde_json::to_value(result).map_err(error)
            }
            "save_transfer" => {
                let (store, _) =
                    crate::transfer_engine::TransferStore::open(&self.root.join("transfers.db"))?;
                let job = serde_json::from_value(request["job"].clone()).map_err(error)?;
                store.upsert(&job).await?;
                Ok(json!(true))
            }
            "transfers" => {
                let (_, jobs) =
                    crate::transfer_engine::TransferStore::open(&self.root.join("transfers.db"))?;
                serde_json::to_value(jobs).map_err(error)
            }
            "fail_transfer" => {
                // The engine's own failure policy applied to a stored job, as
                // it is when a running transfer returns an error.
                let (store, jobs) =
                    crate::transfer_engine::TransferStore::open(&self.root.join("transfers.db"))?;
                let id = text(&request, "id")?;
                let mut job = jobs
                    .into_iter()
                    .find(|job| job.id == id)
                    .ok_or("Transfer was not found")?;
                let now = request["now"].as_i64().ok_or("Missing now")?;
                crate::transfer_engine::apply_failure(
                    &mut job,
                    text(&request, "error")?.to_string(),
                    now,
                );
                job.revision = job.revision.saturating_add(1);
                store.upsert(&job).await?;
                // What a part of the application waiting on this transfer
                // would be told now.
                let supervision = match crate::transfer_engine::supervised_outcome(&job) {
                    None => json!("working"),
                    Some(Ok(())) => json!("completed"),
                    Some(Err(reason)) => json!({"stopped": reason}),
                };
                let mut reply = serde_json::to_value(job).map_err(error)?;
                reply["supervision"] = supervision;
                Ok(reply)
            }
            "remove_transfer" => {
                let (store, _) =
                    crate::transfer_engine::TransferStore::open(&self.root.join("transfers.db"))?;
                store
                    .delete_many(&[text(&request, "id")?.to_string()])
                    .await?;
                Ok(json!(true))
            }
            "retry_failed_upload" => {
                let account = if request["capturedAccount"].as_bool().unwrap_or(false) {
                    self.guard.clone().ok_or("No captured account")?
                } else {
                    AccountGuard::open(&self.root, Some(text(&request, "owner")?))?
                };
                let id = text(&request, "id")?;
                let state = self.transfer_retry()?;
                let result = crate::transfer_engine::retry_failed_upload(
                    &state.store,
                    &mut state.jobs,
                    &mut state.pending,
                    &mut state.prompt_tokens,
                    &account,
                    id,
                    request["promptToken"].as_u64(),
                )
                .await?;
                Ok(
                    json!({"job":result.job,"retried":result.retried,"hasPromptToken":state.prompt_tokens.contains_key(id)}),
                )
            }
            "claim_transfer_jobs" => {
                let account = AccountGuard::open(&self.root, None)?;
                let state = self.transfer_retry()?;
                let jobs = crate::transfer_engine::claim_ready_jobs(
                    &state.store,
                    &mut state.jobs,
                    &mut state.active,
                    &account,
                    state.limits,
                    request["online"].as_bool().unwrap_or(true),
                )
                .await;
                Ok(json!(jobs
                    .into_iter()
                    .filter(|job| state.active.contains_key(&job.id))
                    .map(|job| job.id)
                    .collect::<Vec<_>>()))
            }
            "fixture_transfer_limits" => {
                let state = self.transfer_retry()?;
                state.limits.update(
                    request["uploads"].as_u64().ok_or("missing uploads")? as usize,
                    request["downloads"].as_u64().ok_or("missing downloads")? as usize,
                    request["strict"].as_bool(),
                );
                Ok(json!(true))
            }
            "transfer_activity" => {
                let account = AccountGuard::open(&self.root, Some(text(&request, "owner")?))?;
                let state = self.transfer_retry()?;
                serde_json::to_value(crate::transfer_engine::activity_for_account(
                    &account,
                    &state.jobs,
                )?)
                .map_err(error)
            }
            "transfer_retry_snapshot" => {
                let id = text(&request, "id")?;
                let state = self.transfer_retry()?;
                let job = state.jobs.get(id).ok_or("Transfer was not found")?;
                Ok(json!({"job":job,"hasPromptToken":state.prompt_tokens.contains_key(id)}))
            }
            "fixture_publish_upload" => Box::pin(upload_order::publish(self, &request)).await,
            "fixture_recover_scheduled" => upload_order::recover(self, &request).await,
            "fixture_finish_upload" => upload_order::finish(self, &request).await,
            "record_transfer_result" => {
                // The controlled Telegram boundary supplies a finished result;
                // production SQLite checkpoint/recovery behavior remains real.
                let mut job: TransferJob =
                    serde_json::from_value(request["job"].clone()).map_err(error)?;
                if let Some(receipt) = request["transportResponse"].as_str() {
                    job.apply_success(receipt);
                }
                let state = self.transfer_retry()?;
                state.active.remove(&job.id);
                let result = crate::transfer_engine::commit_result(
                    &state.store,
                    &mut state.jobs,
                    &mut state.pending,
                    job,
                )
                .await;
                serde_json::to_value(result).map_err(error)
            }
            _ => Err("Unknown transfers E2E command".into()),
        }
    }
}
