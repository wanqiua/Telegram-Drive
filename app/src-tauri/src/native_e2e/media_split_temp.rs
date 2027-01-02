//! Fixture protocol for the production upload-split staging service.
use super::*;
use std::sync::LazyLock;

static LEASES: LazyLock<std::sync::Mutex<HashMap<PathBuf, crate::media_split_temp::CacheLease>>> =
    LazyLock::new(std::sync::Mutex::default);

impl Driver {
    pub(super) async fn media_split_temp_fixture(
        &mut self,
        request: Value,
    ) -> Result<Value, String> {
        let root = self.root.clone();
        let owner = request["ownerId"].as_str().unwrap_or("101");
        let account = AccountGuard::open(&root, Some(owner))?;
        let staging = crate::temp_artifacts::staging_root_in(&root).map_err(error)?;
        match text(&request, "operation")? {
            "status" => serde_json::to_value(
                crate::media_split_temp::scan_at(&root, &account, &staging).await?,
            )
            .map_err(error),
            "clear" => serde_json::to_value(
                crate::media_split_temp::clear_at(&root, &account, &staging).await?,
            )
            .map_err(error),
            "key" => {
                let job: TransferJob =
                    serde_json::from_value(request["job"].clone()).map_err(error)?;
                let key_hex = crate::media_split::cache_key_for_job(&root, account.owner, &job)?
                    .ok_or("Not a split upload task")?;
                Ok(json!({"key_hex":key_hex}))
            }
            "claim" => {
                let key = text(&request, "keyHex")?;
                let lease = crate::media_split_temp::acquire_lease(&root, key)?;
                let id = child(&root, key)?;
                LEASES
                    .lock()
                    .map_err(|_| "Fixture lease registry unavailable")?
                    .insert(id, lease);
                Ok(json!(true))
            }
            "release" => {
                let id = child(&root, text(&request, "keyHex")?)?;
                LEASES
                    .lock()
                    .map_err(|_| "Fixture lease registry unavailable")?
                    .remove(&id)
                    .ok_or("Fixture lease missing")?;
                Ok(json!(true))
            }
            "receipt" => {
                let key = text(&request, "keyHex")?;
                if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err("Invalid fixture receipt key".into());
                }
                let store = Store::open(&root, account.owner)?;
                let id = format!("media:{key}");
                if let Some(value) = request.get("value") {
                    account.commit(|| store.put_record("media-split-v2", &id, value))?;
                }
                Ok(store
                    .record::<Value>("media-split-v2", &id)?
                    .unwrap_or(Value::Null))
            }
            _ => Err("Unknown split temporary fixture operation".into()),
        }
    }
}
