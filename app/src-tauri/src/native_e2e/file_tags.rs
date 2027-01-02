//! Production tag-read commands through the native process and real SQLite.
//! Only synthetic remote indexing, the private data root and an explicit read
//! gate are controlled; this module is absent from normal application builds.
use super::{error, text};
use crate::workspace::{store::Store, AccountGuard};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::{c_int, c_uint, c_void, CStr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Listener, Manager};

struct TagEvents(Arc<Mutex<Vec<Value>>>);
fn resident_bytes() -> Option<u64> {
    let mut system = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    system.refresh_process(pid);
    system.process(pid).map(|process| process.memory())
}
fn events(app: &tauri::AppHandle) -> Result<Value, String> {
    let state = app.state::<TagEvents>();
    let mut events = state.0.lock().map_err(error)?;
    Ok(json!(std::mem::take(&mut *events)))
}
async fn list_inventory(root: &Path, app: &tauri::AppHandle, owner: &str) -> Result<Value, String> {
    let account = AccountGuard::open(root, Some(owner))?;
    let reply = crate::workspace::with_operation_account(
        &account,
        crate::commands::cmd_get_files(
            Some(9),
            Some(uuid::Uuid::new_v4().to_string()),
            Some(true),
            Some(owner.into()),
            app.clone(),
            app.state(),
            app.state(),
        ),
    )
    .await?;
    serde_json::to_value(reply).map_err(error)
}

type Counters = HashMap<PathBuf, Arc<AtomicU64>>;
static OBSERVATIONS: LazyLock<Mutex<Counters>> = LazyLock::new(|| Mutex::new(HashMap::new()));

struct Observation {
    root: PathBuf,
    selects: Arc<AtomicU64>,
}
impl Observation {
    fn begin(root: &Path, owner: &str) -> Result<Self, String> {
        let root = root.join("workspace").join(owner);
        let root = root.canonicalize().unwrap_or(root);
        let selects = Arc::new(AtomicU64::new(0));
        let mut observations = OBSERVATIONS.lock().map_err(error)?;
        if observations.contains_key(&root) {
            return Err("Tag-read observation already active".into());
        }
        observations.insert(root.clone(), selects.clone());
        Ok(Self { root, selects })
    }
}
impl Drop for Observation {
    fn drop(&mut self) {
        if let Ok(mut observations) = OBSERVATIONS.lock() {
            observations.remove(&self.root);
        }
    }
}

/// The lease removes its callback before pooling or closing the connection.
/// The Arc keeps the callback context alive for exactly that lease lifetime.
pub(crate) struct SelectTrace {
    connection: usize,
    _selects: Arc<AtomicU64>,
}
impl Drop for SelectTrace {
    fn drop(&mut self) {
        // SAFETY: ConnectionLease drops this guard before releasing its live
        // connection, and no SQLite operation races the exclusive lease.
        unsafe {
            sqlite::ffi::sqlite3_trace_v2(
                self.connection as *mut sqlite::ffi::sqlite3,
                0,
                None,
                std::ptr::null_mut(),
            );
        }
    }
}
unsafe extern "C" fn trace_select(
    event: c_uint,
    context: *mut c_void,
    _statement: *mut c_void,
    sql: *mut c_void,
) -> c_int {
    if event != sqlite::ffi::SQLITE_TRACE_STMT as c_uint || context.is_null() || sql.is_null() {
        return 0;
    }
    // SAFETY: SQLite supplies a NUL-terminated SQL string for STMT events;
    // SelectTrace owns the AtomicU64 until it unregisters this callback.
    let sql = unsafe { CStr::from_ptr(sql.cast()) }.to_string_lossy();
    let sql = sql.trim_start().to_ascii_lowercase();
    if (sql.starts_with("select") || sql.starts_with("with"))
        && [
            "workspace_files",
            "workspace_tags",
            "workspace_records",
            "workspace_membership",
        ]
        .iter()
        .any(|table| sql.contains(table))
    {
        unsafe { &*context.cast::<AtomicU64>() }.fetch_add(1, Ordering::SeqCst);
    }
    0
}

pub(crate) fn observe(
    connection: &sqlite::Connection,
    root: &Path,
) -> Result<Option<SelectTrace>, String> {
    let selects = OBSERVATIONS.lock().map_err(error)?.get(root).cloned();
    let Some(selects) = selects else {
        return Ok(None);
    };
    // SAFETY: Arc's allocation stays alive in SelectTrace; the connection's
    // exclusive lease prevents concurrent callback registration or SQL use.
    let status = unsafe {
        sqlite::ffi::sqlite3_trace_v2(
            connection.as_raw(),
            sqlite::ffi::SQLITE_TRACE_STMT as c_uint,
            Some(trace_select),
            Arc::as_ptr(&selects).cast_mut().cast(),
        )
    };
    if status != sqlite::ffi::SQLITE_OK {
        return Err(format!("Unable to trace tag-read SELECTs: {status}"));
    }
    Ok(Some(SelectTrace {
        connection: connection.as_raw() as usize,
        _selects: selects,
    }))
}

struct ReadGate {
    owner: String,
    arrived: tokio::sync::Notify,
    released: Mutex<bool>,
    wake: Condvar,
}
impl ReadGate {
    fn release(&self) {
        if let Ok(mut released) = self.released.lock() {
            *released = true;
            self.wake.notify_all();
        }
    }
}
static GATES: LazyLock<Mutex<HashMap<PathBuf, Arc<ReadGate>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn before_return(account: &AccountGuard) -> Result<(), String> {
    let gate = GATES.lock().map_err(error)?.get(&account.root).cloned();
    let Some(gate) = gate.filter(|gate| gate.owner == account.owner.to_string()) else {
        return Ok(());
    };
    let released = gate.released.lock().map_err(error)?;
    gate.arrived.notify_one();
    let (released, timeout) = gate
        .wake
        .wait_timeout_while(released, Duration::from_secs(45), |released| !*released)
        .map_err(error)?;
    if timeout.timed_out() && !*released {
        return Err("Native tag-read gate expired".into());
    }
    Ok(())
}

struct PendingRead {
    gate: Arc<ReadGate>,
    task: tokio::task::JoinHandle<Result<Value, String>>,
}
static PENDING: LazyLock<Mutex<HashMap<PathBuf, PendingRead>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn read(root: &Path, app: &tauri::AppHandle, request: &Value) -> Result<Value, String> {
    let owner = text(request, "owner")?.to_string();
    let keys = serde_json::from_value(request["keys"].clone()).map_err(error)?;
    let observation = Observation::begin(root, &owner)?;
    let started = Instant::now();
    let values = crate::file_tags::cmd_get_file_tag_values(app.clone(), owner, keys).await?;
    Ok(json!({
        "values": values,
        "selects": observation.selects.load(Ordering::SeqCst),
        "elapsedUs": started.elapsed().as_micros()
    }))
}

pub(super) async fn dispatch(
    root: &Path,
    app: &tauri::AppHandle,
    request: &Value,
) -> Result<Value, String> {
    if app.try_state::<crate::file_tags::FixtureTags>().is_none() {
        app.manage(crate::file_tags::FixtureTags { root: root.into() });
    }
    if app.try_state::<TagEvents>().is_none() {
        let observed = Arc::new(Mutex::new(Vec::new()));
        app.manage(TagEvents(observed.clone()));
        app.listen("file-tag-values-changed", move |event| {
            if let Ok(value) = serde_json::from_str(event.payload()) {
                observed
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(value);
            }
        });
    }
    match text(request, "command")? {
        "tag_values_events" => events(app),
        "tag_values_inventory_start" => {
            let account = AccountGuard::open(root, Some(text(request, "owner")?))?;
            super::split_remote::start(root, app, request).await?;
            if app
                .try_state::<crate::commands::search::FixtureDiscovery>()
                .is_none()
            {
                app.manage(crate::commands::search::FixtureDiscovery {
                    folders: vec![crate::models::FolderMetadata {
                        id: 9,
                        name: "Native tag fixture".into(),
                        parent_id: None,
                        is_public: false,
                        username: None,
                        group_id: None,
                        display_order: 0,
                    }],
                });
            }
            account.validate()?;
            Ok(json!(true))
        }
        "tag_values_inventory_change" => {
            let account = AccountGuard::open(root, Some(text(request, "owner")?))?;
            let ids = super::split_remote::external_changes(request)?;
            crate::file_inventory::changed(&account, Some(9), &ids)?;
            Ok(json!(true))
        }
        "tag_values_inventory_list" => list_inventory(root, app, text(request, "owner")?).await,
        "tag_values_search" => {
            let query = serde_json::from_value(json!({"query": "", "folderKey": "9", "limit": 50}))
                .map_err(error)?;
            let reply = crate::commands::search::cmd_search_local(
                app.clone(),
                text(request, "owner")?.into(),
                query,
            )
            .await?;
            serde_json::to_value(reply).map_err(error)
        }
        "tag_values_refresh" => {
            let keys = serde_json::from_value(request["keys"].clone()).map_err(error)?;
            crate::file_tags::cmd_refresh_file_tags(
                app.clone(),
                text(request, "owner")?.into(),
                keys,
            )
            .await?;
            Ok(json!(true))
        }
        "tag_values_read" => read(root, app, request).await,
        "tag_values_measure" => {
            let owner = text(request, "owner")?.to_string();
            let keys: Vec<String> =
                serde_json::from_value(request["keys"].clone()).map_err(error)?;
            let observation = Observation::begin(root, &owner)?;
            let started = Instant::now();
            let mut values = std::collections::BTreeMap::new();
            let mut merged_keys = 0usize;
            for batch in keys.chunks(500) {
                let next = crate::file_tags::cmd_get_file_tag_values(
                    app.clone(),
                    owner.clone(),
                    batch.to_vec(),
                )
                .await?;
                merged_keys += next.len();
                values.extend(next);
            }
            Ok(json!({
                "values": values, "batches": keys.len().div_ceil(500), "mergedKeys": merged_keys,
                "selects": observation.selects.load(Ordering::SeqCst),
                "elapsedUs": started.elapsed().as_micros(),
                "residentBytes": resident_bytes()
            }))
        }
        "tag_values_seed" => {
            let account = AccountGuard::open(root, Some(text(request, "owner")?))?;
            let files: Vec<crate::models::FileMetadata> =
                serde_json::from_value(request["files"].clone()).map_err(error)?;
            let store = Store::open(root, account.owner)?;
            account.commit(|| {
                store.remember_files(&files, "Native tag fixture", "tag-read")?;
                if let Some(tags) = request["tags"].as_object() {
                    for (key, tags) in tags {
                        let tags: Vec<String> =
                            serde_json::from_value(tags.clone()).map_err(error)?;
                        for tag in tags {
                            store.tag(std::slice::from_ref(key), &tag, true)?;
                        }
                    }
                }
                if let Some(hidden) = request["hidden"].as_array() {
                    for key in hidden {
                        let key = key.as_str().ok_or("Invalid hidden tag fixture key")?;
                        store.put_record(
                            "removal",
                            key,
                            &json!({"key": key, "status": "pending"}),
                        )?;
                    }
                }
                Ok(())
            })?;
            Ok(json!({"database": store.root.join("workspace.db")}))
        }
        "tag_values_start" => {
            if PENDING.lock().map_err(error)?.contains_key(root) {
                return Err("Native tag-read job already active".into());
            }
            let gate = Arc::new(ReadGate {
                owner: text(request, "owner")?.to_string(),
                arrived: tokio::sync::Notify::new(),
                released: Mutex::new(false),
                wake: Condvar::new(),
            });
            GATES
                .lock()
                .map_err(error)?
                .insert(root.into(), gate.clone());
            let data = root.to_path_buf();
            let app = app.clone();
            let request = request.clone();
            let mut task = tokio::spawn(async move { read(&data, &app, &request).await });
            let ready = tokio::select! {
                _ = gate.arrived.notified() => Ok(()),
                result = &mut task => {
                    Err(result.map_err(error)?.err().unwrap_or_else(|| "Tag-read gate was not reached".into()))
                }
                _ = tokio::time::sleep(Duration::from_secs(30)) => Err("Tag-read gate was not reached".into()),
            };
            if let Err(message) = ready {
                gate.release();
                task.abort();
                GATES.lock().map_err(error)?.remove(root);
                return Err(message);
            }
            PENDING
                .lock()
                .map_err(error)?
                .insert(root.into(), PendingRead { gate, task });
            Ok(json!({"blockedBeforeAccountValidation": true}))
        }
        "tag_values_finish" => {
            let pending = PENDING
                .lock()
                .map_err(error)?
                .remove(root)
                .ok_or("No native tag-read job")?;
            pending.gate.release();
            let result = pending.task.await.map_err(error)?;
            GATES.lock().map_err(error)?.remove(root);
            result
        }
        _ => Err("Unknown native tag-read command".into()),
    }
}
