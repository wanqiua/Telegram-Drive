//! Controlled native upload journeys. Business behavior is exercised through
//! the production local uploader, storage policy and cleanup services.
use super::*;
use std::sync::{atomic::AtomicBool, Mutex as StdMutex};

#[derive(Default)]
struct Metrics {
    peak_payload_files: usize,
    peak_payload_bytes: u64,
    observations: Vec<Value>,
    last_receipt: Value,
}

pub(super) struct Journey {
    task: Option<tokio::task::JoinHandle<Result<Value, String>>>,
    monitor: Option<tokio::task::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    metrics: Arc<StdMutex<Metrics>>,
    owner: String,
    key_hex: String,
    source: String,
}
impl Drop for Journey {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(task) = self.monitor.take() {
            task.abort();
        }
    }
}

fn fixture(root: &Path) -> Result<(), String> {
    if std::fs::read(root.join(".native-e2e-fixture")).map_err(error)?
        != b"telegram-drive-synthetic-e2e\n"
    {
        return Err("Expected an isolated native fixture".into());
    }
    Ok(())
}

fn upload_job(root: &Path, request: &Value) -> Result<TransferJob, String> {
    let id = request["transfer"]
        .as_str()
        .unwrap_or("synthetic-split-upload");
    crate::temp_artifacts::validate_transfer_id(id)?;
    let source = child(root, text(request, "source")?)?;
    let source_bytes = std::fs::metadata(&source)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    serde_json::from_value(json!({
        "id":id,"ownerId":request["owner"].as_str().unwrap_or("101"),"direction":"upload","kind":"local_upload",
        "status":"pending","path":source,"url":null,"folderId":request["folder"].as_i64().unwrap_or(9),"messageId":null,
        "filename":request["source"],"savePath":null,"protectionMode":request["protection"].as_str().unwrap_or("standard"),
        "protectMetadata":false,"videoUploadMode":request["videoMode"].as_str().unwrap_or("file"),"videoFilenameCaption":request["filenameCaption"],
        "tempZipPath":null,"progress":0,"transferredBytes":0,"totalBytes":source_bytes,"speedBytesPerSec":0,
        "error":null,"retryAt":null,"queuePosition":0,"revision":1,"createdAt":1,"updatedAt":1,
    })).map_err(error)
}

fn receipt(root: &Path, owner: &str, key_hex: &str) -> Result<Value, String> {
    let owner = owner.parse::<i64>().map_err(error)?;
    let store = Store::open(root, owner)?;
    Ok(store
        .record::<Value>("media-split-v2", &format!("media:{key_hex}"))?
        .unwrap_or(Value::Null))
}

fn payload(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name != crate::media_split_temp::OWNER_FILE && !name.ends_with(".json"))
}

fn fixture_cache(root: &Path, directory: &Path) -> Result<(), String> {
    fixture(root)?;
    let staging = directory.parent().ok_or("Missing fixture staging root")?;
    let staging = crate::media_split_storage::validate_root_at(root, staging)?;
    if directory.canonicalize().map_err(error)?.parent() != Some(staging.as_path()) {
        return Err("Expected a cache inside a private fixture staging root".into());
    }
    Ok(())
}

fn capture(root: &Path, owner: &str, key_hex: &str) -> Result<Value, String> {
    let saved = receipt(root, owner, key_hex)?;
    let stage = match saved["staging_directory"].as_str() {
        Some(path) => PathBuf::from(path),
        None => crate::media_split_storage::config_at(root)?.directory,
    };
    let directory = stage.join(format!("media-split-cache-{}", &key_hex[..32]));
    let mut files = Vec::new();
    let mut bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(&directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.file_type().is_file() || !payload(&path) {
                continue;
            }
            bytes = bytes.saturating_add(metadata.len());
            files.push(json!({"path":path.file_name().and_then(|name| name.to_str()),"size":metadata.len()}));
        }
    }
    let pid = std::fs::read(root.join(".media-split-ffmpeg-pid.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value["pid"].as_u64());
    Ok(
        json!({"receipt":saved,"cache_directory":directory,"remaining_payload_bytes":bytes,"payload_files":files,"ffmpeg_pid":pid}),
    )
}

fn record(metrics: &Arc<StdMutex<Metrics>>, current: &Value) {
    if let Ok(mut metrics) = metrics.lock() {
        metrics.peak_payload_files = metrics
            .peak_payload_files
            .max(current["payload_files"].as_array().map_or(0, Vec::len));
        metrics.peak_payload_bytes = metrics
            .peak_payload_bytes
            .max(current["remaining_payload_bytes"].as_u64().unwrap_or(0));
        if current["receipt"].is_object() {
            metrics.last_receipt = current["receipt"].clone();
        }
        let observation = json!({
            "payload_files":current["payload_files"],
            "payload_bytes":current["remaining_payload_bytes"],
            "uploaded_documents":current["receipt"]["uploaded_docs"].as_array().map(|docs| docs.iter().map(|doc| doc["id"].clone()).collect::<Vec<_>>()),
            "batch_message_ids":current["receipt"]["batch_message_ids"],
            "uncertain_batch":current["receipt"]["uncertain_batch"],
        });
        if metrics.observations.len() < 64 && metrics.observations.last() != Some(&observation) {
            metrics.observations.push(observation);
        }
    }
}

fn with_metrics(mut current: Value, journey: &Journey) -> Value {
    if let Ok(metrics) = journey.metrics.lock() {
        current["peak_payload_files"] = json!(metrics.peak_payload_files);
        current["peak_payload_bytes"] = json!(metrics.peak_payload_bytes);
        if current["finished"] == true {
            current["observations"] = json!(metrics.observations);
        }
        if current["receipt"].is_null() {
            current["receipt"] = metrics.last_receipt.clone();
        }
    }
    current["key_hex"] = json!(journey.key_hex);
    current["source"] = json!(journey.source);
    current["remote_held"] = json!(split_remote::upload_held());
    current
}

impl Driver {
    pub(super) async fn split_upload_start(&mut self, request: Value) -> Result<Value, String> {
        fixture(&self.root)?;
        let job = upload_job(&self.root, &request)?;
        let id = job.id.clone();
        if self.split_uploads.contains_key(&id) {
            return Err("A split upload with this ID is already running".into());
        }
        let owner = job.owner_id.as_deref().unwrap_or("101").to_string();
        let account = AccountGuard::open(&self.root, Some(&owner))?;
        let key_hex = crate::media_split::cache_key_for_job(&self.root, account.owner, &job)?
            .ok_or("Not a split upload task")?;
        let app = self.sync_app()?.handle().clone();
        let root = self.root.clone();
        let upload_root = root.clone();
        let source = text(&request, "source")?.to_string();
        let task = tokio::spawn(on_heap(move || async move {
            split_remote::upload_entry(&upload_root, &app, &request).await
        }));
        let metrics = Arc::new(StdMutex::new(Metrics::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (monitor_metrics, monitor_stop, monitor_owner, monitor_key) = (
            metrics.clone(),
            stop.clone(),
            owner.clone(),
            key_hex.clone(),
        );
        let monitor = tokio::spawn(async move {
            while !monitor_stop.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok(current) = capture(&root, &monitor_owner, &monitor_key) {
                    record(&monitor_metrics, &current);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        self.split_uploads.insert(
            id,
            Journey {
                task: Some(task),
                monitor: Some(monitor),
                metrics,
                stop,
                owner,
                key_hex,
                source,
            },
        );
        Ok(json!(true))
    }

    pub(super) async fn split_upload_status(&mut self, request: Value) -> Result<Value, String> {
        let id = text(&request, "transfer")?;
        if let Some(journey) = self.split_uploads.get(id) {
            let mut current = capture(&self.root, &journey.owner, &journey.key_hex)?;
            record(&journey.metrics, &current);
            current["finished"] =
                json!(journey.task.as_ref().is_none_or(|task| task.is_finished()));
            return Ok(with_metrics(current, journey));
        }
        self.split_upload_history
            .get(id)
            .cloned()
            .ok_or_else(|| "No split upload with this ID".to_owned())
    }

    pub(super) async fn split_upload_finish(&mut self, request: Value) -> Result<Value, String> {
        let id = text(&request, "transfer")?.to_string();
        let mut journey = self
            .split_uploads
            .remove(&id)
            .ok_or("No split upload with this ID")?;
        let result = journey
            .task
            .take()
            .ok_or("Split upload task missing")?
            .await
            .map_err(error)?;
        journey
            .stop
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(monitor) = journey.monitor.take() {
            monitor.await.map_err(error)?;
        }
        let mut current = capture(&self.root, &journey.owner, &journey.key_hex)?;
        record(&journey.metrics, &current);
        match result {
            Ok(value) => {
                current["result"] = value;
                current["error"] = Value::Null;
            }
            Err(reason) => {
                current["result"] = Value::Null;
                current["error"] = json!(reason);
            }
        }
        current["finished"] = json!(true);
        let current = with_metrics(current, &journey);
        self.split_upload_history.insert(id, current.clone());
        Ok(current)
    }

    pub(super) async fn split_upload_cancel(&mut self, request: Value) -> Result<Value, String> {
        let id = text(&request, "transfer")?;
        if !self.split_uploads.contains_key(id) {
            return Err("No split upload with this ID".into());
        }
        let app = self.sync_app()?.handle().clone();
        crate::commands::fs::cancel_running_transfer(id.to_owned(), app.state())
            .await
            .map(|value| json!(value))
    }

    pub(super) async fn finish_split_uploads(&mut self) {
        let ids: Vec<_> = self.split_uploads.keys().cloned().collect();
        for id in ids {
            let _ = self.split_upload_cancel(json!({"transfer":id})).await;
            let _ = self.split_upload_finish(json!({"transfer":id})).await;
        }
    }

    pub(super) async fn split_lifecycle(&mut self, request: Value) -> Result<Value, String> {
        fixture(&self.root)?;
        let owner = request["owner"].as_str().unwrap_or("101");
        let account = AccountGuard::open(&self.root, Some(owner))?;
        match text(&request, "operation")? {
            "storage_get" => {
                serde_json::to_value(crate::media_split_storage::config_at(&self.root)?)
                    .map_err(error)
            }
            "known_roots" => {
                serde_json::to_value(crate::media_split_storage::known_roots(&self.root)?)
                    .map_err(error)
            }
            "storage_set" => {
                let directory = request["directory"]
                    .as_str()
                    .map(|name| {
                        let path = Path::new(name);
                        if !path.is_absolute() {
                            return child(&self.root, name);
                        }
                        let parent = self.root.parent().ok_or("Missing fixture parent")?;
                        fixture(parent)?;
                        let canonical = path.canonicalize().map_err(error)?;
                        if !canonical.starts_with(parent.canonicalize().map_err(error)?) {
                            return Err("Expected a directory inside the isolated fixture".into());
                        }
                        Ok(canonical)
                    })
                    .transpose()?;
                serde_json::to_value(crate::media_split_storage::set_at(
                    &self.root,
                    &account,
                    directory,
                    request["maxCacheGb"].as_u64().unwrap_or(4),
                    request["reserveGb"].as_u64().unwrap_or(1),
                )?)
                .map_err(error)
            }
            "slow" => {
                let path = self.root.join(".media-split-slow-source");
                if request["enabled"] == true {
                    std::fs::write(path, b"real-ffmpeg-input-pacing\n").map_err(error)?;
                } else {
                    match std::fs::remove_file(path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.to_string()),
                    }
                }
                Ok(json!(true))
            }
            "sweep" => {
                let root = crate::media_split_storage::validate_root_at(
                    &self.root,
                    Path::new(text(&request, "directory")?),
                )?;
                crate::temp_artifacts::sweep_stale_staging_in(&root, Duration::ZERO);
                Ok(json!(true))
            }
            "remote_hold" => {
                split_remote::hold_upload(
                    request["at"].as_u64().ok_or("Missing upload ordinal")? as usize
                )?;
                Ok(json!(true))
            }
            "remote_release" => {
                split_remote::release_upload()?;
                Ok(json!(true))
            }
            "receipt" => {
                let key = text(&request, "keyHex")?;
                if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err("Invalid fixture receipt key".into());
                }
                let store = Store::open(&self.root, account.owner)?;
                if let Some(value) = request.get("value") {
                    account.commit(|| {
                        store.put_record("media-split-v2", &format!("media:{key}"), value)
                    })?;
                }
                receipt(&self.root, owner, key)
            }
            "discard_payloads" => {
                let report = self
                    .split_upload_history
                    .get(text(&request, "transfer")?)
                    .ok_or("The split upload must be finished before fixture eviction")?;
                let directory = PathBuf::from(
                    report["cache_directory"]
                        .as_str()
                        .ok_or("Missing cache directory")?,
                );
                if !directory.exists() {
                    return Ok(json!(0));
                }
                fixture_cache(&self.root, &directory)?;
                let mut removed = 0usize;
                for entry in std::fs::read_dir(&directory).map_err(error)? {
                    let entry = entry.map_err(error)?;
                    let path = entry.path();
                    if std::fs::symlink_metadata(&path)
                        .map_err(error)?
                        .file_type()
                        .is_file()
                        && payload(&path)
                    {
                        std::fs::remove_file(path).map_err(error)?;
                        removed += 1;
                    }
                }
                Ok(json!(removed))
            }
            "maintenance" => serde_json::to_value(
                crate::media_split_temp::maintenance_at(&self.root, &account).await?,
            )
            .map_err(error),
            "task_remove" | "task_clear" => {
                let app = self.sync_app()?.handle().clone();
                if app
                    .try_state::<Arc<crate::transfer_engine::TransferEngine>>()
                    .is_none()
                {
                    app.manage(crate::transfer_engine::TransferEngine::initialize_at(
                        app.clone(),
                        self.root.clone(),
                    )?);
                }
                if text(&request, "operation")? == "task_remove" {
                    crate::transfer_engine::cmd_transfer_remove(
                        text(&request, "transfer")?.to_string(),
                        Some(owner.to_owned()),
                        app.state(),
                    )
                    .await
                    .map(|removed| json!(removed))
                } else {
                    crate::transfer_engine::cmd_transfer_clear_terminal(
                        TransferDirection::Upload,
                        Some(owner.to_owned()),
                        true,
                        app.state(),
                    )
                    .await
                    .map(|ids| json!(ids))
                }
            }
            "finish_cleanup" => {
                let key = text(&request, "keyHex")?;
                let directory = PathBuf::from(text(&request, "directory")?);
                fixture_cache(&self.root, &directory)?;
                let _lease = crate::media_split_temp::acquire_lease(&self.root, key)?;
                let safe = crate::media_split::can_regenerate_cache_at(&account, key, &directory)?;
                serde_json::to_value(
                    crate::media_split_temp::finish_upload_at(
                        &self.root, &account, &directory, key, safe,
                    )
                    .await?,
                )
                .map_err(error)
            }
            _ => Err("Unknown split lifecycle fixture operation".into()),
        }
    }
}
