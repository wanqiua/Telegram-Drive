//! Original/HLS inventory validation, clearing and persisted cache limits.
use super::*;

pub const MAX_CACHE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

pub fn persisted_cache_limit_bytes(app: &tauri::AppHandle) -> u64 {
    let Ok(settings_path) = crate::app_paths::app_data_file(app, crate::app_paths::SETTINGS_FILE)
    else {
        return MAX_CACHE_BYTES;
    };
    let Some(gigabytes) = std::fs::read_to_string(settings_path)
        .ok()
        .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
        .and_then(|value| {
            value
                .pointer("/settings/transcodeCacheMaxGb")
                .and_then(serde_json::Value::as_u64)
        })
    else {
        return MAX_CACHE_BYTES;
    };
    gigabytes.clamp(1, 50) * 1024 * 1024 * 1024
}

/// Subdirectory name for the streaming cache inside app_data_dir.
/// Originals subdirectory.
pub(super) const ORIGINALS_DIR: &str = "originals";

/// HLS output subdirectory.
pub(super) const HLS_DIR: &str = "hls";

pub(super) fn validate_hls_output(output_dir: &Path) -> Result<(), String> {
    let playlist_path = output_dir.join("index.m3u8");
    let playlist = std::fs::read_to_string(&playlist_path)
        .map_err(|error| format!("Failed to read HLS playlist: {error}"))?;

    if !playlist
        .lines()
        .any(|line| line.trim().starts_with("#EXTINF:"))
    {
        return Err("HLS playlist has no segments".to_string());
    }

    if !playlist.lines().any(|line| line.trim() == "#EXT-X-ENDLIST") {
        return Err("HLS playlist is incomplete".into());
    }

    let mut segment_count = 0usize;
    for line in playlist.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let segment_name = line.split('?').next().unwrap_or(line);
        let segment_path = Path::new(segment_name);
        if segment_path.components().count() != 1
            || segment_path.extension().and_then(|value| value.to_str()) != Some("ts")
        {
            return Err(format!(
                "HLS playlist contains an invalid segment path: {line}"
            ));
        }

        let metadata = std::fs::metadata(output_dir.join(segment_path))
            .map_err(|error| format!("HLS segment {segment_name} is unavailable: {error}"))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(format!("HLS segment {segment_name} is empty"));
        }
        segment_count += 1;
    }

    if segment_count == 0 {
        return Err("HLS playlist references no segment files".to_string());
    }

    Ok(())
}

pub(super) fn scan_transcode_cache(cache_root: &Path) -> Result<Vec<CacheEntry>, String> {
    let mut entries = Vec::new();
    let hls_root = cache_root.join(HLS_DIR);

    match std::fs::read_dir(&hls_root) {
        Ok(file_dirs) => {
            for file_entry in file_dirs {
                let file_entry = match file_entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        log::warn!("Transcode: Could not inspect an HLS cache entry: {error}");
                        continue;
                    }
                };
                let file_type = file_entry.file_type().map_err(|error| {
                    format!("Could not inspect an HLS cache item type: {error}")
                })?;
                if !file_type.is_dir() {
                    continue;
                }
                let file_key = file_entry.file_name().to_string_lossy().into_owned();
                let quality_dirs = std::fs::read_dir(file_entry.path())
                    .map_err(|error| format!("Could not read cached variants: {error}"))?;

                for quality_entry in quality_dirs {
                    let quality_entry = match quality_entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            log::warn!(
                                "Transcode: Could not inspect a cached quality entry: {error}"
                            );
                            continue;
                        }
                    };
                    let quality_type = quality_entry.file_type().map_err(|error| {
                        format!("Could not inspect a cached variant type: {error}")
                    })?;
                    if !quality_type.is_dir() {
                        continue;
                    }
                    let quality_path = quality_entry.path();
                    let mut size_bytes = 0u64;
                    let files = std::fs::read_dir(&quality_path)
                        .map_err(|error| format!("Could not read a cached variant: {error}"))?;
                    let mut observed_files = HashMap::new();
                    for file in files {
                        let file = match file {
                            Ok(entry) => entry,
                            Err(error) => {
                                log::warn!(
                                    "Transcode: Could not inspect a cached segment: {error}"
                                );
                                continue;
                            }
                        };
                        let file_type = file.file_type().map_err(|error| {
                            format!("Could not inspect a cached segment type: {error}")
                        })?;
                        if file_type.is_file() {
                            let metadata = file.metadata().map_err(|error| {
                                format!("Could not read cached segment metadata: {error}")
                            })?;
                            size_bytes = size_bytes.saturating_add(metadata.len());
                            observed_files.insert(
                                file.file_name().to_string_lossy().into_owned(),
                                metadata.len(),
                            );
                        }
                    }
                    entries.push(CacheEntry {
                        file_key: file_key.clone(),
                        quality: quality_entry.file_name().to_string_lossy().into_owned(),
                        size_bytes,
                        playlist_exists: validate_hls_inventory(&quality_path, &observed_files)
                            .is_ok(),
                    });
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Could not read the HLS cache directory: {error}")),
    }

    let originals_root = cache_root.join(ORIGINALS_DIR);
    match std::fs::read_dir(&originals_root) {
        Ok(originals) => {
            for original in originals {
                let original = match original {
                    Ok(entry) => entry,
                    Err(error) => {
                        log::warn!("Transcode: Could not inspect a cached original: {error}");
                        continue;
                    }
                };
                let file_type = original.file_type().map_err(|error| {
                    format!("Could not inspect a cached original type: {error}")
                })?;
                if !file_type.is_file() {
                    continue;
                }
                let metadata = original
                    .metadata()
                    .map_err(|error| format!("Could not read cached original metadata: {error}"))?;
                let path = original.path();
                entries.push(CacheEntry {
                    file_key: path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    quality: "original".to_string(),
                    size_bytes: metadata.len(),
                    playlist_exists: true,
                });
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Could not read the original media cache directory: {error}"
            ))
        }
    }

    entries.sort_by(|left, right| {
        left.file_key
            .cmp(&right.file_key)
            .then_with(|| left.quality.cmp(&right.quality))
    });
    Ok(entries)
}

pub(super) fn validate_hls_inventory(
    output_dir: &Path,
    observed_files: &HashMap<String, u64>,
) -> Result<(), String> {
    let playlist = std::fs::read_to_string(output_dir.join("index.m3u8"))
        .map_err(|error| format!("Failed to read HLS playlist: {error}"))?;
    if !playlist
        .lines()
        .any(|line| line.trim().starts_with("#EXTINF:"))
    {
        return Err("HLS playlist has no segments".to_string());
    }
    if !playlist.lines().any(|line| line.trim() == "#EXT-X-ENDLIST") {
        return Err("HLS playlist is incomplete".into());
    }

    let mut segment_count = 0usize;
    for line in playlist.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let segment_name = line.split('?').next().unwrap_or(line);
        let segment_path = Path::new(segment_name);
        if segment_path.components().count() != 1
            || segment_path.extension().and_then(|value| value.to_str()) != Some("ts")
        {
            return Err(format!(
                "HLS playlist contains an invalid segment path: {line}"
            ));
        }
        if observed_files.get(segment_name).copied().unwrap_or(0) == 0 {
            return Err(format!(
                "HLS segment {segment_name} is unavailable or empty"
            ));
        }
        segment_count += 1;
    }
    if segment_count == 0 {
        return Err("HLS playlist references no segment files".to_string());
    }
    Ok(())
}

pub(super) fn validate_cache_component(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(format!("Invalid {label} for transcode cache operation"));
    }
    Ok(())
}

pub(super) fn remove_cache_path(path: &Path) -> Result<bool, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("Could not inspect a cache item: {error}")),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path)
            .map_err(|error| format!("Could not remove a cache directory: {error}"))?;
    } else {
        std::fs::remove_file(path)
            .map_err(|error| format!("Could not remove a cache file: {error}"))?;
    }
    Ok(true)
}

pub(super) fn cache_directory_is_empty(path: &Path) -> Result<bool, String> {
    match std::fs::read_dir(path) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(format!(
            "Could not inspect the remaining cache entries: {error}"
        )),
    }
}

pub(super) fn clear_all_transcode_cache(cache_root: &Path) -> Result<String, String> {
    let mut removed_count = 0u64;
    let mut failures = Vec::new();
    for directory in [
        cache_root.join(HLS_DIR),
        cache_root.join(ORIGINALS_DIR),
        cache_root.join("fmp4"),
    ] {
        match std::fs::read_dir(&directory) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => match remove_cache_path(&entry.path()) {
                            Ok(true) => removed_count += 1,
                            Ok(false) => {}
                            Err(error) => failures.push(error),
                        },
                        Err(error) => {
                            failures.push(format!("Could not read a cache item: {error}"))
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failures.push(format!("Could not read a cache directory: {error}")),
        }
    }
    if failures.is_empty() {
        log::info!("Transcode: Cleared all cache ({} entries)", removed_count);
        Ok(format!(
            "Cleared all transcode cache ({} entries)",
            removed_count
        ))
    } else {
        Err(format!(
            "Transcode cache was only partially cleared ({} entries removed): {}",
            removed_count, failures[0]
        ))
    }
}

pub(super) fn clear_file_transcode_cache(
    cache_root: &Path,
    file_key: &str,
) -> Result<String, String> {
    validate_cache_component(file_key, "file key")?;
    remove_cache_path(&cache_root.join(HLS_DIR).join(file_key))?;
    remove_cache_path(&cache_root.join("fmp4").join(file_key))?;
    remove_cache_path(
        &cache_root
            .join(ORIGINALS_DIR)
            .join(format!("{file_key}.mp4")),
    )?;
    log::info!("Transcode: Cleared cache for a file");
    Ok("Cleared cache for the selected file".to_string())
}

pub(super) fn clear_variant_transcode_cache(
    cache_root: &Path,
    file_key: &str,
    quality: &str,
) -> Result<String, String> {
    validate_cache_component(file_key, "file key")?;
    validate_cache_component(quality, "quality")?;
    if !QUALITY_PRESETS.iter().any(|preset| preset.label == quality) {
        return Err("Unknown transcode quality".to_string());
    }

    let file_directory = cache_root.join(HLS_DIR).join(file_key);
    remove_cache_path(&file_directory.join(quality))?;
    if cache_directory_is_empty(&file_directory)? {
        remove_cache_path(&file_directory)?;
        remove_cache_path(
            &cache_root
                .join(ORIGINALS_DIR)
                .join(format!("{file_key}.mp4")),
        )?;
    }
    log::info!("Transcode: Cleared one cached quality variant");
    Ok(format!("Cleared {quality} variant for the selected file"))
}

pub(super) fn estimate_bandwidth(output_dir: &Path) -> Option<u32> {
    let playlist = output_dir.join("index.m3u8");
    let content = std::fs::read_to_string(&playlist).ok()?;

    // Sum up segment sizes and find total duration from EXTINF tags
    let mut total_bytes = 0u64;
    let mut total_duration = 0f64;

    for line in content.lines() {
        let line = line.trim();
        if line.starts_with("#EXTINF:") {
            let dur_str = line
                .trim_start_matches("#EXTINF:")
                .split(',')
                .next()
                .unwrap_or("0");
            total_duration += dur_str.parse::<f64>().unwrap_or(0.0);
        } else if line.ends_with(".ts") {
            let seg_path = output_dir.join(line);
            if let Ok(meta) = std::fs::metadata(&seg_path) {
                total_bytes += meta.len();
            }
        }
    }

    if total_duration > 0.0 {
        Some(((total_bytes as f64 * 8.0) / total_duration) as u32)
    } else {
        None
    }
}

// ── HLS Serving Routes (Phase 4) ────────────────────────────────────────
