//! Stable workspace records and the private persisted file encoding.
use super::Result;
use crate::models::FileMetadata;
use serde::{Deserialize, Serialize};

pub(crate) fn parse_file_key(key: &str) -> Option<(Option<i64>, i32)> {
    let (folder, message) = key.split_once(':')?;
    let folder = if folder == "saved" {
        None
    } else {
        Some(folder.parse::<i64>().ok().filter(|id| *id > 0)?)
    };
    let message = message.parse::<i32>().ok().filter(|id| *id > 0)?;
    (file_key(folder, message.into()) == key).then_some((folder, message))
}

// Only this private workspace encoding persists the remote document identity.
// Pre-existing records have no identity and remain eligible for name matches.
#[derive(Serialize, Deserialize)]
struct StoredFile<T> {
    #[serde(flatten)]
    file: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    document_id: Option<i64>,
}
pub(super) fn encode_file(file: &FileMetadata) -> Result<String> {
    serde_json::to_string(&StoredFile {
        file,
        document_id: file
            .document_id
            .filter(|_| file.encryption_state == "plain"),
    })
    .map_err(|e| e.to_string())
}
pub(in crate::workspace) fn decode_file(value: &str) -> Result<FileMetadata> {
    let StoredFile {
        mut file,
        document_id,
    }: StoredFile<FileMetadata> = serde_json::from_str(value).map_err(|e| e.to_string())?;
    file.document_id = document_id.filter(|_| file.encryption_state == "plain");
    Ok(file)
}

pub fn file_key(folder: Option<i64>, message: i64) -> String {
    format!(
        "{}:{message}",
        folder
            .map(|id| id.to_string())
            .unwrap_or_else(|| "saved".into())
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub color: String,
    pub icon: String,
    #[serde(default)]
    pub cover_key: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearch {
    pub id: String,
    pub name: String,
    pub query: String,
    pub filters: serde_json::Value,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub folder_key: Option<String>,
    #[serde(default)]
    pub collection_id: Option<String>,
    #[serde(default)]
    pub favorites_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFile {
    #[serde(flatten)]
    pub file: FileMetadata,
    pub key: String,
    pub folder_name: String,
    pub tags: Vec<String>,
    pub collection_ids: Vec<String>,
}
pub(crate) struct SearchOverlay {
    pub favorite: bool,
    pub pinned: bool,
    pub hidden: bool,
    pub tags: Vec<String>,
    pub collections: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub owner_id: String,
    pub files: Vec<WorkspaceFile>,
    pub collections: Vec<Collection>,
    pub searches: Vec<SavedSearch>,
    pub scans: Vec<serde_json::Value>,
}
