//! Workspace persistence facade. A Store owns one exclusive connection lease.
mod connection;
mod files;
mod models;
mod organization;
mod records;
mod search;

pub use connection::ConnectionLease;
pub(super) use models::decode_file;
pub use models::{file_key, Collection, SavedSearch, Snapshot, WorkspaceFile};
pub(crate) use models::{parse_file_key, SearchOverlay};
use std::path::PathBuf;

pub(super) const VISIBLE: &str = concat!(
    "NOT EXISTS (SELECT 1 FROM workspace_records hidden WHERE hidden.kind='removal' AND hidden.id=f.key AND ",
    "json_extract(hidden.value,'$.status') IN ('pending','deleting','deleted')) AND NOT EXISTS (SELECT 1 FROM workspace_records grouped JOIN ",
    "workspace_files primary_file ON primary_file.key=json_extract(grouped.value,'$.primary') JOIN ",
    "json_each(primary_file.metadata,'$.split_media.parts') part WHERE grouped.kind='split-secondary' AND grouped.id=f.key AND ",
    "json_extract(part.value,'$.message_id')=json_extract(f.metadata,'$.id'))",
);

pub type Result<T> = std::result::Result<T, String>;

/// A database per verified Telegram account. Additional feature modules use
/// typed records in the same transaction-capable store, not browser storage.
pub struct Store {
    pub db: ConnectionLease,
    pub root: PathBuf,
    pub owner: i64,
    metadata_transaction: std::sync::atomic::AtomicBool,
    metadata_fence: std::sync::Mutex<Option<crate::local_search::MetadataMutation>>,
}
