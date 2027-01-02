//! Typed records, metadata fencing and transaction commit/rollback ownership.
use super::{Result, Store};
use serde::{de::DeserializeOwned, Serialize};
use sqlite::{State, Value};

impl Store {
    pub fn execute(&self, sql: &str, args: &[Value]) -> Result<()> {
        let relevant = crate::local_search::relevant_metadata(sql, args);
        let _mutation = if relevant {
            if self
                .metadata_transaction
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                self.metadata_fence
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert_with(|| {
                        crate::local_search::MetadataMutation::begin(&self.root)
                    });
                None
            } else {
                Some(crate::local_search::MetadataMutation::begin(&self.root))
            }
        } else {
            None
        };
        let mut statement = self.db.prepare(sql).map_err(|e| e.to_string())?;
        statement.bind(args).map_err(|e| e.to_string())?;
        statement.next().map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn transaction<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        self.db
            .execute("BEGIN IMMEDIATE")
            .map_err(|e| e.to_string())?;
        self.metadata_transaction
            .store(true, std::sync::atomic::Ordering::SeqCst);
        struct Finish<'a>(&'a Store);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                // Also rolls back panicking callbacks or failed COMMITs before releasing the fence.
                let _ = self.0.db.execute("ROLLBACK");
                self.0
                    .metadata_transaction
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.0
                    .metadata_fence
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
            }
        }
        let _finish = Finish(self);
        match action() {
            Ok(value) => self
                .db
                .execute("COMMIT")
                .map(|_| value)
                .map_err(|e| e.to_string()),
            Err(error) => {
                let _ = self.db.execute("ROLLBACK");
                Err(error)
            }
        }
    }
    pub fn record<T: DeserializeOwned>(&self, kind: &str, id: &str) -> Result<Option<T>> {
        let mut s = self
            .db
            .prepare("SELECT value FROM workspace_records WHERE kind=? AND id=?")
            .map_err(|e| e.to_string())?;
        s.bind(&[Value::String(kind.into()), Value::String(id.into())][..])
            .map_err(|e| e.to_string())?;
        if s.next().map_err(|e| e.to_string())? == State::Row {
            serde_json::from_str(&s.read::<String, _>(0).map_err(|e| e.to_string())?)
                .map(Some)
                .map_err(|e| e.to_string())
        } else {
            Ok(None)
        }
    }
    pub fn records<T: DeserializeOwned>(&self, kind: &str) -> Result<Vec<T>> {
        let mut s = self
            .db
            .prepare("SELECT value FROM workspace_records WHERE kind=? ORDER BY updated DESC,id")
            .map_err(|e| e.to_string())?;
        s.bind((1, kind)).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        while s.next().map_err(|e| e.to_string())? == State::Row {
            out.push(
                serde_json::from_str(&s.read::<String, _>(0).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(out)
    }
    pub fn put_record<T: Serialize>(&self, kind: &str, id: &str, value: &T) -> Result<()> {
        if id.is_empty() || id.len() > 256 {
            return Err("Invalid record identifier".into());
        }
        self.execute("INSERT INTO workspace_records VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET value=excluded.value,updated=excluded.updated",
            &[kind.into(), id.into(), serde_json::to_string(value).map_err(|e| e.to_string())?.into(), crate::app_time::unix_millis().into()])
    }
    pub fn remove_record(&self, kind: &str, id: &str) -> Result<()> {
        self.execute(
            "DELETE FROM workspace_records WHERE kind=? AND id=?",
            &[kind.into(), id.into()],
        )
    }
}
