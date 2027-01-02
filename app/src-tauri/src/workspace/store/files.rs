//! Indexed file reads, metadata admission, tag batches and split-file bookkeeping.
use super::{decode_file, file_key, models::encode_file, Result, Store, WorkspaceFile};
use crate::models::FileMetadata;
use sqlite::State;

impl Store {
    pub fn remember_files(
        &self,
        files: &[FileMetadata],
        folder_name: &str,
        scan: &str,
    ) -> Result<()> {
        self.transaction(|| {
            for original in files {
                if original.id <= 0 {
                    return Err("Invalid message identifier".into());
                }
                let mut file = original.clone();
                self.prepare_metadata(&mut file)?;
                self.execute(
                    "INSERT INTO workspace_files VALUES(?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET metadata=excluded.metadata,folder_name=excluded.folder_name,scan=excluded.scan",
                    &[
                        file_key(file.folder_id, file.id).into(),
                        file.folder_id.map(|id| id.to_string()).unwrap_or_else(|| "saved".into()).into(),
                        encode_file(&file)?.into(),
                        folder_name.into(),
                        scan.into(),
                    ],
                )?;
            }
            Ok(())
        })
    }
    // The workspace persists across vault sessions. Even the part count
    // and logical size of a protected manifest must stay in memory.
    fn prepare_metadata(&self, file: &mut FileMetadata) -> Result<()> {
        if file.is_multipart || file.encryption_state != "plain" {
            self.remove_content_hash(&file_key(file.folder_id, file.id))?;
            file.document_id = None;
        }
        file.redact_protected();
        Ok(())
    }
    pub fn complete_scan(&self, folder: Option<i64>, scan: &str) -> Result<()> {
        self.execute(
            "DELETE FROM workspace_files WHERE folder=? AND scan<>?",
            &[
                folder
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "saved".into())
                    .into(),
                scan.into(),
            ],
        )?;
        self.prune_content_hashes(folder)
    }
    /// A user action may refresh metadata without taking the file out of an
    /// in-progress inventory generation. Protected names remain transient.
    pub fn remember_local_file(&self, original: &FileMetadata) -> Result<()> {
        if original.id <= 0 {
            return Err("Invalid message identifier".into());
        }
        let key = file_key(original.folder_id, original.id);
        let mut file = original.clone();
        if let Some(previous) = self.file(&key)? {
            // Activity from an older client cannot downgrade a virtual
            // item, or write a decrypted size over its locked placeholder.
            if previous.file.is_multipart {
                return Ok(());
            }
            if previous.file.split_media.is_some() && file.split_media.is_none() {
                file.split_media = previous.file.split_media.clone();
                file.part_count = previous.file.part_count;
                file.size = previous.file.size;
                file.name = previous.file.name.clone();
            }
            // A local open or pin cannot supply an identity. Retain the
            // last inventory identity only for unchanged plaintext metadata.
            if file.document_id.is_none()
                && file.encryption_state == "plain"
                && file.name == previous.file.name
                && file.size == previous.file.size
            {
                file.document_id = previous.file.document_id;
            }
            file.is_favorite = previous.file.is_favorite;
            file.is_pinned = previous.file.is_pinned;
            if file.created_at.is_empty() {
                file.created_at = previous.file.created_at;
            }
        }
        self.prepare_metadata(&mut file)?;
        let folder = file
            .folder_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "saved".into());
        let folder_name = file
            .folder_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "Saved Messages".into());
        self.execute("INSERT INTO workspace_files VALUES(?,?,?,?,'activity') ON CONFLICT(key) DO UPDATE SET metadata=excluded.metadata",
            &[key.into(), folder.into(), encode_file(&file)?.into(), folder_name.into()])
    }
    fn strings(&self, sql: &str, key: &str) -> Result<Vec<String>> {
        let mut s = self.db.prepare(sql).map_err(|e| e.to_string())?;
        s.bind((1, key)).map_err(|e| e.to_string())?;
        let mut result = Vec::new();
        while s.next().map_err(|e| e.to_string())? == State::Row {
            result.push(s.read(0).map_err(|e| e.to_string())?);
        }
        Ok(result)
    }
    fn string_groups(&self, sql: &str) -> Result<std::collections::HashMap<String, Vec<String>>> {
        let mut statement = self.db.prepare(sql).map_err(|e| e.to_string())?;
        let mut groups = std::collections::HashMap::<String, Vec<String>>::new();
        while statement.next().map_err(|e| e.to_string())? == State::Row {
            groups
                .entry(statement.read(0).map_err(|e| e.to_string())?)
                .or_default()
                .push(statement.read(1).map_err(|e| e.to_string())?);
        }
        Ok(groups)
    }
    /// Point lookup keeps each thumbnail request independent of library size.
    pub fn file(&self, key: &str) -> Result<Option<WorkspaceFile>> {
        let mut statement = self
            .db
            .prepare("SELECT metadata,folder_name FROM workspace_files WHERE key=?")
            .map_err(|e| e.to_string())?;
        statement.bind((1, key)).map_err(|e| e.to_string())?;
        if statement.next().map_err(|e| e.to_string())? != State::Row {
            return Ok(None);
        }
        let mut file = decode_file(&statement.read::<String, _>(0).map_err(|e| e.to_string())?)?;
        file.is_favorite = self
            .record::<bool>("favorite", key)?
            .unwrap_or(file.is_favorite);
        file.is_pinned = self.record::<bool>("pin", key)?.unwrap_or(file.is_pinned);
        Ok(Some(WorkspaceFile {
            file,
            key: key.into(),
            folder_name: statement.read(1).map_err(|e| e.to_string())?,
            tags: self.strings(
                "SELECT tag FROM workspace_tags WHERE file=? ORDER BY tag",
                key,
            )?,
            collection_ids: self.strings(
                "SELECT collection FROM workspace_membership WHERE file=? ORDER BY collection",
                key,
            )?,
        }))
    }
    /// Tags need only indexed-file existence and ordered tag rows. One bound
    /// statement keeps the batch in a single read snapshot, without loading
    /// file metadata, flags or memberships. Like file(), this includes indexed
    /// rows hidden from listings; physically absent files remain omitted.
    pub fn file_tag_values(
        &self,
        keys: &[String],
    ) -> Result<std::collections::BTreeMap<String, Vec<String>>> {
        let keys = serde_json::to_string(keys).map_err(|error| error.to_string())?;
        let mut statement = self
            .db
            .prepare(
                "WITH requested(key) AS (SELECT DISTINCT value FROM json_each(?))
                 SELECT f.key,t.tag FROM requested r
                 JOIN workspace_files f ON f.key=r.key
                 LEFT JOIN workspace_tags t ON t.file=f.key
                 ORDER BY f.key,t.tag",
            )
            .map_err(|error| error.to_string())?;
        statement
            .bind((1, keys.as_str()))
            .map_err(|error| error.to_string())?;
        let mut values = std::collections::BTreeMap::<String, Vec<String>>::new();
        while statement.next().map_err(|error| error.to_string())? == State::Row {
            let key = statement
                .read::<String, _>(0)
                .map_err(|error| error.to_string())?;
            let tags = values.entry(key).or_default();
            if let Some(tag) = statement
                .read::<Option<String>, _>(1)
                .map_err(|error| error.to_string())?
            {
                tags.push(tag);
            }
        }
        Ok(values)
    }
    pub fn folder_files(&self, folder: Option<i64>) -> Result<Vec<FileMetadata>> {
        let key = folder
            .map(|id| id.to_string())
            .unwrap_or_else(|| "saved".into());
        let mut statement = self
            .db
            .prepare(
                "SELECT f.metadata,r.value,p.value FROM workspace_files f
             LEFT JOIN workspace_records r ON r.kind='favorite' AND r.id=f.key
             LEFT JOIN workspace_records p ON p.kind='pin' AND p.id=f.key
             WHERE f.folder=? ORDER BY json_extract(f.metadata,'$.id') DESC",
            )
            .map_err(|e| e.to_string())?;
        statement
            .bind((1, key.as_str()))
            .map_err(|e| e.to_string())?;
        let mut files = Vec::new();
        while statement.next().map_err(|e| e.to_string())? == State::Row {
            let mut file =
                decode_file(&statement.read::<String, _>(0).map_err(|e| e.to_string())?)?;
            if let Some(value) = statement
                .read::<Option<String>, _>(1)
                .map_err(|e| e.to_string())?
            {
                file.is_favorite = serde_json::from_str(&value).map_err(|e| e.to_string())?;
            }
            if let Some(value) = statement
                .read::<Option<String>, _>(2)
                .map_err(|e| e.to_string())?
            {
                file.is_pinned = serde_json::from_str(&value).map_err(|e| e.to_string())?;
            }
            files.push(file);
        }
        #[cfg(desktop)]
        let files = crate::media_split::aggregate_cached_files(files);
        self.remember_split_groups(&files)?;
        Ok(files)
    }
    pub fn files(&self) -> Result<Vec<WorkspaceFile>> {
        // Three queries per snapshot rather than three queries per file.
        let tags = self.string_groups("SELECT file,tag FROM workspace_tags ORDER BY file,tag")?;
        let memberships = self.string_groups(
            "SELECT file,collection FROM workspace_membership ORDER BY file,collection",
        )?;
        let mut s = self.db.prepare(concat!(
            "SELECT f.key,f.metadata,f.folder_name,r.value,p.value FROM workspace_files f LEFT JOIN workspace_records r ON r.kind='favorite' AND ",
            "r.id=f.key LEFT JOIN workspace_records p ON p.kind='pin' AND p.id=f.key ORDER BY json_extract(f.metadata,'$.created_at') DESC,f.key",
        )).map_err(|e| e.to_string())?;
        let mut result = Vec::new();
        while s.next().map_err(|e| e.to_string())? == State::Row {
            let key = s.read::<String, _>(0).map_err(|e| e.to_string())?;
            let mut file = decode_file(&s.read::<String, _>(1).map_err(|e| e.to_string())?)?;
            if let Some(value) = s.read::<Option<String>, _>(3).map_err(|e| e.to_string())? {
                file.is_favorite = serde_json::from_str(&value).map_err(|e| e.to_string())?;
            }
            if let Some(value) = s.read::<Option<String>, _>(4).map_err(|e| e.to_string())? {
                file.is_pinned = serde_json::from_str(&value).map_err(|e| e.to_string())?;
            }
            result.push(WorkspaceFile {
                file,
                tags: tags.get(&key).cloned().unwrap_or_default(),
                collection_ids: memberships.get(&key).cloned().unwrap_or_default(),
                key,
                folder_name: s.read(2).map_err(|e| e.to_string())?,
            });
        }
        #[cfg(desktop)]
        let files = crate::media_split::aggregate_cached_files(
            result.iter().map(|entry| entry.file.clone()).collect(),
        );
        #[cfg(not(desktop))]
        let files: Vec<_> = result.iter().map(|entry| entry.file.clone()).collect();
        self.remember_split_groups(&files)?;
        let mut entries: std::collections::HashMap<_, _> = result
            .into_iter()
            .map(|entry| (entry.key.clone(), entry))
            .collect();
        Ok(files
            .into_iter()
            .filter_map(|file| {
                let key = file_key(file.folder_id, file.id);
                let mut entry = entries.remove(&key)?;
                if let Some(split) = &file.split_media {
                    let mut group_tags = std::collections::BTreeSet::new();
                    let mut collections = std::collections::BTreeSet::new();
                    for part in &split.parts {
                        let part_key = file_key(file.folder_id, i64::from(part.message_id));
                        group_tags.extend(tags.get(&part_key).into_iter().flatten().cloned());
                        collections
                            .extend(memberships.get(&part_key).into_iter().flatten().cloned());
                    }
                    entry.tags = group_tags.into_iter().collect();
                    entry.collection_ids = collections.into_iter().collect();
                }
                entry.file = file;
                Some(entry)
            })
            .collect())
    }
    fn remember_split_groups(&self, files: &[FileMetadata]) -> Result<()> {
        for file in files.iter().filter(|file| file.split_media.is_some()) {
            if self
                .file(&file_key(file.folder_id, file.id))?
                .is_some_and(|entry| entry.file.split_media.is_none())
            {
                self.remember_local_file(file)?;
            }
            let primary = file_key(file.folder_id, file.id);
            if let Some(split) = &file.split_media {
                for part in split
                    .parts
                    .iter()
                    .filter(|part| i64::from(part.message_id) != file.id)
                {
                    let key = file_key(file.folder_id, i64::from(part.message_id));
                    let record = serde_json::json!({ "primary": primary });
                    if self
                        .record::<serde_json::Value>("split-secondary", &key)?
                        .as_ref()
                        != Some(&record)
                    {
                        self.put_record("split-secondary", &key, &record)?;
                    }
                }
            }
        }
        Ok(())
    }
    pub(in crate::workspace) fn prepare_split_snapshot(&self) -> Result<()> {
        #[cfg(desktop)]
        {
            let mut query = self.db.prepare(concat!(
                "SELECT DISTINCT folder FROM workspace_files WHERE json_extract(metadata,'$.name') LIKE '% of %' OR ",
                "instr(json_extract(metadata,'$.name'),'_of_')>0 OR json_type(metadata,'$.split_media')='object'",
            )).map_err(|error| error.to_string())?;
            let mut folders = Vec::new();
            while query.next().map_err(|error| error.to_string())? == State::Row {
                folders.push(
                    query
                        .read::<String, _>(0)
                        .map_err(|error| error.to_string())?,
                );
            }
            drop(query);
            for folder in folders {
                let folder = if folder == "saved" {
                    None
                } else {
                    Some(folder.parse::<i64>().map_err(|error| error.to_string())?)
                };
                self.folder_files(folder)?;
            }
        }
        Ok(())
    }
}
