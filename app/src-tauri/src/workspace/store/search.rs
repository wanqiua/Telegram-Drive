//! Bounded search overlays and transaction-consistent workspace snapshots.
use super::{decode_file, Result, SearchOverlay, Snapshot, Store, WorkspaceFile, VISIBLE};
use sqlite::{State, Value};

impl Store {
    pub(crate) fn search_overlays(
        &self,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, SearchOverlay>> {
        if keys.len() > 512 {
            return Err("SEARCH_INDEX_LIMIT".into());
        }
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let values = vec!["(?)"; keys.len()].join(",");
        let sql=format!(concat!(
            "WITH keys(key) AS (VALUES {values}) SELECT key,\n            COALESCE((SELECT value FROM workspace_records WHERE kind='favorite' AND ",
            "id=key),(SELECT CASE WHEN json_extract(metadata,'$.is_favorite') THEN 'true' ELSE 'false' END FROM workspace_files WHERE ",
            "workspace_files.key=keys.key)),\n            COALESCE((SELECT value FROM workspace_records WHERE kind='pin' AND id=key),(SELECT CASE ",
            "WHEN json_extract(metadata,'$.is_pinned') THEN 'true' ELSE 'false' END FROM workspace_files WHERE workspace_files.key=keys.key)),\n      ",
            "      EXISTS(SELECT 1 FROM workspace_records WHERE kind='removal' AND id=key AND json_extract(value,'$.status') IN ",
            "('pending','deleting','deleted')),\n            (SELECT json_group_array(tag) FROM workspace_tags WHERE file=key),\n            (SELECT ",
            "json_group_array(collection) FROM workspace_membership WHERE file=key) FROM keys",
        ), values = values);
        let mut query = self.db.prepare(sql).map_err(|e| e.to_string())?;
        query
            .bind(
                keys.iter()
                    .cloned()
                    .map(Value::String)
                    .collect::<Vec<_>>()
                    .as_slice(),
            )
            .map_err(|e| e.to_string())?;
        let mut result = std::collections::HashMap::new();
        let mut bytes = 0usize;
        while query.next().map_err(|e| e.to_string())? == State::Row {
            let key = query.read::<String, _>(0).map_err(|e| e.to_string())?;
            let tags = query.read::<String, _>(4).map_err(|e| e.to_string())?;
            let collections = query.read::<String, _>(5).map_err(|e| e.to_string())?;
            bytes = bytes.saturating_add(key.len() + tags.len() + collections.len());
            if bytes > 32 * 1024 * 1024 {
                return Err("SEARCH_INDEX_LIMIT".into());
            }
            let flag = |index| -> Result<bool> {
                query
                    .read::<Option<String>, _>(index)
                    .map_err(|e| e.to_string())?
                    .map(|value| serde_json::from_str(&value).map_err(|e| e.to_string()))
                    .transpose()
                    .map(|value| value.unwrap_or(false))
            };
            result.insert(
                key,
                SearchOverlay {
                    favorite: flag(1)?,
                    pinned: flag(2)?,
                    hidden: query.read::<i64, _>(3).map_err(|e| e.to_string())? != 0,
                    tags: serde_json::from_str(&tags).map_err(|e| e.to_string())?,
                    collections: serde_json::from_str(&collections).map_err(|e| e.to_string())?,
                },
            );
        }
        Ok(result)
    }
    /// Search reads only verified folders and Saved Messages. Bound raw metadata
    /// before decoding it and return hidden keys for filtering fresh Telegram rows.
    pub(crate) fn search_rows(
        &self,
        folders: &[i64],
        folder: Option<&str>,
    ) -> Result<(Vec<WorkspaceFile>, std::collections::HashSet<String>)> {
        let mut args: Vec<Value> = folders
            .iter()
            .map(|id| Value::String(id.to_string()))
            .collect();
        let mut scope = format!(
            "(f.folder='saved' OR f.folder IN ({}))",
            vec!["?"; args.len()].join(",")
        );
        if let Some(folder) = folder {
            scope.push_str(" AND f.folder=?");
            args.push(folder.into());
        }
        let sql=format!(concat!(
            "SELECT f.key,f.metadata,f.folder_name,r.value,p.value,\n            (SELECT json_group_array(tag) FROM workspace_tags WHERE ",
            "file=f.key),\n            (SELECT json_group_array(collection) FROM workspace_membership WHERE file=f.key),\n            EXISTS (SELECT 1 ",
            "FROM workspace_records hidden WHERE hidden.kind='removal' AND hidden.id=f.key AND json_extract(hidden.value,'$.status') IN ",
            "('pending','deleting','deleted'))\n            FROM workspace_files f LEFT JOIN workspace_records r ON r.kind='favorite' AND r.id=f.key ",
            "LEFT JOIN workspace_records p ON p.kind='pin' AND p.id=f.key WHERE {scope} ORDER BY json_extract(f.metadata,'$.created_at') DESC,f.key ",
            "LIMIT 100001",
        ), scope = scope);
        let mut query = self.db.prepare(sql).map_err(|e| e.to_string())?;
        query.bind(args.as_slice()).map_err(|e| e.to_string())?;
        let mut rows = Vec::new();
        let mut hidden = std::collections::HashSet::new();
        let mut bytes = 0usize;
        let mut count = 0usize;
        while query.next().map_err(|e| e.to_string())? == State::Row {
            count += 1;
            let cells: Vec<String> = (0..7)
                .map(|i| {
                    query
                        .read::<Option<String>, _>(i)
                        .map(|v| v.unwrap_or_default())
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<_>>()?;
            bytes = bytes
                .saturating_add(cells.iter().map(String::len).sum::<usize>())
                .saturating_add(std::mem::size_of::<WorkspaceFile>());
            if count > 100_000 || bytes > 32 * 1024 * 1024 {
                return Err("SEARCH_INDEX_LIMIT: Narrow the search to a folder".into());
            }
            if query.read::<i64, _>(7).map_err(|e| e.to_string())? != 0 {
                hidden.insert(cells[0].clone());
                continue;
            }
            let mut file = decode_file(&cells[1])?;
            if !cells[3].is_empty() {
                file.is_favorite = serde_json::from_str(&cells[3]).map_err(|e| e.to_string())?;
            }
            if !cells[4].is_empty() {
                file.is_pinned = serde_json::from_str(&cells[4]).map_err(|e| e.to_string())?;
            }
            rows.push(WorkspaceFile {
                key: cells[0].clone(),
                file,
                folder_name: cells[2].clone(),
                tags: serde_json::from_str(&cells[5]).map_err(|e| e.to_string())?,
                collection_ids: serde_json::from_str(&cells[6]).map_err(|e| e.to_string())?,
            });
        }
        Ok((rows, hidden))
    }
    /// A bounded page inside the caller's read transaction. Hidden removals are
    /// excluded before LIMIT; tag and membership reads cover only this page.
    pub fn snapshot_page(&self, offset: usize, limit: usize) -> Result<(Snapshot, usize)> {
        let total = {
            let mut statement = self
                .db
                .prepare(format!(
                    "SELECT COUNT(*) FROM workspace_files f WHERE {VISIBLE}"
                ))
                .map_err(|error| error.to_string())?;
            statement.next().map_err(|error| error.to_string())?;
            usize::try_from(
                statement
                    .read::<i64, _>(0)
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?
        };
        let mut statement = self.db.prepare(format!(concat!(
            "SELECT f.key,f.metadata,f.folder_name,r.value,p.value FROM workspace_files f LEFT JOIN workspace_records r ON r.kind='favorite' AND ",
            "r.id=f.key LEFT JOIN workspace_records p ON p.kind='pin' AND p.id=f.key WHERE {VISIBLE} ORDER BY ",
            "json_extract(f.metadata,'$.created_at') DESC,f.key LIMIT ? OFFSET ?",
        ), VISIBLE = VISIBLE)).map_err(|error| error.to_string())?;
        statement
            .bind(&[Value::Integer(limit as i64), Value::Integer(offset as i64)][..])
            .map_err(|error| error.to_string())?;
        let mut files = Vec::new();
        while statement.next().map_err(|error| error.to_string())? == State::Row {
            let mut file = decode_file(
                &statement
                    .read::<String, _>(1)
                    .map_err(|error| error.to_string())?,
            )?;
            if let Some(value) = statement
                .read::<Option<String>, _>(3)
                .map_err(|error| error.to_string())?
            {
                file.is_favorite =
                    serde_json::from_str(&value).map_err(|error| error.to_string())?;
            }
            if let Some(value) = statement
                .read::<Option<String>, _>(4)
                .map_err(|error| error.to_string())?
            {
                file.is_pinned = serde_json::from_str(&value).map_err(|error| error.to_string())?;
            }
            files.push(WorkspaceFile {
                file,
                key: statement.read(0).map_err(|error| error.to_string())?,
                folder_name: statement.read(2).map_err(|error| error.to_string())?,
                tags: Vec::new(),
                collection_ids: Vec::new(),
            });
        }
        drop(statement);
        if !files.is_empty() {
            let args: Vec<Value> = files.iter().map(|file| file.key.clone().into()).collect();
            let placeholders = vec!["?"; files.len()].join(",");
            for (table, column, membership) in [
                ("workspace_tags", "tag", false),
                ("workspace_membership", "collection", true),
            ] {
                let mut query = self.db.prepare(format!("SELECT file,{column} FROM {table} WHERE file IN ({placeholders}) ORDER BY file,{column}")).map_err(|error| error.to_string())?;
                query
                    .bind(args.as_slice())
                    .map_err(|error| error.to_string())?;
                let mut groups = std::collections::HashMap::<String, Vec<String>>::new();
                while query.next().map_err(|error| error.to_string())? == State::Row {
                    groups
                        .entry(query.read(0).map_err(|error| error.to_string())?)
                        .or_default()
                        .push(query.read(1).map_err(|error| error.to_string())?);
                }
                for file in &mut files {
                    let values = groups.remove(&file.key).unwrap_or_default();
                    if membership {
                        file.collection_ids = values;
                    } else {
                        file.tags = values;
                    }
                }
            }
        }
        Ok((
            Snapshot {
                owner_id: self.owner.to_string(),
                files,
                collections: if offset == 0 {
                    self.records("collection")?
                } else {
                    Vec::new()
                },
                searches: if offset == 0 {
                    self.records("search")?
                } else {
                    Vec::new()
                },
                scans: if offset == 0 {
                    self.records("scan")?
                } else {
                    Vec::new()
                },
            },
            total,
        ))
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        let removals = self.records::<serde_json::Value>("removal")?;
        let hidden: std::collections::HashSet<_> = removals
            .iter()
            .filter(|value| {
                matches!(
                    value.get("status").and_then(|v| v.as_str()),
                    Some("pending" | "deleting" | "deleted")
                )
            })
            .filter_map(|value| value.get("key").and_then(|v| v.as_str()))
            .collect();
        let files = self
            .files()?
            .into_iter()
            .filter(|file| !hidden.contains(file.key.as_str()))
            .collect();
        Ok(Snapshot {
            owner_id: self.owner.to_string(),
            files,
            collections: self.records("collection")?,
            searches: self.records("search")?,
            scans: self.records("scan")?,
        })
    }
}
