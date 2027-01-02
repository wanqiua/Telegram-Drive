//! reports routes and boundary mapping for the loopback REST API.
use super::*;

#[derive(Serialize)]
pub(super) struct FolderStat {
    id: Option<i64>,
    name: String,
    file_count: usize,
    size_bytes: u64,
}

#[derive(Serialize)]
pub(super) struct MimeStat {
    mime_type: String,
    file_count: usize,
    size_bytes: u64,
}

#[derive(Serialize)]
pub(super) struct StorageStatsResponse {
    total_storage_used_bytes: u64,
    total_file_count: usize,
    /// False when a folder holds more files than one listing covers.
    complete: bool,
    folders: Vec<FolderStat>,
    mime_types: Vec<MimeStat>,
}

/// Every folder with its complete listing, for the account-wide reports.
pub(super) async fn report_listings(
    cache_dirs: &CacheDirs,
    state: &TelegramState,
    refresh: Option<bool>,
) -> Result<
    (
        AccountGuard,
        Vec<(api_catalog::Folder, api_catalog::Listing)>,
    ),
    HttpResponse,
> {
    let account = api_account(&cache_dirs.account_root).map_err(|response| *response)?;
    if refresh == Some(true) {
        api_catalog::invalidate(account.owner);
    }
    let folders = api_catalog::folders(&account, state)
        .await
        .map_err(catalog_error)?;
    let mut listings = Vec::with_capacity(folders.len());
    for folder in folders.iter() {
        let listing = api_catalog::listing(&account, state, folder.id)
            .await
            .map_err(catalog_error)?;
        listings.push((folder.clone(), listing));
    }
    Ok((account, listings))
}

#[get("/api/v1/storage/stats")]
pub(super) async fn api_storage_stats(
    req: HttpRequest,
    query: web::Query<RefreshQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let (account, listings) =
        match report_listings(&cache_dirs, tg_state.get_ref(), query.refresh).await {
            Ok(listings) => listings,
            Err(error) => return error,
        };

    let mut total_storage_used_bytes: u64 = 0;
    let mut total_file_count: usize = 0;
    let mut complete = true;
    let mut folder_stats = Vec::new();
    let mut mime_map: HashMap<String, (usize, u64)> = HashMap::new();

    for (folder, listing) in listings {
        let mut file_count = 0;
        let mut size_bytes: u64 = 0;
        for file in listing.files.iter().filter(|file| file.is_document) {
            file_count += 1;
            size_bytes = size_bytes.saturating_add(file.size);
            let mime = file
                .mime_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let entry = mime_map.entry(mime).or_insert((0, 0));
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(file.size);
        }
        complete &= listing.complete;
        total_storage_used_bytes = total_storage_used_bytes.saturating_add(size_bytes);
        total_file_count += file_count;
        folder_stats.push(FolderStat {
            id: folder.id,
            name: folder.name,
            file_count,
            size_bytes,
        });
    }

    let mut mime_types: Vec<MimeStat> = mime_map
        .into_iter()
        .map(|(mime_type, (file_count, size_bytes))| MimeStat {
            mime_type,
            file_count,
            size_bytes,
        })
        .collect();
    mime_types.sort_by(|a, b| a.mime_type.cmp(&b.mime_type));

    account_response(
        &account,
        HttpResponse::Ok().json(StorageStatsResponse {
            total_storage_used_bytes,
            total_file_count,
            complete,
            folders: folder_stats,
            mime_types,
        }),
    )
}

#[derive(Serialize)]
pub(super) struct DuplicateGroup {
    match_kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_sha256: Option<String>,
    name: String,
    size: u64,
    files: Vec<ApiFile>,
}

#[get("/api/v1/storage/duplicates")]
pub(super) async fn api_storage_duplicates(
    req: HttpRequest,
    query: web::Query<RefreshQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let (account, listings) =
        match report_listings(&cache_dirs, tg_state.get_ref(), query.refresh).await {
            Ok(listings) => listings,
            Err(error) => return error,
        };

    let complete = listings.iter().all(|(_, listing)| listing.complete);
    let owner = account.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Vec<DuplicateGroup>, String> {
        use crate::workspace::content_hash::{classify, Candidate};
        owner.validate()?;
        let store = crate::workspace::store::Store::open(&owner.root, owner.owner)?;
        let files = listings
            .iter()
            .flat_map(|(_, listing)| listing.files.iter())
            .filter(|f| f.is_document)
            .collect::<Vec<_>>();
        let candidates = files
            .iter()
            .map(|file| Candidate {
                key: crate::workspace::store::file_key(file.folder_id, file.id),
                // Preserve REST's case-sensitive uploaded-name comparison on a rename.
                name: file.document_name.clone(),
                size: file.size,
                document_id: file.document_id.filter(|_| !file.encrypted),
            })
            .collect::<Vec<_>>();
        let mut duplicates = classify(&store, &candidates)?
            .into_iter()
            .map(|group| {
                let first = files[group.entries[0]];
                DuplicateGroup {
                    name: first.document_name.clone(),
                    size: first.size,
                    match_kind: group.kind(),
                    content_sha256: group.sha256,
                    files: group
                        .entries
                        .into_iter()
                        .map(|i| files[i].clone())
                        .collect(),
                }
            })
            .collect::<Vec<_>>();
        duplicates.sort_by(|a, b| (&a.name, a.size).cmp(&(&b.name, b.size)));
        Ok(duplicates)
    })
    .await;
    match result {
        Ok(Ok(duplicates)) => inventory_array(&account, complete, duplicates),
        _ => account_response(
            &account,
            json_error(
                "STORAGE_UNAVAILABLE",
                "Could not read the account inventory",
                500,
            ),
        ),
    }
}

#[get("/api/v1/folders/empty")]
pub(super) async fn api_empty_folders(
    req: HttpRequest,
    query: web::Query<RefreshQuery>,
    tg_state: web::Data<Arc<TelegramState>>,
    api_state: web::Data<ApiState>,
    cache_dirs: web::Data<CacheDirs>,
) -> impl Responder {
    if let Err(e) = check_auth(&req, &api_state) {
        return *e;
    }
    let (account, listings) =
        match report_listings(&cache_dirs, tg_state.get_ref(), query.refresh).await {
            Ok(listings) => listings,
            Err(error) => return error,
        };

    // Empty means no file anywhere in the folder, not only at its newest
    // message. Saved Messages is not a folder that can be removed.
    let complete = listings.iter().all(|(_, listing)| listing.complete);
    let empty_folders: Vec<FolderMetadata> = listings
        .into_iter()
        .filter(|(_, listing)| listing.complete && listing.files.is_empty())
        .filter_map(|(folder, _)| {
            folder.id.map(|id| FolderMetadata {
                id,
                name: folder.name,
                parent_id: None,
                username: None,
                is_public: false,
                group_id: None,
                display_order: 0,
            })
        })
        .collect();

    inventory_array(&account, complete, empty_folders)
}
