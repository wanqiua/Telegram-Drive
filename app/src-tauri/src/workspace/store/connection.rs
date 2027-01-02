//! Account-specific exclusive connection leases and unchanged schema initialization.
use super::{Result, Store};
use sqlite::Connection;
use std::path::{Path, PathBuf};

struct IdleConnection {
    path: PathBuf,
    identity: Option<(u64, u64)>,
    connection: Connection,
}
static IDLE_CONNECTIONS: std::sync::LazyLock<std::sync::Mutex<Vec<IdleConnection>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));
const MAX_IDLE_CONNECTIONS: usize = 32;
const MAX_IDLE_PER_PATH: usize = 2;

#[cfg(unix)]
fn database_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}
#[cfg(windows)]
fn database_identity(path: &Path) -> Option<(u64, u64)> {
    crate::workspace::account::session_file_identity(path).ok()
}

/// An exclusive connection lease for the entire Store operation. Transaction
/// callbacks use this same connection without re-locking individual methods.
/// Registry locking never encloses SQLite work or an async suspension.
pub struct ConnectionLease {
    connection: Option<Connection>,
    path: PathBuf,
    identity: Option<(u64, u64)>,
    #[cfg(feature = "native-e2e")]
    trace: Option<crate::native_e2e::file_tags::SelectTrace>,
}
impl std::ops::Deref for ConnectionLease {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.connection.as_ref().expect("Live connection lease")
    }
}
impl Drop for ConnectionLease {
    fn drop(&mut self) {
        #[cfg(feature = "native-e2e")]
        self.trace.take();
        let Some(connection) = self.connection.take() else {
            return;
        };
        // Never return a failed transaction or an abandoned pagination read to
        // another operation. ROLLBACK outside a transaction is harmless.
        let _ = connection.execute("ROLLBACK");
        if self.identity.is_none() || database_identity(&self.path) != self.identity {
            return;
        }
        let mut discarded = Vec::new();
        if let Ok(mut idle) = IDLE_CONNECTIONS.lock() {
            while idle.iter().filter(|entry| entry.path == self.path).count() >= MAX_IDLE_PER_PATH {
                let index = idle
                    .iter()
                    .position(|entry| entry.path == self.path)
                    .unwrap();
                discarded.push(idle.remove(index));
            }
            if idle.len() >= MAX_IDLE_CONNECTIONS {
                discarded.push(idle.remove(0));
            }
            idle.push(IdleConnection {
                path: self.path.clone(),
                identity: self.identity,
                connection,
            });
        }
        // Closing an evicted SQLite handle can checkpoint WAL: do it only
        // after releasing the registry lock.
        drop(discarded);
    }
}

impl Store {
    pub fn open(data: &Path, owner: i64) -> Result<Self> {
        if owner <= 0 {
            return Err("ACCOUNT_REQUIRED".into());
        }
        let root = data.join("workspace").join(owner.to_string());
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let root = root.canonicalize().map_err(|error| error.to_string())?;
        let path = root.join("workspace.db");
        let identity = database_identity(&path);
        let (cached, discarded) = {
            let mut idle = IDLE_CONNECTIONS
                .lock()
                .map_err(|_| "Workspace connection cache unavailable")?;
            let mut discarded = Vec::new();
            let mut index = 0;
            while index < idle.len() {
                if idle[index].path == path && idle[index].identity != identity {
                    discarded.push(idle.remove(index));
                } else {
                    index += 1;
                }
            }
            let cached = idle
                .iter()
                .rposition(|entry| entry.path == path && identity.is_some())
                .map(|index| idle.remove(index).connection);
            (cached, discarded)
        };
        drop(discarded);
        let connection = match cached {
            Some(connection) => connection,
            None => Self::open_connection(&path)?,
        };
        {
            let mut version = connection
                .prepare("PRAGMA user_version")
                .map_err(|error| error.to_string())?;
            version.next().map_err(|error| error.to_string())?;
            if version
                .read::<i64, _>(0)
                .map_err(|error| error.to_string())?
                > 1
            {
                return Err("Workspace database is newer than this application".into());
            }
        }
        #[cfg(feature = "native-e2e")]
        let trace = crate::native_e2e::file_tags::observe(&connection, &root)?;
        let db = ConnectionLease {
            connection: Some(connection),
            identity: database_identity(&path),
            path,
            #[cfg(feature = "native-e2e")]
            trace,
        };
        Ok(Self {
            db,
            root,
            owner,
            metadata_transaction: std::sync::atomic::AtomicBool::new(false),
            metadata_fence: std::sync::Mutex::new(None),
        })
    }
    fn open_connection(path: &Path) -> Result<Connection> {
        let mut db = sqlite::open(path).map_err(|error| error.to_string())?;
        db.set_busy_timeout(5000)
            .map_err(|error| error.to_string())?;
        let version = {
            let mut query = db
                .prepare("PRAGMA user_version")
                .map_err(|error| error.to_string())?;
            query.next().map_err(|error| error.to_string())?;
            query.read::<i64, _>(0).map_err(|error| error.to_string())?
        };
        if version > 1 {
            return Err("Workspace database is newer than this application".into());
        }
        db.execute("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .map_err(|error| error.to_string())?;
        if version == 0 {
            db.execute(
                "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS workspace_files (
              key TEXT PRIMARY KEY, folder TEXT NOT NULL, metadata TEXT NOT NULL,
              folder_name TEXT NOT NULL, scan TEXT NOT NULL DEFAULT '');
            CREATE TABLE IF NOT EXISTS workspace_records (
              kind TEXT NOT NULL, id TEXT NOT NULL, value TEXT NOT NULL,
              updated INTEGER NOT NULL, PRIMARY KEY(kind,id));
            CREATE TABLE IF NOT EXISTS workspace_membership (
              collection TEXT NOT NULL, file TEXT NOT NULL, PRIMARY KEY(collection,file));
            CREATE TABLE IF NOT EXISTS workspace_tags (
              file TEXT NOT NULL, tag TEXT NOT NULL COLLATE NOCASE, PRIMARY KEY(file,tag));
            PRAGMA user_version=1;",
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(db)
    }
}
