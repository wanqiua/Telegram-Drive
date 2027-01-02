//! Collection membership, tags and saved-search validation in the shared database.
use super::{Collection, Result, SavedSearch, Store};

impl Store {
    pub fn save_collection(&self, value: &Collection) -> Result<()> {
        if value.name.trim().is_empty() || value.name.len() > 120 {
            return Err("Collection name must contain 1–120 characters".into());
        }
        if !["blue", "green", "amber", "rose", "violet", "slate"].contains(&value.color.as_str())
            || !["folder", "heart", "plane", "briefcase", "film", "book"]
                .contains(&value.icon.as_str())
        {
            return Err("Choose a collection color and icon".into());
        }
        self.put_record("collection", &value.id, value)
    }
    pub fn remove_collection(&self, id: &str) -> Result<()> {
        self.transaction(|| {
            self.remove_record("collection", id)?;
            self.execute(
                "DELETE FROM workspace_membership WHERE collection=?",
                &[id.into()],
            )
        })
    }
    pub fn assign(&self, keys: &[String], collection: &str, add: bool) -> Result<()> {
        if self
            .record::<Collection>("collection", collection)?
            .is_none()
        {
            return Err("Collection no longer exists".into());
        }
        self.transaction(|| {
            for key in keys {
                self.execute(
                    if add {
                        "INSERT OR IGNORE INTO workspace_membership VALUES(?,?)"
                    } else {
                        "DELETE FROM workspace_membership WHERE collection=? AND file=?"
                    },
                    &[collection.into(), key.clone().into()],
                )?;
            }
            Ok(())
        })
    }
    pub fn tag(&self, keys: &[String], tag: &str, add: bool) -> Result<()> {
        let tag = tag.trim();
        if tag.is_empty() || tag.chars().count() > 40 {
            return Err("Tags must contain 1–40 characters".into());
        }
        self.transaction(|| {
            for key in keys {
                self.execute(
                    if add {
                        "INSERT OR IGNORE INTO workspace_tags VALUES(?,?)"
                    } else {
                        "DELETE FROM workspace_tags WHERE file=? AND tag=?"
                    },
                    &[key.clone().into(), tag.into()],
                )?;
            }
            Ok(())
        })
    }
    pub fn save_search(&self, value: &SavedSearch) -> Result<()> {
        if value.name.trim().is_empty() || value.name.len() > 120 || value.query.len() > 500 {
            return Err("Invalid saved search".into());
        }
        if value
            .folder_key
            .as_ref()
            .is_some_and(|key| key != "saved" && !key.parse::<i64>().is_ok_and(|id| id > 0))
        {
            return Err("Invalid saved-search folder".into());
        }
        if value.tags.len() > 100
            || value
                .tags
                .iter()
                .any(|tag| tag.trim().is_empty() || tag.chars().count() > 40)
        {
            return Err("Invalid saved-search tags".into());
        }
        if value
            .collection_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        {
            return Err("Invalid saved-search collection".into());
        }
        for (field, options) in [
            ("scope", &["folder", "all"][..]),
            (
                "type",
                &[
                    "all", "image", "video", "audio", "document", "archive", "other",
                ][..],
            ),
            ("size", &["any", "small", "medium", "large"][..]),
            ("date", &["any", "7d", "30d", "1y"][..]),
        ] {
            if !value
                .filters
                .get(field)
                .and_then(|v| v.as_str())
                .is_some_and(|v| options.contains(&v))
            {
                return Err(format!("Invalid search {field}"));
            }
        }
        if value.filters.get("protection").is_some_and(|value| {
            !value.as_str().is_some_and(|value| {
                ["any", "plain", "protected", "locked", "unlocked"].contains(&value)
            })
        }) {
            return Err("Invalid search protection".into());
        }
        self.put_record("search", &value.id, value)
    }
}
