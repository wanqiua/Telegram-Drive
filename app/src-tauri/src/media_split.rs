//! Remux oversized ordinary media into independently playable files and publish as media groups.
use crate::{
    bandwidth::BandwidthReservation,
    commands::fs::{
        emit_upload_event, inferred_mime_type, send_upload_stream, spawn_upload_progress,
        ProgressReader, SentParts, UploadCancellation, UploadStreamSpec,
    },
    commands::utils::resolve_peer,
    resumable_upload::{
        parts_unusable, session_key, ResumableUpload, SourceFingerprint, RESUMABLE_FROM_BYTES,
    },
    upload_publication::{self, UploadedDocumentRef},
    vpn_optimizer::backoff_ms,
    workspace::AccountGuard,
    TelegramState,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use tauri::Manager;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::{process::Command, sync::oneshot};

pub(crate) const PART_LIMIT: u64 = 1_950_000_000;
const RECEIPT_KIND: &str = "media-split-v2";
static SPLITTER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
mod grouping;
pub(crate) use grouping::*;
mod planning;
mod process;

tokio::task_local! {
    static ACTIVE_CACHE_LEASE: crate::media_split_temp::CacheLease;
    static ACTIVE_RESERVATION: crate::media_split_storage::Reservation;
    static ACTIVE_WORKSPACE: PathBuf;
}

pub(crate) fn eligible(path: &str, size: u64, mode: &str, sync: bool) -> bool {
    #[cfg(feature = "native-e2e")]
    let maximum = crate::native_e2e::split_remote::upload_part_limit()
        .unwrap_or(crate::crypto::policy::TELEGRAM_MAX_FILE_SIZE);
    #[cfg(not(feature = "native-e2e"))]
    let maximum = crate::crypto::policy::TELEGRAM_MAX_FILE_SIZE;
    mode == "standard" && !sync && size > maximum && media_extension(path).is_some()
}

pub(crate) fn is_mp4_family_ext(ext: &str) -> bool {
    matches!(ext, "mp4" | "m4v" | "mov")
}

#[allow(dead_code)]
pub(crate) struct Parts {
    pub paths: Vec<PathBuf>,
    root: PathBuf,
}

impl Drop for Parts {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
async fn output(
    command: &mut Command,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<Vec<u8>, String> {
    process::run(command, cancel, account, |mut stdout| async move {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| error.to_string())?;
        if bytes.len() > 1_048_576 {
            return Err("MEDIA_SPLIT_OUTPUT_TOO_LARGE".into());
        }
        Ok(bytes)
    })
    .await
}
pub(crate) async fn duration(
    ffmpeg: &Path,
    path: &Path,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<f64, String> {
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let bytes = output(
        Command::new(probe)
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(path),
        cancel,
        account,
    )
    .await?;
    let seconds = String::from_utf8_lossy(&bytes)
        .trim()
        .parse::<f64>()
        .map_err(|_| "MEDIA_SPLIT_DURATION_UNAVAILABLE")?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("MEDIA_SPLIT_DURATION_UNAVAILABLE".into());
    }
    Ok(seconds)
}

pub(crate) fn plan_batches(count: usize) -> Vec<std::ops::Range<usize>> {
    if count == 0 {
        return Vec::new();
    }
    if count <= 10 {
        return std::iter::once(0..count).collect();
    }
    let mut batches = Vec::new();
    let mut start = 0;
    while start < count {
        let remaining = count - start;
        if remaining <= 10 {
            batches.push(start..count);
            break;
        }
        if remaining == 11 {
            batches.push(start..start + 9);
            batches.push(start + 9..count);
            break;
        }
        batches.push(start..start + 10);
        start += 10;
    }
    batches
}

fn uniform_cut_times(seconds: f64, part_count: usize) -> Vec<f64> {
    if part_count <= 1 {
        return Vec::new();
    }
    (1..part_count)
        .map(|index| (seconds * (index as f64) / (part_count as f64)).clamp(0.05, seconds - 0.05))
        .collect()
}

fn interpolate_cut_times(knots: &[(f64, f64)], total_seconds: f64, part_count: usize) -> Vec<f64> {
    if part_count <= 1 {
        return Vec::new();
    }
    let Some(&(_, total_bytes)) = knots.last() else {
        return uniform_cut_times(total_seconds, part_count);
    };
    if total_bytes <= 0.0 || knots.len() < 2 {
        return uniform_cut_times(total_seconds, part_count);
    }
    let mut cuts = Vec::with_capacity(part_count - 1);
    let min_time = 0.05_f64.min(total_seconds * 0.1);
    let max_time = (total_seconds - 0.05).max(min_time + 0.05);
    let min_gap = ((max_time - min_time) / (part_count as f64 * 4.0)).clamp(0.05, 0.25);
    for index in 1..part_count {
        let target = total_bytes * (index as f64) / (part_count as f64);
        let mut interpolated = total_seconds * (index as f64) / (part_count as f64);
        for window in knots.windows(2) {
            let (t0, b0) = window[0];
            let (t1, b1) = window[1];
            if target <= b1 || (b1 - total_bytes).abs() < 1.0 {
                let span = (b1 - b0).max(1.0);
                let ratio = ((target - b0) / span).clamp(0.0, 1.0);
                interpolated = t0 + (t1 - t0) * ratio;
                break;
            }
        }
        let low = cuts.last().map(|prev| prev + min_gap).unwrap_or(min_time);
        let high = (max_time - min_gap * ((part_count - 1 - index) as f64)).max(low);
        cuts.push(interpolated.clamp(low, high));
    }
    cuts
}

async fn split_into_dir(
    ffmpeg: &Path,
    path: &Path,
    limit: u64,
    root: &Path,
    split_id: &str,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<Vec<PathBuf>, String> {
    let original = SourceFingerprint::of(path).await?;
    let seconds = duration(ffmpeg, path, cancel, account).await?;
    let ext =
        media_extension(path.to_str().ok_or("Invalid source path")?).ok_or("Unsupported media")?;

    let mut part_count = (original.bytes.div_ceil(limit).max(2)) as usize;
    if part_count > 128 {
        return Err("MEDIA_SPLIT_PART_LIMIT".into());
    }
    let mut cut_times = uniform_cut_times(seconds, part_count);
    let mut rebalances_at_count = 0usize;
    let mut prev_max_size = u64::MAX;

    for _attempt in 0..12 {
        for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
            let file = entry.map_err(|e| e.to_string())?.path();
            if file.is_file()
                && file
                    .file_name()
                    .is_none_or(|name| name != crate::media_split_temp::OWNER_FILE)
            {
                std::fs::remove_file(file).map_err(|e| e.to_string())?;
            }
        }
        let pattern = root.join(format!("segment-%03d.{ext}"));
        let times_arg = cut_times
            .iter()
            .map(|value| format!("{value:.3}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut command = Command::new(ffmpeg);
        command
            .args(["-hide_banner", "-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0", "-c", "copy", "-f", "segment", "-segment_times"])
            .arg(&times_arg)
            .args(["-reset_timestamps", "1", "-avoid_negative_ts", "make_zero"]);
        if is_mp4_family_ext(&ext) {
            command.args(["-segment_format_options", "movflags=+faststart"]);
        }
        command.arg(&pattern);
        output(&mut command, cancel, account).await?;

        let mut paths: Vec<PathBuf> = std::fs::read_dir(root)
            .map_err(|e| e.to_string())?
            .map(|entry| entry.map(|v| v.path()).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|entry| {
                entry.is_file()
                    && entry
                        .file_name()
                        .is_none_or(|name| name != crate::media_split_temp::OWNER_FILE)
            })
            .collect();
        paths.sort();
        if paths.is_empty() || paths.len() > 128 {
            return Err("MEDIA_SPLIT_PART_LIMIT".into());
        }
        let mut sizes = Vec::with_capacity(paths.len());
        let mut max_size = 0u64;
        let mut valid = true;
        for part in &paths {
            let size = std::fs::metadata(part).map_err(|e| e.to_string())?.len();
            sizes.push(size);
            max_size = max_size.max(size);
            valid &= size > 0 && size <= limit;
        }
        let min_size = sizes.iter().copied().min().unwrap_or(0);
        let balanced = paths.len() == part_count
            && min_size > 0
            && max_size <= min_size.saturating_mul(13) / 10;
        if valid
            && paths.len() >= 2
            && (balanced
                || rebalances_at_count >= 3
                || (rebalances_at_count > 0 && max_size >= prev_max_size))
        {
            if SourceFingerprint::of(path).await? != original {
                return Err("MEDIA_SPLIT_SOURCE_CHANGED".into());
            }
            let count = paths.len();
            for (index, part) in paths.iter_mut().enumerate() {
                let named = root.join(format!(
                    "tdsplit_{split_id}_{:03}_of_{count:03}.{ext}",
                    index + 1
                ));
                std::fs::rename(&*part, &named).map_err(|e| e.to_string())?;
                *part = named;
            }
            return Ok(paths);
        }

        let mut knots = vec![(0.0_f64, 0.0_f64)];
        let mut cum_time = 0.0_f64;
        let mut cum_bytes = 0.0_f64;
        let mut probed_ok = true;
        for (part, size) in paths.iter().zip(sizes.iter()) {
            match duration(ffmpeg, part, cancel, account).await {
                Ok(part_secs) => {
                    cum_time += part_secs;
                    cum_bytes += *size as f64;
                    knots.push((cum_time, cum_bytes));
                }
                Err(_) => {
                    probed_ok = false;
                    break;
                }
            }
        }
        let remuxed_total: u64 = sizes.iter().copied().sum();
        let total_for_interp = if probed_ok && cum_time > 0.0 {
            cum_time
        } else {
            seconds
        };

        let must_add_part = !valid
            && (remuxed_total > limit.saturating_mul(part_count as u64)
                || rebalances_at_count >= 3
                || (rebalances_at_count > 0 && max_size >= prev_max_size));

        if must_add_part {
            let min_needed = (remuxed_total.div_ceil(limit) as usize).max(part_count + 1);
            if min_needed > 128 {
                return Err("MEDIA_SPLIT_PART_LIMIT".into());
            }
            part_count = min_needed;
            rebalances_at_count = 0;
            prev_max_size = u64::MAX;
            cut_times = if probed_ok {
                interpolate_cut_times(&knots, total_for_interp, part_count)
            } else {
                uniform_cut_times(seconds, part_count)
            };
        } else {
            rebalances_at_count += 1;
            prev_max_size = max_size;
            let next_cuts = if probed_ok {
                interpolate_cut_times(&knots, total_for_interp, part_count)
            } else {
                uniform_cut_times(seconds, part_count)
            };
            let max_delta = cut_times
                .iter()
                .zip(next_cuts.iter())
                .map(|(old, new)| (old - new).abs())
                .fold(0.0_f64, f64::max);
            if max_delta < 0.05 && !valid {
                if part_count + 1 > 128 {
                    return Err("MEDIA_SPLIT_PART_LIMIT".into());
                }
                part_count += 1;
                rebalances_at_count = 0;
                prev_max_size = u64::MAX;
                cut_times = if probed_ok {
                    interpolate_cut_times(&knots, total_for_interp, part_count)
                } else {
                    uniform_cut_times(seconds, part_count)
                };
            } else {
                cut_times = next_cuts;
            }
        }
    }

    Err(
        "MEDIA_SPLIT_KEYFRAME_TOO_LARGE: A single keyframe interval exceeds the upload limit"
            .into(),
    )
}

#[allow(dead_code)]
pub(crate) async fn prepare(
    ffmpeg: &Path,
    path: &Path,
    limit: u64,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<Parts, String> {
    let _permit = tokio::select! {
        permit = SPLITTER.acquire() => permit.map_err(|_| "MEDIA_SPLIT_UNAVAILABLE")?,
        _ = &mut *cancel => return Err("Transfer cancelled".into()),
        _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
    };
    let parent = crate::temp_artifacts::staging_root().map_err(|e| e.to_string())?;
    let root = parent.join(format!("media-segments-{}", uuid::Uuid::new_v4()));
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&root).map_err(|e| e.to_string())?;
    let mut parts = Parts {
        paths: Vec::new(),
        root,
    };
    let fingerprint = SourceFingerprint::of(path).await?;
    let identity = Sha256::digest(format!("{}:{fingerprint:?}", path.display()).as_bytes());
    let identity = format!("{identity:x}");
    parts.paths = split_into_dir(
        ffmpeg,
        path,
        limit,
        &parts.root,
        &identity[..8],
        cancel,
        account,
    )
    .await?;
    Ok(parts)
}

async fn fast_source_digest(
    path: &Path,
    size: u64,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<String, String> {
    const SAMPLE_BYTES: usize = 1024 * 1024;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    let mut offsets = vec![0u64];
    if size > (SAMPLE_BYTES as u64) * 2 {
        offsets.push(size / 2);
    }
    if size > SAMPLE_BYTES as u64 {
        offsets.push(size.saturating_sub(SAMPLE_BYTES as u64));
    }
    let mut buf = vec![0u8; SAMPLE_BYTES];
    for offset in offsets {
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|e| e.to_string())?;
        let mut remaining = (size.saturating_sub(offset)).min(SAMPLE_BYTES as u64) as usize;
        let mut filled = 0usize;
        while remaining > 0 {
            let read = tokio::select! {
                value = file.read(&mut buf[filled..filled + remaining]) => value.map_err(|e| e.to_string())?,
                _ = &mut *cancel => return Err("Transfer cancelled".into()),
                _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
            };
            if read == 0 {
                break;
            }
            account.validate()?;
            filled += read;
            remaining -= read;
        }
        hasher.update(&buf[..filled]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PartSpan {
    pub start_time: f64,
    pub end_time: f64,
    pub expected_max_bytes: u64,
    #[serde(default)]
    pub ranges: Vec<StreamRange>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StreamDescriptor {
    pub index: u32,
    pub kind: String,
    pub numerator: i64,
    pub denominator: i64,
    pub attachment: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct StreamRange {
    pub stream: u32,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub dts: bool,
    #[serde(default)]
    pub packets: u64,
    #[serde(default)]
    pub packet_digest: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SplitPlan {
    pub version: u32,
    pub source_start_time: f64,
    pub source_end_time: f64,
    pub primary_stream: u32,
    pub parts: Vec<PartSpan>,
    #[serde(default)]
    pub streams: Vec<StreamDescriptor>,
}

impl SplitPlan {
    fn validate(&self, count: usize, limit: u64) -> Result<(), String> {
        if self.version != 1
            || !(2..=128).contains(&count)
            || self.parts.len() != count
            || !self.source_start_time.is_finite()
            || !self.source_end_time.is_finite()
            || self.source_end_time <= self.source_start_time
        {
            return Err("MEDIA_SPLIT_PLAN_INVALID".into());
        }
        let mut indexes = std::collections::HashSet::new();
        if self.streams.is_empty()
            || self.streams.len() > 64
            || self.streams.iter().any(|stream| {
                stream.numerator <= 0 || stream.denominator <= 0 || !indexes.insert(stream.index)
            })
            || !self.streams.iter().any(|stream| {
                stream.index == self.primary_stream
                    && !stream.attachment
                    && matches!(stream.kind.as_str(), "audio" | "video")
            })
        {
            return Err("MEDIA_SPLIT_PLAN_INVALID".into());
        }
        let mut previous = self.source_start_time;
        for (index, part) in self.parts.iter().enumerate() {
            if !part.start_time.is_finite()
                || !part.end_time.is_finite()
                || (part.start_time - previous).abs() > 0.000_001
                || part.end_time <= part.start_time
                || part.end_time > self.source_end_time + 0.000_001
                || part.expected_max_bytes == 0
                || part.expected_max_bytes > limit
            {
                return Err("MEDIA_SPLIT_PLAN_INVALID".into());
            }
            if part.ranges.len() != self.streams.len() {
                return Err("MEDIA_SPLIT_PLAN_INVALID".into());
            }
            for (stream_index, (stream, range)) in self.streams.iter().zip(&part.ranges).enumerate()
            {
                let previous_end = if index == 0 {
                    None
                } else {
                    self.parts[index - 1].ranges[stream_index].end
                };
                if range.stream != stream.index
                    || range.dts != (stream.kind == "video")
                    || range.start != previous_end
                    || (index + 1 == count && range.end.is_some())
                    || (index + 1 < count && !stream.attachment && range.end.is_none())
                    || (stream.attachment && (range.start.is_some() || range.end.is_some()))
                    || range
                        .start
                        .zip(range.end)
                        .is_some_and(|(start, end)| start >= end)
                    || range.packet_digest.len() != 64
                    || !range
                        .packet_digest
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit())
                    || (stream.index == self.primary_stream && range.packets == 0)
                {
                    return Err("MEDIA_SPLIT_PLAN_INVALID".into());
                }
            }
            previous = part.end_time;
        }
        if (previous - self.source_end_time).abs() > 0.000_001 {
            return Err("MEDIA_SPLIT_PLAN_INVALID".into());
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Receipt {
    source: SourceFingerprint,
    source_digest: String,
    part_names: Vec<String>,
    part_sizes: Vec<u64>,
    uploaded_docs: Vec<Option<UploadedDocumentRef>>,
    batch_message_ids: Vec<Option<Vec<i32>>>,
    uncertain_batch: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<SplitPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staging_directory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged_modified_ns: Option<i64>,
}

/// Cleanup runs inside its own blocking worker. Read recovery metadata without
/// opening/migrating the workspace store or changing a transfer record.
pub(crate) fn can_regenerate_cache_at(
    account: &AccountGuard,
    key_hex: &str,
    directory: &Path,
) -> Result<bool, String> {
    use std::io::{Read, Seek};
    account.validate()?;
    if key_hex.len() != 64 || !key_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let read_small = |path: &Path, limit: u64| -> Result<Vec<u8>, String> {
        let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err("UNSAFE_ENTRY".into());
            }
        }
        if !metadata.is_file() || metadata.is_symlink() || metadata.len() > limit {
            return Err("UNSAFE_ENTRY".into());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > limit {
            return Err("UNSAFE_ENTRY".into());
        }
        Ok(bytes)
    };
    let owner: serde_json::Value =
        match read_small(&directory.join(crate::media_split_temp::OWNER_FILE), 65_536)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
        {
            Ok(value) => value,
            Err(_) => return Ok(false),
        };
    let Some(owner_root) = owner["app_root"].as_str().map(PathBuf::from) else {
        return Ok(false);
    };
    let Some(source) = owner["source"].as_str().map(PathBuf::from) else {
        return Ok(false);
    };
    if owner["version"] != 1
        || owner["owner_id"] != account.owner
        || owner["key_hex"].as_str() != Some(key_hex)
        || owner_root.canonicalize().ok() != account.root.canonicalize().ok()
    {
        return Ok(false);
    }
    let database_path = account
        .root
        .join("workspace")
        .join(account.owner.to_string())
        .join("workspace.db");
    let metadata = match std::fs::symlink_metadata(&database_path) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    if !metadata.is_file() || metadata.is_symlink() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Ok(false);
        }
    }
    let mut database = sqlite::Connection::open_with_flags(
        database_path,
        sqlite::OpenFlags::new().with_read_only(),
    )
    .map_err(|error| error.to_string())?;
    database
        .set_busy_timeout(500)
        .map_err(|error| error.to_string())?;
    let mut query = database
        .prepare("SELECT value FROM workspace_records WHERE kind=? AND id=?")
        .map_err(|error| error.to_string())?;
    query
        .bind((1, RECEIPT_KIND))
        .map_err(|error| error.to_string())?;
    query
        .bind((2, format!("media:{key_hex}").as_str()))
        .map_err(|error| error.to_string())?;
    if query.next().map_err(|error| error.to_string())? != sqlite::State::Row {
        return Ok(false);
    }
    let bytes = query
        .read::<String, _>(0)
        .map_err(|error| error.to_string())?;
    if bytes.len() > 2_097_152 {
        return Ok(false);
    }
    let value: serde_json::Value =
        serde_json::from_str(&bytes).map_err(|error| error.to_string())?;
    if !value["plan"].is_object() {
        return Ok(false);
    }
    let receipt: Receipt = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let Some(extension) = receipt
        .part_names
        .first()
        .and_then(|name| media_extension(name))
    else {
        return Ok(false);
    };
    validate_receipt(&receipt, PART_LIMIT, &extension)?;
    let fingerprint = |metadata: &std::fs::Metadata| SourceFingerprint {
        bytes: metadata.len(),
        modified_ns: metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|elapsed| i64::try_from(elapsed.as_nanos()).ok()),
    };
    let metadata = match std::fs::metadata(&source) {
        Ok(value) if value.is_file() => value,
        _ => return Ok(false),
    };
    if fingerprint(&metadata) != receipt.source {
        return Ok(false);
    }
    let mut file = match std::fs::File::open(&source) {
        Ok(file) => file,
        Err(_) => return Ok(false),
    };
    const SAMPLE: u64 = 1_048_576;
    let mut offsets = vec![0];
    if receipt.source.bytes > SAMPLE * 2 {
        offsets.push(receipt.source.bytes / 2);
    }
    if receipt.source.bytes > SAMPLE {
        offsets.push(receipt.source.bytes.saturating_sub(SAMPLE));
    }
    let mut hasher = Sha256::new();
    hasher.update(receipt.source.bytes.to_le_bytes());
    let mut buffer = vec![0_u8; SAMPLE as usize];
    for offset in offsets {
        file.seek(std::io::SeekFrom::Start(offset))
            .map_err(|error| error.to_string())?;
        let expected = receipt.source.bytes.saturating_sub(offset).min(SAMPLE) as usize;
        let mut filled = 0;
        while filled < expected {
            let read = file
                .read(&mut buffer[filled..expected])
                .map_err(|error| error.to_string())?;
            if read == 0 {
                return Ok(false);
            }
            filled += read;
        }
        hasher.update(&buffer[..filled]);
    }
    account.validate()?;
    Ok(
        fingerprint(&file.metadata().map_err(|error| error.to_string())?) == receipt.source
            && format!("{:x}", hasher.finalize()) == receipt.source_digest,
    )
}

fn validate_receipt(receipt: &Receipt, part_limit: u64, ext: &str) -> Result<(), String> {
    let invalid = || "MEDIA_SPLIT_RECEIPT_INVALID".to_owned();
    let count = receipt.part_names.len();
    if receipt.plan.is_none() && receipt.part_sizes.contains(&0) {
        return Err("MEDIA_SPLIT_LEGACY_PLAN_UNAVAILABLE".into());
    }
    if !(2..=128).contains(&count)
        || receipt.part_sizes.len() != count
        || receipt.uploaded_docs.len() != count
        || receipt.source.bytes == 0
        || receipt.source_digest.len() != 64
        || !receipt
            .source_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    if let Some(plan) = &receipt.plan {
        plan.validate(count, part_limit)?;
    }
    let batches = plan_batches(count);
    if receipt.batch_message_ids.len() != batches.len() {
        return Err(invalid());
    }
    let mut names = std::collections::HashSet::new();
    let mut documents = std::collections::HashSet::new();
    for (index, ((name, size), document)) in receipt
        .part_names
        .iter()
        .zip(&receipt.part_sizes)
        .zip(&receipt.uploaded_docs)
        .enumerate()
    {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(std::path::Component::Normal(_)))
            || components.next().is_some()
            || name.contains('/')
            || name.contains('\\')
            || !names.insert(name)
            || (*size == 0 && (receipt.plan.is_none() || document.is_some()))
            || *size > part_limit
            || parse_split_part_name(name).is_none_or(|part| {
                part.part_index != index + 1 || part.total_parts != count || part.ext_lower != ext
            })
        {
            return Err(invalid());
        }
        if let Some(document) = document {
            if document.id <= 0 || document.size != *size || !documents.insert(document.id) {
                return Err(invalid());
            }
        }
    }
    let complete = receipt.uploaded_docs.iter().all(Option::is_some);
    let mut messages = std::collections::HashSet::new();
    let mut pending = false;
    let mut confirmed = 0;
    for (range, ids) in batches.iter().zip(&receipt.batch_message_ids) {
        if let Some(ids) = ids {
            if pending
                || range
                    .clone()
                    .any(|index| receipt.uploaded_docs[index].is_none())
                || ids.len() != range.len()
                || ids.iter().any(|id| *id <= 0 || !messages.insert(*id))
            {
                return Err(invalid());
            }
            confirmed += 1;
        } else {
            pending = true;
        }
    }
    if receipt.uncertain_batch.is_some_and(|batch| {
        !complete
            || batch >= batches.len()
            || batch != confirmed
            || receipt.batch_message_ids[batch].is_some()
    }) {
        return Err(invalid());
    }
    Ok(())
}

fn part_limit() -> u64 {
    #[cfg(feature = "native-e2e")]
    if let Some(limit) = crate::native_e2e::split_remote::upload_part_limit() {
        return limit;
    }
    PART_LIMIT
}

fn upload_key(
    request: &crate::commands::fs::LocalUpload,
    account: &AccountGuard,
    limit: u64,
    ext: &str,
) -> Result<String, String> {
    cache_key(
        account.owner,
        &account.root,
        request.transfer_id.as_deref().unwrap_or_default(),
        request.options.folder_id,
        &request.path,
        (
            limit,
            ext,
            request
                .options
                .video_upload_mode
                .as_deref()
                .unwrap_or("media"),
        ),
    )
}

fn cache_key(
    owner: i64,
    root: &Path,
    transfer: &str,
    folder: Option<i64>,
    path: &str,
    media: (u64, &str, &str),
) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(owner, root, transfer, folder, path, media.0, media.1, media.2))
                .map_err(|error| error.to_string())?
        )
    ))
}

/// Recover the directory identity of pre-manifest local uploads without
/// changing their durable task or media publication receipts.
pub(crate) fn cache_key_for_job(
    root: &Path,
    owner: i64,
    job: &crate::transfer_engine::TransferJob,
) -> Result<Option<String>, String> {
    if job.kind != crate::transfer_engine::TransferKind::LocalUpload
        || job.direction != crate::transfer_engine::TransferDirection::Upload
        || job.protection_mode.as_deref().unwrap_or("standard") != "standard"
        || job.sync_path.is_some()
    {
        return Ok(None);
    }
    let Some(path) = job.path.as_deref() else {
        return Ok(None);
    };
    let Some(ext) = media_extension(path) else {
        return Ok(None);
    };
    cache_key(
        owner,
        root,
        &job.id,
        job.folder_id,
        path,
        (
            part_limit(),
            &ext,
            job.video_upload_mode.as_deref().unwrap_or("media"),
        ),
    )
    .map(Some)
}

fn load_receipt(
    store: &crate::workspace::store::Store,
    key: &str,
    limit: u64,
    ext: &str,
) -> Result<Option<Receipt>, String> {
    let value: Option<serde_json::Value> = store.record(RECEIPT_KIND, key)?;
    let receipt = value
        .map(serde_json::from_value::<Receipt>)
        .transpose()
        .map_err(|_| "MEDIA_SPLIT_RECEIPT_INVALID".to_owned())?;
    if let Some(receipt) = &receipt {
        validate_receipt(receipt, limit, ext)?;
    }
    Ok(receipt)
}

fn complete_publication(request: &crate::commands::fs::LocalUpload, receipt: &Receipt) -> bool {
    request
        .transfer_id
        .as_deref()
        .is_some_and(|id| !id.is_empty())
        && request
            .options
            .protection_mode
            .as_deref()
            .unwrap_or("standard")
            == "standard"
        && request.sync_path.is_none()
        && eligible(&request.path, receipt.source.bytes, "standard", false)
        && receipt.uploaded_docs.iter().all(Option::is_some)
        && (receipt.uncertain_batch.is_some()
            || receipt.batch_message_ids.iter().any(Option::is_some))
}

/// A scoped receipt can reach remote confirmation before the ordinary upload
/// entry reads its source. Success still requires the full production checks.
pub(crate) fn recoverable(
    request: &crate::commands::fs::LocalUpload,
    account: &AccountGuard,
) -> Result<bool, String> {
    account.validate()?;
    if request
        .options
        .protection_mode
        .as_deref()
        .unwrap_or("standard")
        != "standard"
        || request.sync_path.is_some()
        || request.transfer_id.as_deref().is_none_or(str::is_empty)
    {
        return Ok(false);
    }
    let Some(ext) = media_extension(&request.path) else {
        return Ok(false);
    };
    let limit = part_limit();
    let key = format!("media:{}", upload_key(request, account, limit, &ext)?);
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    let receipt = load_receipt(&store, &key, limit, &ext)?;
    Ok(receipt
        .as_ref()
        .is_some_and(|receipt| complete_publication(request, receipt)))
}

pub(crate) use crate::file_tags::split_caption;

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        return Ok(());
    }
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| e.to_string())
}

fn cached_parts_valid(cache_dir: &Path, receipt: &Receipt) -> bool {
    if receipt.part_names.is_empty()
        || receipt.part_names.len() != receipt.part_sizes.len()
        || receipt.part_names.len() != receipt.uploaded_docs.len()
    {
        return false;
    }
    for (index, (name, expected_size)) in receipt
        .part_names
        .iter()
        .zip(receipt.part_sizes.iter())
        .enumerate()
    {
        if receipt.uploaded_docs[index].is_some() {
            continue;
        }
        let part_path = cache_dir.join(name);
        match std::fs::metadata(&part_path) {
            Ok(meta) if meta.is_file() && meta.len() == *expected_size => {}
            _ => return false,
        }
    }
    true
}

fn deterministic_random_id(owner: i64, key: &str, batch_idx: usize, part_idx: usize) -> i64 {
    let digest = Sha256::digest(format!("{owner}:{key}:b{batch_idx}:p{part_idx}").as_bytes());
    let raw = i64::from_le_bytes(digest[..8].try_into().unwrap_or([1; 8]));
    if raw == 0 {
        1
    } else {
        raw
    }
}

struct UploadWorkspace {
    directory: PathBuf,
    source: PathBuf,
    key_hex: String,
}

pub(crate) async fn upload(
    request: &crate::commands::fs::LocalUpload,
    app: &tauri::AppHandle,
    account: &AccountGuard,
) -> Result<String, String> {
    let tid = request.transfer_id.as_deref().unwrap_or_default();
    let (_guard, mut cancel) = UploadCancellation::register(tid);
    let state = app.state::<TelegramState>();
    if state.cancelled_transfers.read().await.contains(tid) {
        state.cancelled_transfers.write().await.remove(tid);
        return Err("Transfer cancelled".into());
    }
    account.validate()?;

    let path = Path::new(&request.path);
    let ext = media_extension(&request.path).ok_or("Unsupported media")?;
    let key_hex = upload_key(request, account, part_limit(), &ext)?;
    let key = format!("media:{key_hex}");
    let cache_lease = loop {
        match crate::media_split_temp::acquire_lease(&account.root, &key_hex) {
            Ok(lease) => break lease,
            Err(error) if error == "MEDIA_SPLIT_TEMP_BUSY" => {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {},
                    _ = &mut cancel => return Err("Transfer cancelled".into()),
                    _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
                }
            }
            Err(error) => return Err(error),
        }
    };
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    let existing = load_receipt(&store, &key, part_limit(), &ext)?;
    drop(store);
    let leaf = format!("media-split-cache-{}", &key_hex[..32]);
    let staging = if let Some(directory) = existing
        .as_ref()
        .and_then(|record| record.staging_directory.as_ref())
    {
        crate::media_split_storage::validate_root_at(&account.root, directory)?
    } else {
        let mut found = None;
        for root in crate::media_split_storage::known_roots(&account.root)? {
            if root
                .join(&leaf)
                .try_exists()
                .map_err(|error| error.to_string())?
            {
                let root = crate::media_split_storage::validate_root_at(&account.root, &root)?;
                if found.as_ref().is_some_and(|previous| previous != &root) {
                    return Err("MEDIA_SPLIT_STORAGE_AMBIGUOUS_CACHE".into());
                }
                found = Some(root);
            }
        }
        match found {
            Some(root) => root,
            None => crate::media_split_storage::current_root(&account.root)?,
        }
    };
    let cache_dir = staging.join(leaf);
    ensure_private_dir(&cache_dir)?;
    crate::media_split_temp::register_cache(&cache_dir, account, &key_hex, tid, path)?;
    let cleanup = crate::media_split_temp::UploadCleanupGuard::new(
        &account.root,
        account,
        &cache_dir,
        &key_hex,
    )?;
    let needs_generation = existing.as_ref().is_none_or(|record| {
        record.plan.is_some() && record.uploaded_docs.iter().any(Option::is_none)
    });
    let workspace = UploadWorkspace {
        directory: cache_dir.clone(),
        source: path.to_path_buf(),
        key_hex,
    };
    let result = ACTIVE_CACHE_LEASE
        .scope(
            cache_lease.clone(),
            ACTIVE_WORKSPACE.scope(cache_dir.clone(), async {
                if needs_generation {
                    let reservation = crate::media_split_storage::reserve(
                        &account.root,
                        &cache_dir,
                        part_limit().saturating_mul(2),
                        account,
                        &mut cancel,
                    )
                    .await?;
                    ACTIVE_RESERVATION
                        .scope(
                            reservation,
                            upload_prepared(
                                request,
                                app,
                                account,
                                &workspace,
                                existing,
                                &mut cancel,
                            ),
                        )
                        .await
                } else {
                    upload_prepared(request, app, account, &workspace, existing, &mut cancel).await
                }
            }),
        )
        .await;
    match result {
        Ok(id) => {
            match cleanup.finish_success().await {
                Ok(result) if result.failed_entries == 0 && result.skipped_entries == 0 => {
                    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
                    account.commit(|| store.remove_record(RECEIPT_KIND, &key))?;
                }
                Ok(_) => {
                    log::warn!("Media split publication completed with pending staging cleanup")
                }
                Err(error) => log::warn!("Media split staging cleanup is pending: {error}"),
            }
            Ok(id)
        }
        Err(error) => {
            if let Err(cleanup_error) = cleanup.finish(true).await {
                log::warn!("Media split staging cleanup is pending: {cleanup_error}");
            }
            Err(error)
        }
    }
}

async fn reclaim_payloads(
    workspace: &UploadWorkspace,
    account: &AccountGuard,
) -> Result<(), String> {
    let result = crate::media_split_temp::finish_upload_at(
        &account.root,
        account,
        &workspace.directory,
        &workspace.key_hex,
        true,
    )
    .await?;
    if result.failed_entries > 0 {
        return Err("MEDIA_SPLIT_TEMP_CLEANUP_PENDING".into());
    }
    if result.remaining_bytes > 0 {
        return Err("MEDIA_SPLIT_TEMP_IN_USE".into());
    }
    Ok(())
}

fn cached_part_size(path: &Path) -> Result<Option<u64>, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.is_file() || metadata.is_symlink() {
        return Err("MEDIA_SPLIT_UNSAFE_CACHE".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("MEDIA_SPLIT_UNSAFE_CACHE".into());
        }
    }
    Ok(Some(metadata.len()))
}

async fn prepare_part(
    workspace: &UploadWorkspace,
    app: &tauri::AppHandle,
    account: &AccountGuard,
    receipt: &mut Receipt,
    index: usize,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<bool, String> {
    let target = workspace.directory.join(&receipt.part_names[index]);
    let size = cached_part_size(&target)?;
    let Some(plan) = &receipt.plan else {
        if size != Some(receipt.part_sizes[index]) {
            return Err("MEDIA_SPLIT_LEGACY_CACHE_RETAINED".into());
        }
        return Ok(false);
    };
    let ffmpeg = crate::transcode::detect_ffmpeg(app)
        .await
        .ok_or("MEDIA_SPLIT_TOOL_UNAVAILABLE: Install FFmpeg and FFprobe")?;
    let _permit = tokio::select! {
        permit = SPLITTER.acquire() => permit.map_err(|_| "MEDIA_SPLIT_UNAVAILABLE")?,
        _ = &mut *cancel => return Err("Transfer cancelled".into()),
        _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
    };
    let mut valid = size.is_some_and(|size| {
        size > 0
            && size <= part_limit()
            && (receipt.part_sizes[index] == 0 || size == receipt.part_sizes[index])
    });
    if valid {
        match planning::verify_part(&ffmpeg, &target, plan, index, cancel, account).await {
            Ok(()) => {}
            Err(error) if error.contains("cancel") || error == "ACCOUNT_CHANGED" => {
                return Err(error)
            }
            Err(_) => valid = false,
        }
    }
    if !valid {
        let source = &workspace.source;
        if SourceFingerprint::of(source).await? != receipt.source {
            return Err("MEDIA_SPLIT_SOURCE_CHANGED".into());
        }
        reclaim_payloads(workspace, account).await?;
        let _cleanup = crate::media_split_temp::UploadCleanupGuard::new(
            &account.root,
            account,
            &workspace.directory,
            &workspace.key_hex,
        )?;
        planning::generate(&ffmpeg, source, plan, index, &target, cancel, account).await?;
        if SourceFingerprint::of(source).await? != receipt.source {
            return Err("MEDIA_SPLIT_SOURCE_CHANGED".into());
        }
    }
    let size = cached_part_size(&target)?.ok_or("MEDIA_SPLIT_PART_MISSING")?;
    if size == 0 || size > part_limit() {
        return Err("MEDIA_SPLIT_PART_LIMIT".into());
    }
    receipt.part_sizes[index] = size;
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    account.commit(|| {
        store.put_record(
            RECEIPT_KIND,
            &format!("media:{}", workspace.key_hex),
            receipt,
        )
    })?;
    Ok(!valid)
}

async fn upload_prepared(
    request: &crate::commands::fs::LocalUpload,
    app: &tauri::AppHandle,
    account: &AccountGuard,
    workspace: &UploadWorkspace,
    mut existing: Option<Receipt>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<String, String> {
    let tid = request.transfer_id.as_deref().unwrap_or_default();
    let state = app.state::<TelegramState>();
    let path = Path::new(&request.path);
    let ext = media_extension(&request.path).ok_or("Unsupported media")?;
    let original_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("media")
        .to_string();
    let part_limit = part_limit();
    let folder_id = request.options.folder_id;
    let video_mode = request
        .options
        .video_upload_mode
        .as_deref()
        .unwrap_or("media");
    let prefer_media_album =
        video_mode == "media" && (is_mp4_family_ext(&ext) || is_audio_ext(&ext));
    let cache_dir = &workspace.directory;
    let key_hex = &workspace.key_hex;
    let key = format!("media:{key_hex}");
    let short_id = &key_hex[..8];
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    let remote_only = if existing
        .as_ref()
        .is_some_and(|receipt| complete_publication(request, receipt))
    {
        match tokio::fs::metadata(path).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error.to_string()),
            Ok(_) => false,
        }
    } else {
        false
    };
    let mut receipt = if remote_only {
        existing.take().ok_or("MEDIA_SPLIT_RECEIPT_INVALID")?
    } else {
        let source = SourceFingerprint::of(path).await?;
        let source_digest = fast_source_digest(path, source.bytes, cancel, account).await?;
        if SourceFingerprint::of(path).await? != source {
            return Err("MEDIA_SPLIT_SOURCE_CHANGED".into());
        }
        match existing {
            Some(record) if record.source != source || record.source_digest != source_digest => {
                return Err(
                    "MEDIA_SPLIT_SOURCE_CHANGED: The source changed after this task started".into(),
                );
            }
            Some(record) if record.plan.is_some() || cached_parts_valid(cache_dir, &record) => {
                record
            }
            Some(_) => return Err("MEDIA_SPLIT_LEGACY_CACHE_RETAINED: The original split plan is unavailable; existing upload receipts were preserved".into()),
            None => {
                let ffmpeg = crate::transcode::detect_ffmpeg(app)
                    .await
                    .ok_or("MEDIA_SPLIT_TOOL_UNAVAILABLE: Install FFmpeg and FFprobe")?;
                let _permit = tokio::select! {
                    permit = SPLITTER.acquire() => permit.map_err(|_| "MEDIA_SPLIT_UNAVAILABLE")?,
                    _ = &mut *cancel => return Err("Transfer cancelled".into()),
                    _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
                };
                let plan = planning::build(&ffmpeg, path, part_limit, cancel, account).await?;
                if SourceFingerprint::of(path).await? != source { return Err("MEDIA_SPLIT_SOURCE_CHANGED".into()); }
                let count = plan.parts.len();
                let part_names = (1..=count).map(|index| format!("tdsplit_{short_id}_{index:03}_of_{count:03}.{ext}")).collect();
                let batches = plan_batches(count);
                let fresh = Receipt {
                    source,
                    source_digest,
                    uploaded_docs: vec![None; count],
                    batch_message_ids: vec![None; batches.len()],
                    uncertain_batch: None,
                    part_names,
                    part_sizes: vec![0; count],
                    plan: Some(plan),
                    staging_directory: cache_dir.parent().map(Path::to_path_buf),
                    staged_modified_ns: None,
                };
                validate_receipt(&fresh, part_limit, &ext)?;
                account.commit(|| store.put_record(RECEIPT_KIND, &key, &fresh))?;
                fresh
            }
        }
    };
    if receipt.staging_directory.is_none() {
        receipt.staging_directory = cache_dir.parent().map(Path::to_path_buf);
        account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
    }

    let client_opt = { state.client.lock().await.clone() };
    let client = client_opt.ok_or_else(|| "Client not connected".to_string())?;
    let net_config = app.state::<Arc<crate::vpn_optimizer::NetworkConfig>>();
    let bw_state = app.state::<Arc<crate::bandwidth::BandwidthManager>>();
    let respect = net_config.should_respect_flood_wait();
    let ready = || state.wait_for_flood_cooldown(account, tid, respect);
    ready().await?;
    account.validate_client(&client).await?;
    let peer = resolve_peer(&client, folder_id, &state.peer_cache).await?;
    if let Some(batch_index) = receipt.uncertain_batch {
        let ranges = plan_batches(receipt.part_names.len());
        let range = ranges
            .get(batch_index)
            .ok_or("MEDIA_SPLIT_RECEIPT_INVALID")?;
        let listing =
            crate::file_inventory::messages_refresh(account, state.inner(), folder_id, true)
                .await?;
        let mut groups: std::collections::HashMap<
            i64,
            Vec<&std::sync::Arc<grammers_client::types::Message>>,
        > = std::collections::HashMap::new();
        for message in listing.rows.iter() {
            if let Some(group) = message_grouped_id(message) {
                groups.entry(group).or_default().push(message);
            }
        }
        let mut recovered = None;
        for members in groups.into_values() {
            let ids: Option<Vec<_>> = range
                .clone()
                .map(|index| {
                    receipt.uploaded_docs[index].as_ref().and_then(|expected| {
                        members
                            .iter()
                            .find(|message| {
                                upload_publication::document_ref_from_message(message).is_some_and(
                                    |document| {
                                        document.id == expected.id && document.size == expected.size
                                    },
                                )
                            })
                            .map(|message| message.id())
                    })
                })
                .collect();
            if let Some(ids) = ids {
                recovered = Some(ids);
                break;
            }
        }
        let ids = recovered.ok_or("MEDIA_SPLIT_PUBLICATION_UNCERTAIN: Telegram confirmation is pending; refresh and retry this task")?;
        receipt.batch_message_ids[batch_index] = Some(ids);
        receipt.uncertain_batch = None;
        account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
    }

    let total_bytes: u64 = receipt
        .part_sizes
        .iter()
        .enumerate()
        .map(|(index, size)| {
            if *size == 0 {
                receipt
                    .plan
                    .as_ref()
                    .map_or(0, |plan| plan.parts[index].expected_max_bytes)
            } else {
                *size
            }
        })
        .sum();
    let mut completed_bytes: u64 = receipt
        .uploaded_docs
        .iter()
        .zip(receipt.part_sizes.iter())
        .filter(|(doc, _)| doc.is_some())
        .map(|(_, size)| *size)
        .sum();

    let mut first_pending_resumed = 0u64;
    if let Some(first_idx) = receipt.uploaded_docs.iter().position(|doc| doc.is_none()) {
        let part_path = cache_dir.join(&receipt.part_names[first_idx]);
        let part_size = receipt.part_sizes[first_idx];
        if part_size > RESUMABLE_FROM_BYTES {
            if let Ok(fp) = SourceFingerprint::of(&part_path).await {
                let job = ResumableUpload::new(
                    account,
                    session_key(folder_id, &part_path, &format!("split-{first_idx}")),
                    fp,
                );
                first_pending_resumed = job.resumed_bytes(part_size).await.unwrap_or(0);
            }
        }
    }

    let initial_uploaded = completed_bytes
        .saturating_add(first_pending_resumed)
        .min(total_bytes);
    let initial_percent = if total_bytes > 0 {
        ((initial_uploaded as f64 / total_bytes as f64) * 100.0).min(99.0) as u8
    } else {
        0
    };
    emit_upload_event(app, tid, initial_percent, initial_uploaded, total_bytes);

    let bytes_counter = Arc::new(AtomicU64::new(initial_uploaded));
    let _progress = spawn_upload_progress(
        app,
        state.cancelled_transfers.clone(),
        tid,
        total_bytes,
        bytes_counter.clone(),
    );

    let max_retries = net_config.retry_attempts();
    let base_ms = net_config.retry_base_backoff_ms();
    let max_ms = net_config.retry_max_backoff_ms();

    for index in 0..receipt.part_names.len() {
        if receipt.uploaded_docs[index].is_some() {
            continue;
        }
        account.validate()?;
        if state.cancelled_transfers.read().await.contains(tid) {
            state.cancelled_transfers.write().await.remove(tid);
            return Err("Transfer cancelled".into());
        }

        let regenerated =
            prepare_part(workspace, app, account, &mut receipt, index, cancel).await?;
        let part_name = receipt.part_names[index].clone();
        let part_path = cache_dir.join(&part_name);
        let part_path_str = part_path.to_string_lossy().into_owned();
        let part_size = receipt.part_sizes[index];

        let video_meta = if prefer_media_album && is_mp4_family_ext(&ext) {
            crate::desktop_video_upload::prepare_for_account(
                crate::desktop_video_upload::VideoSource {
                    path: &part_path_str,
                    upload_name: &part_name,
                    media_mode: true,
                    mime_type: inferred_mime_type(&part_name),
                },
                app.path().resource_dir().ok(),
                crate::desktop_video_upload::VideoUploadContext {
                    account,
                    bandwidth: bw_state.inner().clone(),
                    cancel,
                },
            )
            .await?
        } else {
            None
        };
        let audio_meta = if prefer_media_album && is_audio_ext(&ext) {
            audio_metadata(&part_path_str, app, account, cancel).await?
        } else {
            None
        };

        let mut upload_reservation =
            BandwidthReservation::upload(bw_state.inner().clone(), part_size)?;
        let resumable = if part_size > RESUMABLE_FROM_BYTES {
            Some(ResumableUpload::new(
                account,
                session_key(folder_id, &part_path, &format!("split-{index}")),
                SourceFingerprint::of(&part_path).await?,
            ))
        } else {
            None
        };

        let mut restarted = false;
        if regenerated {
            if let Some(job) = &resumable {
                job.discard().await?;
            }
        }
        let doc_ref = loop {
            bytes_counter.store(completed_bytes, Ordering::Relaxed);
            let (mut reader, actual_size) =
                ProgressReader::from_source(&part_path_str, bytes_counter.clone(), part_size, None)
                    .await?;
            if actual_size != part_size {
                return Err("MEDIA_SPLIT_SOURCE_CHANGED".into());
            }
            ready().await?;
            let (uploaded_file, resumed) = match send_upload_stream(
                &client,
                resumable.as_ref(),
                &mut reader,
                UploadStreamSpec {
                    total_bytes: part_size,
                    remote_name: part_name.clone(),
                    checkpoint: None,
                },
                cancel,
                crate::traffic::Traffic {
                    network: net_config.inner().clone(),
                    account: account.clone(),
                    direction: crate::traffic::Direction::Upload,
                },
            )
            .await?
            {
                SentParts::Done { file, resumed } => (file, resumed),
                SentParts::Restart if !restarted => {
                    restarted = true;
                    continue;
                }
                SentParts::Restart => {
                    return Err("The upload could not be restarted cleanly; try again".into());
                }
                SentParts::Cancelled => {
                    state.cancelled_transfers.write().await.remove(tid);
                    return Err("Transfer cancelled".into());
                }
            };

            let mut last_err = String::new();
            let mut uploaded_doc = None;
            let mut needs_restart = false;
            for attempt in 0..=max_retries {
                ready().await?;
                let input_media = if let Some(video) = video_meta.as_ref() {
                    crate::desktop_video_upload::upload_thumbnail_and_build_media(
                        video,
                        uploaded_file.clone(),
                        &crate::desktop_video_upload::TelegramTransport {
                            client: &client,
                            peer: &peer,
                        },
                        crate::desktop_video_upload::VideoUploadContext {
                            account,
                            bandwidth: bw_state.inner().clone(),
                            cancel,
                        },
                        net_config.inner().clone(),
                    )
                    .await?
                } else {
                    upload_publication::document(uploaded_file.clone(), audio_meta.clone())
                };
                match upload_publication::upload_media(&client, &peer, input_media).await {
                    Ok(doc) => {
                        uploaded_doc = Some(doc);
                        break;
                    }
                    Err(err) => {
                        if resumed && parts_unusable(&err) {
                            if let Some(job) = &resumable {
                                let _ = job.discard().await;
                            }
                            needs_restart = true;
                            break;
                        }
                        if let Some(secs) = crate::commands::utils::flood_wait_seconds(&err) {
                            let _ = state.record_flood_wait(account, secs);
                        }
                        last_err = err;
                        if attempt < max_retries {
                            let delay = backoff_ms(attempt, base_ms, max_ms);
                            tokio::select! {
                                _ = tokio::time::sleep(std::time::Duration::from_millis(delay)) => {},
                                _ = &mut *cancel => return Err("Transfer cancelled".into()),
                                _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
                            }
                        }
                    }
                }
            }
            if needs_restart && !restarted {
                restarted = true;
                continue;
            }
            if let Some(doc) = uploaded_doc {
                break doc;
            }
            return Err(last_err);
        };

        if let Some(job) = &resumable {
            let _ = job.discard().await;
        }
        if doc_ref.size != part_size || doc_ref.id == 0 {
            return Err(
                "MEDIA_SPLIT_DOCUMENT_MISMATCH: Telegram did not preserve the uploaded part".into(),
            );
        }
        upload_reservation.commit();
        completed_bytes = completed_bytes.saturating_add(part_size);
        bytes_counter.store(completed_bytes, Ordering::Relaxed);
        receipt.uploaded_docs[index] = Some(doc_ref);
        account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
        if receipt.plan.is_some() {
            reclaim_payloads(workspace, account).await?;
        }
    }

    let mut unique_documents = std::collections::HashSet::new();
    for (document, size) in receipt.uploaded_docs.iter().zip(&receipt.part_sizes) {
        let document = document
            .as_ref()
            .ok_or("MEDIA_SPLIT_UPLOADED_DOC_MISSING")?;
        if document.id <= 0 || document.size != *size || !unique_documents.insert(document.id) {
            return Err("MEDIA_SPLIT_RECEIPT_INVALID".into());
        }
    }
    let batches = plan_batches(receipt.part_names.len());
    let batch_caption = split_caption(
        &original_name,
        short_id,
        request.options.video_filename_caption,
        "",
    );
    for (batch_idx, range) in batches.iter().enumerate() {
        if receipt
            .batch_message_ids
            .get(batch_idx)
            .and_then(|v| v.as_ref())
            .is_some()
        {
            continue;
        }
        account.validate()?;
        ready().await?;
        let mut items = Vec::with_capacity(range.len());
        for part_idx in range.clone() {
            let doc = receipt.uploaded_docs[part_idx]
                .as_ref()
                .ok_or("MEDIA_SPLIT_UPLOADED_DOC_MISSING")?;
            let random_id = deterministic_random_id(account.owner, &key, batch_idx, part_idx);
            // Telegram displays every non-empty caption in a media album. Keep
            // the logical file name, description, and tags on the first part
            // only so later segments do not become separately described files.
            let item_caption = if part_idx == range.start {
                if part_idx == 0 {
                    batch_caption.clone()
                } else {
                    format!("#tdsplit_{short_id}")
                }
            } else {
                String::new()
            };
            items.push((
                random_id,
                upload_publication::input_media_from_document_ref(doc),
                item_caption,
            ));
        }

        receipt.uncertain_batch = Some(batch_idx);
        account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
        let (publish_result, submitted) = upload_publication::capture_submission(
            upload_publication::send_multi_media(&client, &peer, items),
        )
        .await;
        match publish_result {
            Ok(ids) => {
                if batch_idx >= receipt.batch_message_ids.len() {
                    receipt.batch_message_ids.resize(batch_idx + 1, None);
                }
                receipt.batch_message_ids[batch_idx] = Some(ids);
                receipt.uncertain_batch = None;
                account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
            }
            Err(err) => {
                if !submitted
                    || err.contains("FLOOD_WAIT")
                    || err.contains("CHAT_WRITE_FORBIDDEN")
                    || err.contains("MEDIA_INVALID")
                {
                    receipt.uncertain_batch = None;
                    let _ = account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt));
                }
                if err.contains("FILE_REFERENCE") {
                    receipt.uncertain_batch = None;
                    for index in range.clone() {
                        receipt.uploaded_docs[index] = None;
                    }
                    account.commit(|| store.put_record(RECEIPT_KIND, &key, &receipt))?;
                }
                return Err(err);
            }
        }
    }

    let total_bytes: u64 = receipt.part_sizes.iter().copied().sum();
    let primary_id = receipt
        .batch_message_ids
        .first()
        .and_then(|batch| batch.as_ref())
        .and_then(|ids| ids.first().copied())
        .ok_or("MEDIA_SPLIT_RECEIPT_MISSING")?;

    // The confirmed publication is also the durable logical-file receipt.
    // Keep it after deleting splitter staging, so caption changes and later
    // folder scans cannot turn this upload back into independent segments.
    let ids: Vec<i32> = receipt
        .batch_message_ids
        .iter()
        .filter_map(Option::as_ref)
        .flatten()
        .copied()
        .collect();
    let mut unique_messages = std::collections::HashSet::new();
    if ids.len() != receipt.part_names.len()
        || ids
            .iter()
            .any(|id| *id <= 0 || !unique_messages.insert(*id))
    {
        return Err("MEDIA_SPLIT_RECEIPT_INVALID".into());
    }
    let mut confirmed = Vec::with_capacity(ids.len());
    for batch in ids.chunks(100) {
        let messages = crate::commands::fs::mutation_messages(&client, &peer, batch).await?;
        if messages.len() != batch.len() {
            return Err("MEDIA_SPLIT_MESSAGE_MISSING".into());
        }
        for (message, expected_id) in messages.into_iter().zip(batch) {
            confirmed.push(
                message
                    .filter(|message| message.id() == *expected_id)
                    .ok_or("MEDIA_SPLIT_MESSAGE_MISSING")?,
            );
        }
    }
    let mut identities = Vec::with_capacity(ids.len());
    for (index, message) in confirmed.iter().enumerate() {
        let actual = upload_publication::document_ref_from_message(message)
            .ok_or("MEDIA_SPLIT_DOCUMENT_MISSING")?;
        let expected = receipt.uploaded_docs[index]
            .as_ref()
            .ok_or("MEDIA_SPLIT_UPLOADED_DOC_MISSING")?;
        if actual.id != expected.id
            || actual.size != expected.size
            || actual.size != receipt.part_sizes[index]
        {
            return Err("MEDIA_SPLIT_DOCUMENT_MISMATCH".into());
        }
        identities.push(PublishedPart {
            message_id: message.id(),
            document_id: actual.id,
            part_index: index + 1,
            size: actual.size,
            transport_name: receipt.part_names[index].clone(),
            remote_name: actual.filename.or_else(|| expected.filename.clone()),
            grouped_id: message_grouped_id(message).ok_or("MEDIA_SPLIT_GROUP_MISSING")?,
        });
    }
    for range in &batches {
        let group = identities[range.start].grouped_id;
        if range
            .clone()
            .any(|index| identities[index].grouped_id != group)
        {
            return Err("MEDIA_SPLIT_GROUP_MISMATCH".into());
        }
    }
    let parts = ids
        .iter()
        .enumerate()
        .map(|(index, id)| crate::models::SplitMediaPart {
            message_id: *id,
            part_index: index + 1,
            size: receipt.part_sizes[index],
            duration_secs: None,
            name: identities[index]
                .remote_name
                .clone()
                .unwrap_or_else(|| receipt.part_names[index].clone()),
        })
        .collect();
    let file = crate::models::FileMetadata {
        id: i64::from(primary_id),
        folder_id,
        name: original_name,
        size: total_bytes,
        document_id: receipt
            .uploaded_docs
            .first()
            .and_then(Option::as_ref)
            .map(|document| document.id),
        is_multipart: false,
        part_count: Some(ids.len()),
        split_media: Some(crate::models::SplitMediaMetadata {
            kind: if is_audio_ext(&ext) { "audio" } else { "video" }.into(),
            parts,
            total_duration_secs: None,
            grouped_id: None,
            caption_message_id: ids[0],
            is_legacy_ungrouped: false,
        }),
        mime_type: Some(inferred_mime_type(&receipt.part_names[0]).into()),
        file_ext: Some(ext),
        created_at: crate::api_catalog::rfc3339(crate::app_time::unix_seconds()),
        icon_type: "file".into(),
        encryption_state: "plain".into(),
        is_favorite: false,
        is_pinned: false,
    };
    let identity = PublishedIdentity {
        original_name: file.name.clone(),
        parts: identities,
        caption_message_id: ids[0],
        published_caption_name: {
            let name = clean_split_display_name(&batch_caption, "");
            (!name.is_empty()).then_some(name)
        },
        known_message_ids: ids.clone(),
    };
    account.commit(|| {
        store.put_record(
            IDENTITY_KIND,
            &crate::workspace::store::file_key(folder_id, file.id),
            &identity,
        )?;
        store.remember_local_file(&file)
    })?;
    let _ = crate::file_inventory::changed(account, folder_id, &[]);

    emit_upload_event(app, tid, 100, total_bytes, total_bytes);
    Ok(primary_id.to_string())
}

pub(crate) async fn audio_metadata(
    path: &str,
    app: &tauri::AppHandle,
    account: &AccountGuard,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Option<(&'static str, grammers_client::types::Attribute)>, String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        _ => return Ok(None),
    };
    let ffmpeg = crate::transcode::detect_ffmpeg(app)
        .await
        .ok_or("MEDIA_SPLIT_TOOL_UNAVAILABLE")?;
    let seconds = duration(&ffmpeg, Path::new(path), cancel, account).await?;
    Ok(Some((
        mime,
        grammers_client::types::Attribute::Audio {
            duration: std::time::Duration::from_secs_f64(seconds),
            title: None,
            performer: None,
        },
    )))
}

pub(crate) async fn merge_parts_with_ffmpeg(
    ffmpeg: &Path,
    part_paths: &[PathBuf],
    output_path: &Path,
    ext: &str,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<(), String> {
    let parent = output_path
        .parent()
        .ok_or("Invalid merge output directory")?;
    let list_path = parent.join(format!(".td-concat-{}.txt", uuid::Uuid::new_v4()));
    let mut list_content = String::new();
    for part in part_paths {
        let normalized = part
            .to_string_lossy()
            .replace('\\', "/")
            .replace('\'', "'\\''");
        list_content.push_str(&format!("file '{normalized}'\n"));
    }
    std::fs::write(&list_path, list_content).map_err(|e| e.to_string())?;
    let mut command = Command::new(ffmpeg);
    command
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&list_path)
        .args(["-map", "0", "-c", "copy"]);
    if is_mp4_family_ext(&ext.to_ascii_lowercase()) {
        command.args(["-movflags", "+faststart"]);
    }
    command.arg("-y").arg(output_path);
    let res = output(&mut command, cancel, account).await;
    let _ = std::fs::remove_file(&list_path);
    res.map(|_| ())
}
