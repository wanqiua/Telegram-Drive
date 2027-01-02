//! Virtual merged MP4 for split movies.
//!
//! The builder reads only container metadata from the selected source parts,
//! creates one `ftyp + moov + mdat` byte layout and keeps an immutable map from
//! virtual payload bytes to the original, already-authorized source ranges.
//! No complete media file is downloaded or produced on disk.

use crate::workspace::AccountGuard;
use actix_web::{web, HttpRequest, HttpResponse};
use futures::StreamExt;
#[cfg(feature = "native-e2e")]
use std::sync::atomic::AtomicU64;
use std::{
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify};

pub(crate) const E_FRAGMENTED: &str = "VIRTUAL_FRAGMENTED";
pub(crate) const E_TRACKS: &str = "VIRTUAL_TRACKS_UNSUPPORTED";
pub(crate) const E_CODEC: &str = "VIRTUAL_CODEC_UNSUPPORTED";
pub(crate) const E_CONFIG: &str = "VIRTUAL_CONFIG_MISMATCH";
pub(crate) const E_STRUCTURE: &str = "VIRTUAL_STRUCTURE_UNSUPPORTED";
pub(crate) const E_TOO_LARGE: &str = "VIRTUAL_TOO_LARGE";
pub(crate) const E_TIMEOUT: &str = "VIRTUAL_TIMEOUT";
pub(crate) const E_SOURCE_CHANGED: &str = "VIRTUAL_SOURCE_CHANGED";
pub(crate) const E_UNAVAILABLE: &str = "VIRTUAL_UNAVAILABLE";
pub(crate) const E_BUSY: &str = "VIRTUAL_BUSY";
pub(crate) const E_CANCELLED: &str = "CANCELLED";

const INDEX_FORMAT_VERSION: u32 = 2;
const MAX_PARTS: usize = 64;
const MAX_TRACKS: usize = 8;
const MAX_SAMPLES_PER_TRACK: usize = 2_000_000;
const MAX_TOTAL_SAMPLES: usize = 4_000_000;
const MAX_TABLE_ENTRIES: usize = 2_000_000;
const MAX_SYNC_ENTRIES: usize = 2_000_000;
const MAX_MOOV_BYTES: usize = 32 * 1024 * 1024;
const MAX_BUILD_METADATA_BYTES: u64 = 96 * 1024 * 1024;
const MAX_FTYP_BYTES: u64 = 1024 * 1024;
const MAX_TOP_BOXES: usize = 128;
const MAX_VIRTUAL_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_CACHE_INDEXES: usize = 8;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SESSIONS: usize = 8;
const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);
const BUILD_BASE_TIMEOUT: Duration = Duration::from_secs(45);
const BUILD_PART_TIMEOUT: Duration = Duration::from_secs(10);
const READ_ALIGNMENT: u64 = 524_288;

#[cfg(feature = "native-e2e")]
static TEST_BUILD_TIMEOUT_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "native-e2e")]
pub(crate) fn set_test_build_timeout_ms(value: Option<u64>) {
    TEST_BUILD_TIMEOUT_MS.store(value.unwrap_or(0), Ordering::SeqCst);
}
fn build_timeout(parts: usize) -> Duration {
    #[cfg(feature = "native-e2e")]
    {
        let configured = TEST_BUILD_TIMEOUT_MS.load(Ordering::SeqCst);
        if configured > 0 {
            return Duration::from_millis(configured);
        }
    }
    BUILD_BASE_TIMEOUT + BUILD_PART_TIMEOUT.saturating_mul(parts.saturating_sub(1) as u32)
}

// ── Public data shapes ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub(crate) struct SourcePart {
    pub message: i32,
    pub document: i64,
    pub size: u64,
}

struct Segment {
    virtual_start: u64,
    source_start: u64,
    len: u64,
    part: usize,
}

pub(crate) struct VirtualIndex {
    invalidated: AtomicBool,
    header: Vec<u8>,
    segments: Vec<Segment>,
    total_size: u64,
    duration_secs: f64,
    metadata_bytes: u64,
    moov_bytes: u64,
}

pub(crate) struct VirtualSession {
    id: String,
    token: String,
    index: Arc<VirtualIndex>,
    account: AccountGuard,
    folder: Option<i64>,
    documents: Vec<SourcePart>,
    last_used: Mutex<Instant>,
    closed: AtomicBool,
    cancel: Notify,
    dirty_sources: Mutex<HashMap<usize, u64>>,
}

impl VirtualSession {
    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel.notify_waiters();
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl std::fmt::Debug for VirtualIndex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VirtualIndex")
            .field("total_size", &self.total_size)
            .field("duration_secs", &self.duration_secs)
            .field("segments", &self.segments.len())
            .finish()
    }
}

// ── Box helpers ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
struct BoxSpan {
    kind: [u8; 4],
    start: usize,
    body: usize,
    end: usize,
}

fn be_u16(data: &[u8], at: usize) -> Result<u16, String> {
    data.get(at..at + 2)
        .and_then(|slice| slice.try_into().ok())
        .map(u16::from_be_bytes)
        .ok_or_else(|| E_STRUCTURE.into())
}
fn be_u32(data: &[u8], at: usize) -> Result<u32, String> {
    data.get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_be_bytes)
        .ok_or_else(|| E_STRUCTURE.into())
}
fn be_u64(data: &[u8], at: usize) -> Result<u64, String> {
    data.get(at..at + 8)
        .and_then(|slice| slice.try_into().ok())
        .map(u64::from_be_bytes)
        .ok_or_else(|| E_STRUCTURE.into())
}
fn be_i32(data: &[u8], at: usize) -> Result<i32, String> {
    be_u32(data, at).map(|value| value as i32)
}
fn be_i64(data: &[u8], at: usize) -> Result<i64, String> {
    be_u64(data, at).map(|value| value as i64)
}
fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn parse_box_header(
    data: &[u8],
    offset: usize,
    parent_end: usize,
) -> Result<(usize, [u8; 4], usize), String> {
    if offset + 8 > parent_end || parent_end > data.len() {
        return Err(E_STRUCTURE.into());
    }
    let size32 = be_u32(data, offset)? as u64;
    let kind: [u8; 4] = data[offset + 4..offset + 8]
        .try_into()
        .map_err(|_| E_STRUCTURE.to_string())?;
    let (size, header) = if size32 == 1 {
        if offset + 16 > parent_end {
            return Err(E_STRUCTURE.into());
        }
        (be_u64(data, offset + 8)?, 16usize)
    } else if size32 == 0 {
        ((parent_end - offset) as u64, 8usize)
    } else {
        (size32, 8usize)
    };
    if size < header as u64 {
        return Err(E_STRUCTURE.into());
    }
    let end = (offset as u64)
        .checked_add(size)
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    if end > parent_end as u64 {
        return Err(E_STRUCTURE.into());
    }
    Ok((size as usize, kind, header))
}

fn child_boxes(
    data: &[u8],
    start: usize,
    end: usize,
    limit: usize,
) -> Result<Vec<BoxSpan>, String> {
    let mut boxes = Vec::new();
    let mut offset = start;
    while offset < end {
        if boxes.len() >= limit {
            return Err(E_TOO_LARGE.into());
        }
        let (size, kind, header) = parse_box_header(data, offset, end)?;
        boxes.push(BoxSpan {
            kind,
            start: offset,
            body: offset + header,
            end: offset + size,
        });
        offset += size;
    }
    if offset != end {
        return Err(E_STRUCTURE.into());
    }
    Ok(boxes)
}

fn find_box<'a>(boxes: &'a [BoxSpan], kind: &[u8; 4]) -> Option<&'a BoxSpan> {
    boxes.iter().find(|item| &item.kind == kind)
}
fn only_box<'a>(boxes: &'a [BoxSpan], kind: &[u8; 4]) -> Result<&'a BoxSpan, String> {
    let mut found = boxes.iter().filter(|item| &item.kind == kind);
    let first = found.next().ok_or_else(|| E_STRUCTURE.to_string())?;
    if found.next().is_some() {
        return Err(E_STRUCTURE.into());
    }
    Ok(first)
}
fn make_box(kind: &[u8; 4], body: &[u8]) -> Result<Vec<u8>, String> {
    let size = body
        .len()
        .checked_add(8)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| E_TOO_LARGE.to_string())?;
    let mut out = Vec::with_capacity(size as usize);
    put_u32(&mut out, size);
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    Ok(out)
}

// ── Parsed headers, sample tables and track layout ──────────────────────────

#[derive(Clone)]
struct Edit {
    duration: u64,
    media_time: i64,
}

#[derive(Clone)]
struct MvhdInfo {
    version: u8,
    flags: [u8; 3],
    creation: u64,
    modification: u64,
    timescale: u32,
    duration: u64,
    tail: Vec<u8>,
}
fn parse_full_box(raw: &[u8]) -> Result<(u8, [u8; 3], usize), String> {
    let (_, _, header) = parse_box_header(raw, 0, raw.len())?;
    if header != 8 || raw.len() < 12 {
        return Err(E_STRUCTURE.into());
    }
    Ok((raw[8], [raw[9], raw[10], raw[11]], 12))
}
fn parse_mvhd(raw: &[u8]) -> Result<MvhdInfo, String> {
    let (version, flags, body) = parse_full_box(raw)?;
    let (creation, modification, timescale_at, duration_at, tail_at) = match version {
        0 => (
            be_u32(raw, body)? as u64,
            be_u32(raw, body + 4)? as u64,
            body + 8,
            body + 12,
            body + 16,
        ),
        1 => (
            be_u64(raw, body)?,
            be_u64(raw, body + 8)?,
            body + 16,
            body + 20,
            body + 28,
        ),
        _ => return Err(E_STRUCTURE.into()),
    };
    if raw.len() != tail_at + 80 {
        return Err(E_STRUCTURE.into());
    }
    Ok(MvhdInfo {
        version,
        flags,
        creation,
        modification,
        timescale: be_u32(raw, timescale_at)?,
        duration: if version == 1 {
            be_u64(raw, duration_at)?
        } else {
            be_u32(raw, duration_at)? as u64
        },
        tail: raw[tail_at..].to_vec(),
    })
}
fn serialize_mvhd(
    info: &MvhdInfo,
    timescale: u32,
    duration: u64,
    next_track_id: u32,
) -> Result<Vec<u8>, String> {
    let version = if info.version == 1 || duration > u32::MAX as u64 {
        1
    } else {
        0
    };
    let mut body = Vec::with_capacity(if version == 1 { 112 } else { 100 });
    body.push(version);
    body.extend_from_slice(&info.flags);
    if version == 1 {
        put_u64(&mut body, info.creation);
        put_u64(&mut body, info.modification);
        put_u32(&mut body, timescale);
        put_u64(&mut body, duration);
    } else {
        put_u32(&mut body, info.creation as u32);
        put_u32(&mut body, info.modification as u32);
        put_u32(&mut body, timescale);
        put_u32(&mut body, duration as u32);
    }
    if info.tail.len() != 80 {
        return Err(E_STRUCTURE.into());
    }
    body.extend_from_slice(&info.tail[..76]);
    put_u32(&mut body, next_track_id.max(1));
    make_box(b"mvhd", &body)
}

#[derive(Clone)]
struct TkhdInfo {
    version: u8,
    flags: [u8; 3],
    creation: u64,
    modification: u64,
    reserved: u32,
    duration: u64,
    tail: Vec<u8>,
}
fn parse_tkhd(raw: &[u8]) -> Result<TkhdInfo, String> {
    let (version, flags, body) = parse_full_box(raw)?;
    let (creation, modification, track_at, duration_at, tail_at) = match version {
        0 => (
            be_u32(raw, body)? as u64,
            be_u32(raw, body + 4)? as u64,
            body + 8,
            body + 16,
            body + 20,
        ),
        1 => (
            be_u64(raw, body)?,
            be_u64(raw, body + 8)?,
            body + 16,
            body + 24,
            body + 32,
        ),
        _ => return Err(E_STRUCTURE.into()),
    };
    let _track_id = be_u32(raw, track_at)?;
    let reserved = be_u32(raw, track_at + 4)?;
    let duration = if version == 1 {
        be_u64(raw, duration_at)?
    } else {
        be_u32(raw, duration_at)? as u64
    };
    if raw.len() != tail_at + 60 {
        return Err(E_STRUCTURE.into());
    }
    Ok(TkhdInfo {
        version,
        flags,
        creation,
        modification,
        reserved,
        duration,
        tail: raw[tail_at..].to_vec(),
    })
}
fn serialize_tkhd(info: &TkhdInfo, track_id: u32, duration: u64) -> Result<Vec<u8>, String> {
    let version = if info.version == 1 || duration > u32::MAX as u64 {
        1
    } else {
        0
    };
    let mut body = Vec::with_capacity(if version == 1 { 96 } else { 84 });
    body.push(version);
    body.extend_from_slice(&info.flags);
    if version == 1 {
        put_u64(&mut body, info.creation);
        put_u64(&mut body, info.modification);
        put_u32(&mut body, track_id);
        put_u32(&mut body, info.reserved);
        put_u64(&mut body, duration);
    } else {
        put_u32(&mut body, info.creation as u32);
        put_u32(&mut body, info.modification as u32);
        put_u32(&mut body, track_id);
        put_u32(&mut body, info.reserved);
        put_u32(&mut body, duration as u32);
    }
    body.extend_from_slice(&info.tail);
    make_box(b"tkhd", &body)
}

#[derive(Clone)]
struct MdhdInfo {
    version: u8,
    flags: [u8; 3],
    creation: u64,
    modification: u64,
    timescale: u32,
    duration: u64,
    tail: Vec<u8>,
}
fn parse_mdhd(raw: &[u8]) -> Result<MdhdInfo, String> {
    let (version, flags, body) = parse_full_box(raw)?;
    let (creation, modification, timescale_at, duration_at, tail_at) = match version {
        0 => (
            be_u32(raw, body)? as u64,
            be_u32(raw, body + 4)? as u64,
            body + 8,
            body + 12,
            body + 16,
        ),
        1 => (
            be_u64(raw, body)?,
            be_u64(raw, body + 8)?,
            body + 16,
            body + 20,
            body + 28,
        ),
        _ => return Err(E_STRUCTURE.into()),
    };
    if raw.len() != tail_at + 4 {
        return Err(E_STRUCTURE.into());
    }
    Ok(MdhdInfo {
        version,
        flags,
        creation,
        modification,
        timescale: be_u32(raw, timescale_at)?,
        duration: if version == 1 {
            be_u64(raw, duration_at)?
        } else {
            be_u32(raw, duration_at)? as u64
        },
        tail: raw[tail_at..].to_vec(),
    })
}
fn serialize_mdhd(info: &MdhdInfo, duration: u64) -> Result<Vec<u8>, String> {
    let version = if info.version == 1 || duration > u32::MAX as u64 {
        1
    } else {
        0
    };
    let mut body = Vec::with_capacity(if version == 1 { 36 } else { 24 });
    body.push(version);
    body.extend_from_slice(&info.flags);
    if version == 1 {
        put_u64(&mut body, info.creation);
        put_u64(&mut body, info.modification);
        put_u32(&mut body, info.timescale);
        put_u64(&mut body, duration);
    } else {
        put_u32(&mut body, info.creation as u32);
        put_u32(&mut body, info.modification as u32);
        put_u32(&mut body, info.timescale);
        put_u32(&mut body, duration as u32);
    }
    body.extend_from_slice(&info.tail);
    make_box(b"mdhd", &body)
}
fn parse_elst(raw: &[u8]) -> Result<Vec<Edit>, String> {
    let (version, _flags, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > 4096 {
        return Err(E_STRUCTURE.into());
    }
    let entry_size = if version == 1 { 20 } else { 12 };
    if raw.len() != body + 4 + count * entry_size {
        return Err(E_STRUCTURE.into());
    }
    let mut edits = Vec::with_capacity(count);
    let mut offset = body + 4;
    for _ in 0..count {
        let (duration, media_time, rate_integer, rate_fraction) = if version == 1 {
            (
                be_u64(raw, offset)?,
                be_i64(raw, offset + 8)?,
                be_u16(raw, offset + 16)? as i16,
                be_u16(raw, offset + 18)? as i16,
            )
        } else {
            (
                be_u32(raw, offset)? as u64,
                be_i32(raw, offset + 4)? as i64,
                be_u16(raw, offset + 8)? as i16,
                be_u16(raw, offset + 10)? as i16,
            )
        };
        if duration == 0 || rate_integer != 1 || rate_fraction != 0 || media_time < -1 {
            return Err(E_STRUCTURE.into());
        }
        edits.push(Edit {
            duration,
            media_time,
        });
        offset += entry_size;
    }
    Ok(edits)
}
fn serialize_elst(edits: &[Edit], prefer_v1: bool) -> Result<Vec<u8>, String> {
    let version = if prefer_v1
        || edits.iter().any(|edit| {
            edit.duration > u32::MAX as u64
                || edit.media_time > i32::MAX as i64
                || edit.media_time < i32::MIN as i64
        }) {
        1
    } else {
        0
    };
    let mut body = Vec::new();
    body.push(version);
    body.extend_from_slice(&[0, 0, 0]);
    put_u32(&mut body, edits.len() as u32);
    for edit in edits {
        if version == 1 {
            put_u64(&mut body, edit.duration);
            put_u64(&mut body, edit.media_time as u64);
            put_u16(&mut body, 1);
            put_u16(&mut body, 0);
        } else {
            put_u32(&mut body, edit.duration as u32);
            put_u32(&mut body, edit.media_time as i32 as u32);
            put_u16(&mut body, 1);
            put_u16(&mut body, 0);
        }
    }
    make_box(b"elst", &body)
}

fn parse_stts(raw: &[u8]) -> Result<(Vec<(u32, u32)>, u64), String> {
    let (_version, _flags, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > MAX_TABLE_ENTRIES || raw.len() != body + 4 + count * 8 {
        return Err(E_STRUCTURE.into());
    }
    let mut entries = Vec::with_capacity(count);
    let mut samples = 0u64;
    let mut ticks = 0u64;
    for index in 0..count {
        let at = body + 4 + index * 8;
        let sample_count = be_u32(raw, at)?;
        let delta = be_u32(raw, at + 4)?;
        if sample_count == 0 {
            return Err(E_STRUCTURE.into());
        }
        samples = samples
            .checked_add(sample_count as u64)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        ticks = ticks
            .checked_add(sample_count as u64 * delta as u64)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        entries.push((sample_count, delta));
    }
    Ok((entries, ticks))
}
fn serialize_stts(entries: &[(u32, u32)]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0, 0, 0, 0]);
    put_u32(
        &mut body,
        u32::try_from(entries.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for (count, delta) in entries {
        put_u32(&mut body, *count);
        put_u32(&mut body, *delta);
    }
    make_box(b"stts", &body)
}

type ParsedCtts = (u8, Vec<(u32, i64)>, u64);

fn parse_ctts(raw: &[u8]) -> Result<ParsedCtts, String> {
    let (version, _flags, body) = parse_full_box(raw)?;
    if version > 1 {
        return Err(E_STRUCTURE.into());
    }
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > MAX_TABLE_ENTRIES || raw.len() != body + 4 + count * 8 {
        return Err(E_STRUCTURE.into());
    }
    let mut entries = Vec::with_capacity(count);
    let mut samples = 0u64;
    for index in 0..count {
        let at = body + 4 + index * 8;
        let sample_count = be_u32(raw, at)?;
        if sample_count == 0 {
            return Err(E_STRUCTURE.into());
        }
        let offset = if version == 1 {
            be_i32(raw, at + 4)? as i64
        } else {
            be_u32(raw, at + 4)? as i64
        };
        samples = samples
            .checked_add(sample_count as u64)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        entries.push((sample_count, offset));
    }
    Ok((version, entries, samples))
}
fn serialize_ctts(version: u8, entries: &[(u32, i64)]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.push(version);
    body.extend_from_slice(&[0, 0, 0]);
    put_u32(
        &mut body,
        u32::try_from(entries.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for (count, offset) in entries {
        put_u32(&mut body, *count);
        if version == 1 {
            let value = i32::try_from(*offset).map_err(|_| E_TOO_LARGE.to_string())?;
            put_u32(&mut body, value as u32);
        } else {
            let value = u32::try_from(*offset).map_err(|_| E_TOO_LARGE.to_string())?;
            put_u32(&mut body, value);
        }
    }
    make_box(b"ctts", &body)
}

fn parse_stss(raw: &[u8]) -> Result<Vec<u32>, String> {
    let (_version, _flags, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > MAX_SYNC_ENTRIES || raw.len() != body + 4 + count * 4 {
        return Err(E_STRUCTURE.into());
    }
    let mut entries = Vec::with_capacity(count);
    let mut previous = 0u32;
    for index in 0..count {
        let value = be_u32(raw, body + 4 + index * 4)?;
        if value == 0 || value <= previous {
            return Err(E_STRUCTURE.into());
        }
        entries.push(value);
        previous = value;
    }
    Ok(entries)
}
fn serialize_stss(entries: &[u32]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0, 0, 0, 0]);
    put_u32(
        &mut body,
        u32::try_from(entries.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for value in entries {
        put_u32(&mut body, *value);
    }
    make_box(b"stss", &body)
}

fn parse_stsc(raw: &[u8]) -> Result<Vec<(u32, u32, u32)>, String> {
    let (_version, _flags, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > MAX_TABLE_ENTRIES || raw.len() != body + 4 + count * 12 {
        return Err(E_STRUCTURE.into());
    }
    let mut entries = Vec::with_capacity(count);
    let mut previous = 0u32;
    for index in 0..count {
        let at = body + 4 + index * 12;
        let first_chunk = be_u32(raw, at)?;
        let samples_per_chunk = be_u32(raw, at + 4)?;
        let description_index = be_u32(raw, at + 8)?;
        if first_chunk == 0
            || first_chunk <= previous
            || (index == 0 && first_chunk != 1)
            || samples_per_chunk == 0
            || description_index != 1
        {
            return Err(E_CONFIG.into());
        }
        entries.push((first_chunk, samples_per_chunk, description_index));
        previous = first_chunk;
    }
    Ok(entries)
}
fn serialize_stsc(entries: &[(u32, u32, u32)]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0, 0, 0, 0]);
    put_u32(
        &mut body,
        u32::try_from(entries.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for (first, per_chunk, description) in entries {
        put_u32(&mut body, *first);
        put_u32(&mut body, *per_chunk);
        put_u32(&mut body, *description);
    }
    make_box(b"stsc", &body)
}

fn parse_stsz(raw: &[u8]) -> Result<(Option<u32>, Vec<u32>), String> {
    let (_version, _flags, body) = parse_full_box(raw)?;
    let fixed = be_u32(raw, body)?;
    let count = be_u32(raw, body + 4)? as usize;
    if count == 0 || count > MAX_SAMPLES_PER_TRACK {
        return Err(E_TOO_LARGE.into());
    }
    if fixed != 0 {
        if raw.len() != body + 8 {
            return Err(E_STRUCTURE.into());
        }
        return Ok((Some(fixed), vec![fixed; count]));
    }
    if raw.len() != body + 8 + count * 4 {
        return Err(E_STRUCTURE.into());
    }
    let mut sizes = Vec::with_capacity(count);
    for index in 0..count {
        sizes.push(be_u32(raw, body + 8 + index * 4)?);
    }
    Ok((None, sizes))
}
fn serialize_stsz(fixed: Option<u32>, sizes: &[u32]) -> Result<Vec<u8>, String> {
    let count = u32::try_from(sizes.len()).map_err(|_| E_TOO_LARGE.to_string())?;
    let mut body = Vec::new();
    body.extend_from_slice(&[0, 0, 0, 0]);
    put_u32(&mut body, fixed.unwrap_or(0));
    put_u32(&mut body, count);
    if fixed.is_none() {
        for size in sizes {
            put_u32(&mut body, *size);
        }
    }
    make_box(b"stsz", &body)
}

fn parse_chunk_offsets(raw: &[u8], wide: bool) -> Result<Vec<u64>, String> {
    let (_version, _flags, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)? as usize;
    if count == 0 || count > MAX_TABLE_ENTRIES {
        return Err(E_TOO_LARGE.into());
    }
    let width = if wide { 8 } else { 4 };
    if raw.len() != body + 4 + count * width {
        return Err(E_STRUCTURE.into());
    }
    let mut offsets = Vec::with_capacity(count);
    for index in 0..count {
        let at = body + 4 + index * width;
        offsets.push(if wide {
            be_u64(raw, at)?
        } else {
            be_u32(raw, at)? as u64
        });
    }
    Ok(offsets)
}
fn serialize_chunk_offsets(offsets: &[u64], wide: bool) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.extend_from_slice(&[0, 0, 0, 0]);
    put_u32(
        &mut body,
        u32::try_from(offsets.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for offset in offsets {
        if wide {
            put_u64(&mut body, *offset);
        } else {
            put_u32(
                &mut body,
                u32::try_from(*offset).map_err(|_| E_TOO_LARGE.to_string())?,
            );
        }
    }
    make_box(if wide { b"co64" } else { b"stco" }, &body)
}

// ── Sample dependency groups (roll / roll recovery) ────────────────────────

#[derive(Clone, PartialEq, Eq)]
struct SbgpInfo {
    version: u8,
    flags: [u8; 3],
    grouping: [u8; 4],
    parameter: Option<u32>,
    entries: Vec<(u32, u32)>,
}
fn parse_sbgp(raw: &[u8]) -> Result<SbgpInfo, String> {
    let (version, flags, body) = parse_full_box(raw)?;
    if version > 1 {
        return Err(E_STRUCTURE.into());
    }
    let grouping: [u8; 4] = raw
        .get(body..body + 4)
        .and_then(|value| value.try_into().ok())
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let mut at = body + 4;
    let parameter = if version == 1 {
        let value = be_u32(raw, at)?;
        at += 4;
        Some(value)
    } else {
        None
    };
    let count = be_u32(raw, at)? as usize;
    at += 4;
    if count == 0 || count > MAX_TABLE_ENTRIES || raw.len() != at + count * 8 {
        return Err(E_STRUCTURE.into());
    }
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let entry = at + index * 8;
        entries.push((be_u32(raw, entry)?, be_u32(raw, entry + 4)?));
    }
    Ok(SbgpInfo {
        version,
        flags,
        grouping,
        parameter,
        entries,
    })
}
fn serialize_sbgp(info: &SbgpInfo) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    body.push(info.version);
    body.extend_from_slice(&info.flags);
    body.extend_from_slice(&info.grouping);
    if info.version == 1 {
        put_u32(&mut body, info.parameter.unwrap_or(0));
    }
    put_u32(
        &mut body,
        u32::try_from(info.entries.len()).map_err(|_| E_TOO_LARGE.to_string())?,
    );
    for (count, index) in &info.entries {
        put_u32(&mut body, *count);
        put_u32(&mut body, *index);
    }
    make_box(b"sbgp", &body)
}

// ── stsd normalization and codec validation ─────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    H264,
    Aac,
}

struct StsdInfo {
    normalized: Vec<u8>,
    output: Vec<u8>,
    codec: Codec,
}

type EsdsRanges = (u8, Option<Range<usize>>, Option<Range<usize>>);

fn read_esds(raw: &[u8]) -> Result<EsdsRanges, String> {
    // Layout: box header (8) + fullbox (4) + ES_Descriptor.
    let at = 12;
    let descriptor = |data: &[u8], at: usize| -> Result<(u8, usize, usize), String> {
        if at + 2 > data.len() {
            return Err(E_CODEC.into());
        }
        let tag = data[at];
        let mut length = 0usize;
        let mut used = 0usize;
        for _ in 0..4 {
            if at + 1 + used >= data.len() {
                return Err(E_CODEC.into());
            }
            let byte = data[at + 1 + used];
            length = (length << 7) | (byte & 0x7f) as usize;
            used += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        let body = at + 1 + used;
        let end = body
            .checked_add(length)
            .ok_or_else(|| E_CODEC.to_string())?;
        if end > data.len() {
            return Err(E_CODEC.into());
        }
        Ok((tag, body, end))
    };
    let (tag, es_body, es_end) = descriptor(raw, at)?;
    if tag != 0x03 || es_end > raw.len() || es_body + 3 > es_end {
        return Err(E_CODEC.into());
    }
    let flags = raw[es_body + 2];
    let mut nested = es_body + 3;
    if flags & 0x80 != 0 {
        nested += 2;
    }
    if flags & 0x40 != 0 {
        if nested >= es_end {
            return Err(E_CODEC.into());
        }
        nested += 1 + raw[nested] as usize;
    }
    if flags & 0x20 != 0 {
        nested += 2;
    }
    if nested >= es_end {
        return Err(E_CODEC.into());
    }
    let (decoder_tag, decoder_body, decoder_end) = descriptor(raw, nested)?;
    if decoder_tag != 0x04 || decoder_end > es_end || decoder_body + 13 > decoder_end {
        return Err(E_CODEC.into());
    }
    let object_type = raw[decoder_body];
    let max_bitrate = decoder_body + 5..decoder_body + 9;
    let avg_bitrate = decoder_body + 9..decoder_body + 13;
    let mut config = decoder_body + 13;
    let mut has_audio_config = false;
    while config < decoder_end {
        let (inner_tag, inner_body, inner_end) = descriptor(raw, config)?;
        if inner_tag == 0x05 && inner_end > inner_body {
            has_audio_config = true;
        }
        if inner_end <= config {
            return Err(E_CODEC.into());
        }
        config = inner_end;
    }
    if !has_audio_config {
        return Err(E_CODEC.into());
    }
    Ok((object_type, Some(max_bitrate), Some(avg_bitrate)))
}

fn parse_stsd(raw: &[u8], handler: &[u8; 4]) -> Result<StsdInfo, String> {
    let (_, _, body) = parse_full_box(raw)?;
    let entry_count = be_u32(raw, body)?;
    if entry_count != 1 {
        return Err(E_CONFIG.into());
    }
    let entry_start = body + 4;
    let (entry_size, entry_kind, entry_header) = parse_box_header(raw, entry_start, raw.len())?;
    if entry_start + entry_size != raw.len() {
        return Err(E_STRUCTURE.into());
    }
    let entry_body = entry_start + entry_header;
    let fixed = match (handler, &entry_kind) {
        (b"vide", b"avc1") | (b"vide", b"avc3") => 78usize,
        (b"soun", b"mp4a") => 28usize,
        (b"vide", _) | (b"soun", _) => return Err(E_CODEC.into()),
        _ => return Err(E_TRACKS.into()),
    };
    let children_start = entry_body + fixed;
    if children_start > entry_start + entry_size {
        return Err(E_STRUCTURE.into());
    }
    let children = child_boxes(raw, children_start, entry_start + entry_size, 32)?;
    let mut output_children = Vec::new();
    let mut canonical_children = Vec::new();
    let mut codec = if handler == b"vide" {
        Codec::H264
    } else {
        Codec::Aac
    };
    let mut has_avcc = false;
    let mut has_esds = false;
    for child in &children {
        if &child.kind == b"btrt" {
            continue;
        }
        let raw_child = &raw[child.start..child.end];
        if &child.kind == b"avcC" {
            if handler != b"vide" || raw_child.len() <= 8 {
                return Err(E_CODEC.into());
            }
            has_avcc = true;
        }
        if &child.kind == b"esds" {
            if handler != b"soun" {
                return Err(E_CODEC.into());
            }
            let (object_type, max_bitrate, avg_bitrate) = read_esds(raw_child)?;
            if object_type != 0x40 {
                return Err(E_CODEC.into());
            }
            let mut canonical = raw_child.to_vec();
            if let Some(range) = max_bitrate {
                canonical[range].fill(0);
            }
            if let Some(range) = avg_bitrate {
                canonical[range].fill(0);
            }
            canonical_children.extend_from_slice(&canonical);
            output_children.extend_from_slice(raw_child);
            has_esds = true;
            continue;
        }
        canonical_children.extend_from_slice(raw_child);
        output_children.extend_from_slice(raw_child);
        if handler == b"vide" && &child.kind == b"avcC" {
            // kept above
        }
        let _ = &mut codec;
    }
    if handler == b"vide" && !has_avcc {
        return Err(E_CODEC.into());
    }
    if handler == b"soun" && !has_esds {
        return Err(E_CODEC.into());
    }
    codec = if handler == b"vide" {
        Codec::H264
    } else {
        Codec::Aac
    };
    let build = |child_bytes: &[u8]| -> Result<Vec<u8>, String> {
        let mut entry = Vec::new();
        let total = entry_header
            .checked_add(fixed)
            .and_then(|value| value.checked_add(child_bytes.len()))
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        put_u32(&mut entry, total);
        entry.extend_from_slice(&entry_kind);
        entry.extend_from_slice(&raw[entry_body..entry_body + fixed]);
        entry.extend_from_slice(child_bytes);
        let mut out = Vec::new();
        out.extend_from_slice(&raw[8..body]);
        put_u32(&mut out, 1);
        out.extend_from_slice(&entry);
        make_box(b"stsd", &out)
    };
    Ok(StsdInfo {
        normalized: build(&canonical_children)?,
        output: build(&output_children)?,
        codec,
    })
}

// ── Part parsing ────────────────────────────────────────────────────────────

#[derive(Clone)]
enum TrakChild {
    Tkhd,
    Edts,
    Mdia,
    Raw(Vec<u8>),
}
#[derive(Clone)]
enum MdiaChild {
    Mdhd,
    Minf,
    Raw(Vec<u8>),
}
#[derive(Clone)]
enum MinfChild {
    Stbl,
    Raw(Vec<u8>),
}
#[derive(Clone)]
struct TrackTemplate {
    trak_order: Vec<TrakChild>,
    mdia_order: Vec<MdiaChild>,
    minf_order: Vec<MinfChild>,
    stbl_order: Vec<[u8; 4]>,
    stbl_extra: Vec<([u8; 4], Vec<u8>)>,
    tkhd_raw: Vec<u8>,
    mdhd_raw: Vec<u8>,
    mvhd_raw: Vec<u8>,
}

#[derive(Clone)]
struct ParsedTrack {
    handler: [u8; 4],
    codec: Codec,
    timescale: u32,
    mdhd_duration: u64,
    edits_present: bool,
    edits: Vec<Edit>,
    tkhd_duration: u64,
    normalized_stsd: Vec<u8>,
    output_stsd: Vec<u8>,
    stts: Vec<(u32, u32)>,
    ctts: Option<(u8, Vec<(u32, i64)>)>,
    stss: Option<Vec<u32>>,
    stsc: Vec<(u32, u32, u32)>,
    fixed_size: Option<u32>,
    sizes: Vec<u32>,
    chunk_offsets: Vec<u64>,
    chunk_sizes: Vec<u64>,
    sgpd: Option<Vec<u8>>,
    sbgps: Vec<SbgpInfo>,
    template: TrackTemplate,
}

struct ParsedPart {
    mvhd: MvhdInfo,
    ftyp: Option<Vec<u8>>,
    tracks: Vec<ParsedTrack>,
    mdat_payload_start: u64,
    mdat_payload_len: u64,
    metadata_bytes: u64,
    moov_layout: Vec<MoovChild>,
    moov_bytes: u64,
}
#[derive(Clone)]
enum MoovChild {
    Mvhd,
    Trak(usize),
    Raw(Vec<u8>),
}

struct MoovInput {
    ftyp: Option<Vec<u8>>,
    moov: Vec<u8>,
    mdat_payload_start: u64,
    mdat_payload_len: u64,
    metadata_bytes: u64,
}

fn validate_dref(raw: &[u8]) -> Result<(), String> {
    // dref box under dinf: fullbox(12) + entry_count(4) + entry boxes.
    let (_, _, body) = parse_full_box(raw)?;
    let count = be_u32(raw, body)?;
    if count == 0 || body + 4 > raw.len() {
        return Err(E_STRUCTURE.into());
    }
    let entries = child_boxes(raw, body + 4, raw.len(), 16)?;
    if entries.len() != count as usize {
        return Err(E_STRUCTURE.into());
    }
    for entry in &entries {
        let flags = ((raw[entry.start + 9] as u32) << 16)
            | ((raw[entry.start + 10] as u32) << 8)
            | raw[entry.start + 11] as u32;
        if &entry.kind != b"url " || flags & 1 == 0 {
            return Err(E_STRUCTURE.into());
        }
    }
    Ok(())
}

fn parse_track(
    moov: &[u8],
    trak: &BoxSpan,
    mdat_payload_start: u64,
    mdat_payload_end: u64,
) -> Result<ParsedTrack, String> {
    let trak_boxes = child_boxes(moov, trak.body, trak.end, 32)?;
    let tkhd_box = only_box(&trak_boxes, b"tkhd")?;
    let mdia_box = only_box(&trak_boxes, b"mdia")?;
    let tkhd_raw = moov[tkhd_box.start..tkhd_box.end].to_vec();
    let tkhd = parse_tkhd(&tkhd_raw)?;
    let mut edits_present = false;
    let mut edits = Vec::new();
    let mut trak_order = Vec::new();
    for child in &trak_boxes {
        if &child.kind == b"tkhd" {
            trak_order.push(TrakChild::Tkhd);
        } else if &child.kind == b"edts" {
            if edits_present {
                return Err(E_STRUCTURE.into());
            }
            let edts_children = child_boxes(moov, child.body, child.end, 8)?;
            let elst_box = only_box(&edts_children, b"elst")?;
            if edts_children.len() != 1 {
                return Err(E_STRUCTURE.into());
            }
            edits = parse_elst(&moov[elst_box.start..elst_box.end])?;
            edits_present = true;
            trak_order.push(TrakChild::Edts);
        } else if &child.kind == b"mdia" {
            trak_order.push(TrakChild::Mdia);
        } else {
            trak_order.push(TrakChild::Raw(moov[child.start..child.end].to_vec()));
        }
    }
    if !trak_order
        .iter()
        .any(|item| matches!(item, TrakChild::Mdia))
    {
        return Err(E_STRUCTURE.into());
    }
    let mdia_boxes = child_boxes(moov, mdia_box.body, mdia_box.end, 32)?;
    let mdhd_box = only_box(&mdia_boxes, b"mdhd")?;
    let minf_box = only_box(&mdia_boxes, b"minf")?;
    let hdlr_box = only_box(&mdia_boxes, b"hdlr")?;
    let mdhd_raw = moov[mdhd_box.start..mdhd_box.end].to_vec();
    let mdhd = parse_mdhd(&mdhd_raw)?;
    if mdhd.timescale == 0 {
        return Err(E_STRUCTURE.into());
    }
    let handler: [u8; 4] = moov
        .get(hdlr_box.body + 8..hdlr_box.body + 12)
        .and_then(|value| value.try_into().ok())
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    if handler != *b"vide" && handler != *b"soun" {
        return Err(E_TRACKS.into());
    }
    let mut mdia_order = Vec::new();
    for child in &mdia_boxes {
        if &child.kind == b"mdhd" {
            mdia_order.push(MdiaChild::Mdhd);
        } else if &child.kind == b"minf" {
            mdia_order.push(MdiaChild::Minf);
        } else {
            mdia_order.push(MdiaChild::Raw(moov[child.start..child.end].to_vec()));
        }
    }
    let minf_boxes = child_boxes(moov, minf_box.body, minf_box.end, 32)?;
    let stbl_box = only_box(&minf_boxes, b"stbl")?;
    let dinf_box = only_box(&minf_boxes, b"dinf")?;
    let dinf_boxes = child_boxes(moov, dinf_box.body, dinf_box.end, 8)?;
    let dref_box = only_box(&dinf_boxes, b"dref")?;
    validate_dref(&moov[dref_box.start..dref_box.end])?;
    let mut minf_order = Vec::new();
    for child in &minf_boxes {
        if &child.kind == b"stbl" {
            minf_order.push(MinfChild::Stbl);
        } else {
            minf_order.push(MinfChild::Raw(moov[child.start..child.end].to_vec()));
        }
    }
    let stbl_boxes = child_boxes(moov, stbl_box.body, stbl_box.end, 64)?;
    let mut stbl_order = Vec::new();
    let mut stbl_extra = Vec::new();
    let mut stsd_raw = None;
    let mut stts_raw = None;
    let mut ctts_raw = None;
    let mut stss_raw = None;
    let mut stsc_raw = None;
    let mut stsz_raw = None;
    let mut stco_raw = None;
    let mut co64_raw = None;
    let mut sgpd = None;
    let mut sbgps = Vec::new();
    for child in &stbl_boxes {
        let raw = &moov[child.start..child.end];
        match &child.kind {
            b"stsd" => {
                if stsd_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"stts" => {
                if stts_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"ctts" => {
                if ctts_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"stss" => {
                if stss_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"stsc" => {
                if stsc_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"stsz" => {
                if stsz_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"stco" => {
                if stco_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"co64" => {
                if co64_raw.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"sgpd" => {
                if sgpd.replace(raw.to_vec()).is_some() {
                    return Err(E_STRUCTURE.into());
                }
            }
            b"sbgp" => sbgps.push(parse_sbgp(raw)?),
            b"free" | b"skip" => stbl_extra.push((child.kind, raw.to_vec())),
            b"stz2" | b"subs" | b"sdtp" | b"stdp" | b"padb" | b"cslg" => {
                return Err(E_STRUCTURE.into());
            }
            _ => return Err(E_STRUCTURE.into()),
        }
        stbl_order.push(child.kind);
    }
    let stsd = parse_stsd(&stsd_raw.ok_or_else(|| E_STRUCTURE.to_string())?, &handler)?;
    let (stts, stts_ticks) = parse_stts(&stts_raw.ok_or_else(|| E_STRUCTURE.to_string())?)?;
    let stts_samples = stts
        .iter()
        .try_fold(0u64, |total, (count, _)| total.checked_add(*count as u64))
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let ctts = ctts_raw
        .as_deref()
        .map(parse_ctts)
        .transpose()?
        .map(|(version, entries, samples)| {
            if samples != stts_samples {
                return Err(E_STRUCTURE.into());
            }
            Ok::<_, String>((version, entries))
        })
        .transpose()?;
    let stss = stss_raw.as_deref().map(parse_stss).transpose()?;
    if let Some(sync) = &stss {
        if let Some(last) = sync.last() {
            if *last as u64 > stts_samples {
                return Err(E_STRUCTURE.into());
            }
        }
    }
    let stsc = parse_stsc(&stsc_raw.ok_or_else(|| E_STRUCTURE.to_string())?)?;
    let (fixed_size, sizes) = parse_stsz(&stsz_raw.ok_or_else(|| E_STRUCTURE.to_string())?)?;
    if sizes.len() as u64 != stts_samples {
        return Err(E_STRUCTURE.into());
    }
    if mdhd.duration != stts_ticks {
        return Err(E_STRUCTURE.into());
    }
    let (chunk_offsets, chunk_width) = match (stco_raw, co64_raw) {
        (Some(raw), None) => (parse_chunk_offsets(&raw, false)?, false),
        (None, Some(raw)) => (parse_chunk_offsets(&raw, true)?, true),
        _ => return Err(E_STRUCTURE.into()),
    };
    let _ = chunk_width;
    let chunk_count = chunk_offsets.len() as u32;
    // Resolve sample-to-chunk runs and validate every referenced byte range.
    let mut per_chunk_samples = vec![0u32; chunk_count as usize];
    for (index, (first, per_chunk, _)) in stsc.iter().enumerate() {
        let start = *first;
        let end = stsc
            .get(index + 1)
            .map(|entry| entry.0)
            .unwrap_or(chunk_count.saturating_add(1));
        if start > chunk_count || end > chunk_count.saturating_add(1) {
            return Err(E_STRUCTURE.into());
        }
        for chunk in start..end {
            per_chunk_samples[(chunk - 1) as usize] = *per_chunk;
        }
    }
    if per_chunk_samples.contains(&0) {
        return Err(E_STRUCTURE.into());
    }
    let mut chunk_sizes = Vec::with_capacity(chunk_count as usize);
    let mut sample_at = 0usize;
    for (chunk_index, (offset, count)) in chunk_offsets
        .iter()
        .zip(per_chunk_samples.iter())
        .enumerate()
    {
        let count = *count as usize;
        let end_sample = sample_at
            .checked_add(count)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        if end_sample > sizes.len() {
            return Err(E_STRUCTURE.into());
        }
        let chunk_size: u64 = sizes[sample_at..end_sample]
            .iter()
            .map(|size| *size as u64)
            .sum();
        let start = *offset;
        let end = start
            .checked_add(chunk_size)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        if start < mdat_payload_start || end > mdat_payload_end {
            return Err(E_STRUCTURE.into());
        }
        let _ = chunk_index;
        chunk_sizes.push(chunk_size);
        sample_at = end_sample;
    }
    if sample_at != sizes.len() {
        return Err(E_STRUCTURE.into());
    }
    for sbgp in &sbgps {
        let covered: u64 = sbgp.entries.iter().map(|(count, _)| *count as u64).sum();
        if covered != sizes.len() as u64 {
            return Err(E_STRUCTURE.into());
        }
    }
    let template = TrackTemplate {
        trak_order,
        mdia_order,
        minf_order,
        stbl_order,
        stbl_extra,
        tkhd_raw,
        mdhd_raw,
        mvhd_raw: Vec::new(),
    };
    Ok(ParsedTrack {
        handler,
        codec: stsd.codec,
        timescale: mdhd.timescale,
        mdhd_duration: mdhd.duration,
        edits_present,
        edits,
        tkhd_duration: tkhd.duration,
        normalized_stsd: stsd.normalized,
        output_stsd: stsd.output,
        stts,
        ctts,
        stss,
        stsc,
        fixed_size,
        sizes,
        chunk_offsets,
        chunk_sizes,
        sgpd,
        sbgps,
        template,
    })
}

fn parse_part(input: MoovInput) -> Result<ParsedPart, String> {
    let moov = &input.moov;
    let moov_boxes = child_boxes(moov, 8, moov.len(), 64)?;
    if find_box(&moov_boxes, b"mvex").is_some() {
        return Err(E_FRAGMENTED.into());
    }
    let mvhd_box = only_box(&moov_boxes, b"mvhd")?;
    let mvhd_raw = moov[mvhd_box.start..mvhd_box.end].to_vec();
    let mvhd = parse_mvhd(&mvhd_raw)?;
    if mvhd.timescale == 0 || mvhd.duration == 0 {
        return Err(E_STRUCTURE.into());
    }
    if input.mdat_payload_len == 0 {
        return Err(E_STRUCTURE.into());
    }
    let mdat_payload_end = input
        .mdat_payload_start
        .checked_add(input.mdat_payload_len)
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let mut moov_layout = Vec::new();
    let mut tracks = Vec::new();
    for child in &moov_boxes {
        if &child.kind == b"mvhd" {
            moov_layout.push(MoovChild::Mvhd);
        } else if &child.kind == b"trak" {
            let mut parsed = parse_track(moov, child, input.mdat_payload_start, mdat_payload_end)?;
            parsed.template.mvhd_raw = mvhd_raw.clone();
            moov_layout.push(MoovChild::Trak(tracks.len()));
            tracks.push(parsed);
        } else {
            moov_layout.push(MoovChild::Raw(moov[child.start..child.end].to_vec()));
        }
    }
    if tracks.is_empty() || tracks.len() > MAX_TRACKS {
        return Err(E_TRACKS.into());
    }
    let video_tracks = tracks
        .iter()
        .filter(|track| track.handler == *b"vide")
        .count();
    if video_tracks != 1
        || tracks
            .iter()
            .any(|track| track.handler != *b"vide" && track.handler != *b"soun")
    {
        return Err(E_TRACKS.into());
    }
    for track in &tracks {
        if track.handler == *b"vide" && track.codec != Codec::H264 {
            return Err(E_CODEC.into());
        }
        if track.handler == *b"soun" && track.codec != Codec::Aac {
            return Err(E_CODEC.into());
        }
    }
    Ok(ParsedPart {
        mvhd,
        ftyp: input.ftyp,
        tracks,
        mdat_payload_start: input.mdat_payload_start,
        mdat_payload_len: input.mdat_payload_len,
        metadata_bytes: input.metadata_bytes,
        moov_layout,
        moov_bytes: moov.len() as u64,
    })
}

// ── Merge planning and serialization ────────────────────────────────────────

#[derive(Clone)]
struct TrackPlan {
    edits: Vec<Edit>,
    mdhd_duration: u64,
    tkhd_duration: u64,
    stts: Vec<(u32, u32)>,
    ctts: Option<(u8, Vec<(u32, i64)>)>,
    stss: Option<Vec<u32>>,
    stsc: Vec<(u32, u32, u32)>,
    fixed_size: Option<u32>,
    sizes: Vec<u32>,
    relative_chunk_offsets: Vec<u64>,
    sbgps: Vec<SbgpInfo>,
}

fn push_run(entries: &mut Vec<(u32, u32)>, count: u32, delta: u32) {
    if count == 0 {
        return;
    }
    if let Some((last_count, last_delta)) = entries.last_mut() {
        if *last_delta == delta && last_count.checked_add(count).is_some() {
            *last_count += count;
            return;
        }
    }
    entries.push((count, delta));
}
fn push_ctts(entries: &mut Vec<(u32, i64)>, count: u32, offset: i64) {
    if count == 0 {
        return;
    }
    if let Some((last_count, last_offset)) = entries.last_mut() {
        if *last_offset == offset && last_count.checked_add(count).is_some() {
            *last_count += count;
            return;
        }
    }
    entries.push((count, offset));
}
fn push_sbgp(entries: &mut Vec<(u32, u32)>, count: u32, index: u32) {
    if count == 0 {
        return;
    }
    if let Some((last_count, last_index)) = entries.last_mut() {
        if *last_index == index && last_count.checked_add(count).is_some() {
            *last_count += count;
            return;
        }
    }
    entries.push((count, index));
}

#[derive(Clone)]
struct EditShape {
    leading_empty: Vec<Edit>,
    media_time: i64,
    duration: u64,
}

fn edit_shape(track: &ParsedTrack, movie_timescale: u32) -> Result<EditShape, String> {
    if !track.edits_present {
        let duration = if track.tkhd_duration > 0 {
            track.tkhd_duration
        } else {
            let ticks = i128::from(track.mdhd_duration) * i128::from(movie_timescale);
            let scale = i128::from(track.timescale);
            let rounded = ticks / scale + i128::from(ticks % scale != 0);
            u64::try_from(rounded).map_err(|_| E_TOO_LARGE.to_string())?
        };
        if duration == 0 {
            return Err(E_STRUCTURE.into());
        }
        return Ok(EditShape {
            leading_empty: Vec::new(),
            media_time: 0,
            duration,
        });
    }
    let first_media = track
        .edits
        .iter()
        .position(|edit| edit.media_time >= 0)
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    if first_media + 1 != track.edits.len()
        || track.edits[..first_media]
            .iter()
            .any(|edit| edit.media_time != -1)
    {
        return Err(E_STRUCTURE.into());
    }
    let leading_empty = track.edits[..first_media].to_vec();
    let media = &track.edits[first_media];
    if media.duration == 0 {
        return Err(E_STRUCTURE.into());
    }
    Ok(EditShape {
        leading_empty,
        media_time: media.media_time,
        duration: media.duration,
    })
}

fn edit_shape_total(shape: &EditShape) -> Result<u64, String> {
    edit_total(&shape.leading_empty)?
        .checked_add(shape.duration)
        .ok_or_else(|| E_TOO_LARGE.to_string())
}

fn edit_total(edits: &[Edit]) -> Result<u64, String> {
    edits.iter().try_fold(0u64, |total, edit| {
        total
            .checked_add(edit.duration)
            .ok_or_else(|| E_STRUCTURE.to_string())
    })
}

fn common_movie_timescale(parts: &[ParsedPart]) -> Result<u32, String> {
    parts.iter().try_fold(1u32, |timescale, part| {
        let part_timescale = part.mvhd.timescale;
        let (mut divisor, mut remainder) = (timescale, part_timescale);
        while remainder != 0 {
            (divisor, remainder) = (remainder, divisor % remainder);
        }
        (timescale / divisor)
            .checked_mul(part_timescale)
            .ok_or_else(|| E_STRUCTURE.to_string())
    })
}

fn merge_parts(parts: &[ParsedPart]) -> Result<VirtualIndex, String> {
    if parts.len() < 2 || parts.len() > MAX_PARTS {
        return Err(E_TRACKS.into());
    }
    // Use a common clock for movie timestamps so independently muxed parts
    // can differ in movie timescale without rounding at every boundary.
    let movie_timescale = common_movie_timescale(parts)?;
    let track_count = parts[0].tracks.len();
    let mut total_samples = 0usize;
    for part in parts {
        if part.tracks.len() != track_count {
            return Err(E_TRACKS.into());
        }
        for (index, track) in part.tracks.iter().enumerate() {
            let template = &parts[0].tracks[index];
            if track.handler != template.handler
                || track.codec != template.codec
                || track.timescale != template.timescale
                || track.normalized_stsd != template.normalized_stsd
                || track.sgpd != template.sgpd
                || track.sbgps.len() != template.sbgps.len()
            {
                return Err(E_CONFIG.into());
            }
            if track.sbgps.iter().zip(template.sbgps.iter()).any(|(a, b)| {
                a.grouping != b.grouping || a.version != b.version || a.parameter != b.parameter
            }) {
                return Err(E_CONFIG.into());
            }
            total_samples = total_samples
                .checked_add(track.sizes.len())
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
        }
    }
    if total_samples > MAX_TOTAL_SAMPLES {
        return Err(E_TOO_LARGE.into());
    }

    let mut part_track_edits: Vec<Vec<EditShape>> = Vec::with_capacity(parts.len());
    let mut part_durations = Vec::with_capacity(parts.len());
    for part in parts {
        let multiplier = u64::from(movie_timescale / part.mvhd.timescale);
        let rescale = |duration: u64| {
            duration
                .checked_mul(multiplier)
                .ok_or_else(|| E_TOO_LARGE.to_string())
        };
        let mut track_edits = Vec::with_capacity(track_count);
        let mut duration = rescale(part.mvhd.duration)?;
        for track in &part.tracks {
            let mut shape = edit_shape(track, part.mvhd.timescale)?;
            shape.duration = rescale(shape.duration)?;
            for edit in &mut shape.leading_empty {
                edit.duration = rescale(edit.duration)?;
            }
            let total = edit_shape_total(&shape)?;
            duration = duration.max(total).max(rescale(track.tkhd_duration)?);
            track_edits.push(shape);
        }
        if duration == 0 {
            return Err(E_STRUCTURE.into());
        }
        part_durations.push(duration);
        part_track_edits.push(track_edits);
    }
    let total_movie_duration = part_durations.iter().try_fold(0u64, |total, duration| {
        total
            .checked_add(*duration)
            .ok_or_else(|| E_TOO_LARGE.to_string())
    })?;
    if total_movie_duration == 0 || total_movie_duration / movie_timescale as u64 > 31_536_000 {
        return Err(E_TOO_LARGE.into());
    }
    let mut part_starts = Vec::with_capacity(parts.len());
    let mut part_start = 0u64;
    for duration in &part_durations {
        part_starts.push(part_start);
        part_start = part_start
            .checked_add(*duration)
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
    }
    for (track_index, anchor) in part_track_edits[0].iter().enumerate() {
        let leading = edit_total(&anchor.leading_empty)?;
        let track = &parts[0].tracks[track_index];
        let mut raw_start = 0u64;
        for part_index in 0..parts.len() {
            if part_index > 0 {
                let shape = &part_track_edits[part_index][track_index];
                if !shape.leading_empty.is_empty() || shape.media_time < 0 || anchor.media_time < 0
                {
                    return Err(E_STRUCTURE.into());
                }
                let start = part_starts[part_index];
                if start < leading {
                    return Err(E_STRUCTURE.into());
                }
                let delta_movie = start - leading;
                let actual_ticks = i128::from(raw_start)
                    .checked_add(i128::from(shape.media_time))
                    .and_then(|value| value.checked_sub(i128::from(anchor.media_time)))
                    .ok_or_else(|| E_STRUCTURE.to_string())?;
                let lhs = actual_ticks
                    .checked_mul(i128::from(movie_timescale))
                    .ok_or_else(|| E_STRUCTURE.to_string())?;
                let rhs = i128::from(delta_movie)
                    .checked_mul(i128::from(track.timescale))
                    .ok_or_else(|| E_STRUCTURE.to_string())?;
                if (lhs - rhs).abs() > i128::from(movie_timescale) {
                    log::warn!(
                        "Virtual index rejected timeline part={} track={} raw_start={} media_time={} anchor_time={} movie_start={} movie_scale={} track_scale={}",
                        part_index + 1, track_index + 1, raw_start, shape.media_time,
                        anchor.media_time, start, movie_timescale, track.timescale
                    );
                    return Err(E_STRUCTURE.into());
                }
            }
            raw_start = raw_start
                .checked_add(parts[part_index].tracks[track_index].mdhd_duration)
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
        }
    }
    let movie_origin = (0..track_count)
        .map(|track_index| edit_total(&part_track_edits[0][track_index].leading_empty))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .max()
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let movie_duration = total_movie_duration
        .checked_sub(movie_origin)
        .filter(|duration| *duration > 0)
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let mut payload_len = 0u64;
    for part in parts {
        payload_len = payload_len
            .checked_add(part.mdat_payload_len)
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
    }
    if payload_len == 0 {
        return Err(E_STRUCTURE.into());
    }

    let mut plans = Vec::with_capacity(track_count);
    for (track_index, (template, anchor)) in parts[0]
        .tracks
        .iter()
        .zip(part_track_edits[0].iter())
        .enumerate()
    {
        let leading = edit_total(&anchor.leading_empty)?;
        let skipped_movie = movie_origin
            .checked_sub(leading)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        let skipped_ticks = i128::from(skipped_movie) * i128::from(template.timescale);
        let skipped_ticks = skipped_ticks / i128::from(movie_timescale)
            + i128::from(
                (skipped_ticks % i128::from(movie_timescale)) * 2 >= i128::from(movie_timescale),
            );
        let media_time = i128::from(anchor.media_time)
            .checked_add(skipped_ticks)
            .and_then(|value| i64::try_from(value).ok())
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        let out_edits = vec![Edit {
            duration: movie_duration,
            media_time,
        }];
        let mut out_stts = Vec::new();
        let mut out_ctts_entries: Vec<(u32, i64)> = Vec::new();
        let mut any_ctts = false;
        let mut any_nonzero_ctts = false;
        let mut out_stss = parts
            .iter()
            .any(|part| part.tracks[track_index].stss.is_some())
            .then(Vec::new);
        let mut out_stsc = Vec::new();
        let mut out_sizes = Vec::new();
        let mut out_offsets = Vec::new();
        let mut out_sbgps: Vec<SbgpInfo> = template.sbgps.clone();
        for sbgp in &mut out_sbgps {
            sbgp.entries.clear();
        }
        let mut raw_start = 0u64;
        let mut payload_start = 0u64;
        let mut chunk_base = 0u64;
        let mut sample_base = 0u64;
        let mut all_fixed_same = true;
        let mut fixed_value: Option<u32> = None;
        for part in parts {
            let track = &part.tracks[track_index];
            for (count, delta) in &track.stts {
                push_run(&mut out_stts, *count, *delta);
            }
            match &track.ctts {
                Some((_version, entries)) => {
                    any_ctts = true;
                    for (count, offset) in entries {
                        if *offset != 0 {
                            any_nonzero_ctts = true;
                        }
                        push_ctts(&mut out_ctts_entries, *count, *offset);
                    }
                }
                None => {
                    let count =
                        u32::try_from(track.sizes.len()).map_err(|_| E_TOO_LARGE.to_string())?;
                    push_ctts(&mut out_ctts_entries, count, 0);
                }
            }
            if let Some(list) = out_stss.as_mut() {
                match &track.stss {
                    Some(entries) => {
                        for entry in entries {
                            let shifted = sample_base
                                .checked_add(*entry as u64)
                                .and_then(|value| u32::try_from(value).ok())
                                .ok_or_else(|| E_TOO_LARGE.to_string())?;
                            list.push(shifted);
                        }
                    }
                    None => {
                        for index in 0..track.sizes.len() {
                            let shifted = sample_base
                                .checked_add(index as u64)
                                .and_then(|value| value.checked_add(1))
                                .and_then(|value| u32::try_from(value).ok())
                                .ok_or_else(|| E_TOO_LARGE.to_string())?;
                            list.push(shifted);
                        }
                    }
                }
            }
            for (first, per_chunk, description) in &track.stsc {
                let shifted = chunk_base
                    .checked_add(*first as u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(|| E_TOO_LARGE.to_string())?;
                let merge = out_stsc
                    .last()
                    .is_some_and(|(_, last_per_chunk, last_description)| {
                        *last_per_chunk == *per_chunk && *last_description == *description
                    });
                if !merge {
                    out_stsc.push((shifted, *per_chunk, *description));
                }
            }
            match (track.fixed_size, &mut fixed_value) {
                (Some(value), Some(existing)) if *existing != value => all_fixed_same = false,
                (Some(value), None) => fixed_value = Some(value),
                (None, _) => all_fixed_same = false,
                _ => {}
            }
            out_sizes.extend_from_slice(&track.sizes);
            for (chunk_index, (offset, chunk_size)) in track
                .chunk_offsets
                .iter()
                .zip(track.chunk_sizes.iter())
                .enumerate()
            {
                let relative = offset
                    .checked_sub(part.mdat_payload_start)
                    .and_then(|value| value.checked_add(payload_start))
                    .ok_or_else(|| E_STRUCTURE.to_string())?;
                let _ = (chunk_index, chunk_size);
                out_offsets.push(relative);
            }
            for (sbgp_index, sbgp) in track.sbgps.iter().enumerate() {
                let target = &mut out_sbgps[sbgp_index];
                for (count, index) in &sbgp.entries {
                    push_sbgp(&mut target.entries, *count, *index);
                }
            }
            chunk_base = chunk_base
                .checked_add(track.chunk_offsets.len() as u64)
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
            sample_base = sample_base
                .checked_add(track.sizes.len() as u64)
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
            raw_start = raw_start
                .checked_add(track.mdhd_duration)
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
            payload_start = payload_start
                .checked_add(part.mdat_payload_len)
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
        }
        let total_samples = u32::try_from(out_sizes.len()).map_err(|_| E_TOO_LARGE.to_string())?;
        let ctts = if any_ctts && any_nonzero_ctts {
            let signed = out_ctts_entries.iter().any(|(_, offset)| *offset < 0);
            if !signed
                && out_ctts_entries
                    .iter()
                    .any(|(_, offset)| *offset > u32::MAX as i64)
            {
                return Err(E_TOO_LARGE.into());
            }
            if signed
                && out_ctts_entries
                    .iter()
                    .any(|(_, offset)| i32::try_from(*offset).is_err())
            {
                return Err(E_TOO_LARGE.into());
            }
            Some((if signed { 1 } else { 0 }, out_ctts_entries))
        } else {
            None
        };
        let stss = match out_stss {
            Some(entries) if entries.len() > MAX_SYNC_ENTRIES => return Err(E_TOO_LARGE.into()),
            other => other,
        };
        let fixed_size = if all_fixed_same { fixed_value } else { None };
        let _ = total_samples;
        plans.push(TrackPlan {
            edits: out_edits,
            mdhd_duration: raw_start,
            tkhd_duration: movie_duration,
            stts: out_stts,
            ctts,
            stss,
            stsc: out_stsc,
            fixed_size,
            sizes: out_sizes,
            relative_chunk_offsets: out_offsets,
            sbgps: out_sbgps,
        });
    }
    // Keep sample table totals consistent after merging.
    for plan in &plans {
        let sample_count = plan.sizes.len() as u64;
        let stts_samples: u64 = plan.stts.iter().map(|(count, _)| *count as u64).sum();
        if stts_samples != sample_count {
            return Err(E_STRUCTURE.into());
        }
        if let Some((_, entries)) = &plan.ctts {
            let ctts_samples: u64 = entries.iter().map(|(count, _)| *count as u64).sum();
            if ctts_samples != sample_count {
                return Err(E_STRUCTURE.into());
            }
        }
    }

    let ftyp = parts[0]
        .ftyp
        .clone()
        .ok_or_else(|| E_STRUCTURE.to_string())?;
    let mdat_header_len: u64 = if payload_len
        .checked_add(8)
        .is_some_and(|value| value <= u32::MAX as u64)
    {
        8
    } else {
        16
    };
    let build_moov = |chunk_base: u64, wide: bool| -> Result<Vec<u8>, String> {
        let mut moov_body = Vec::new();
        let mut track_cursor = 0usize;
        for child in &parts[0].moov_layout {
            match child {
                MoovChild::Mvhd => {
                    moov_body.extend_from_slice(&serialize_mvhd(
                        &parts[0].mvhd,
                        movie_timescale,
                        movie_duration,
                        (track_count + 1) as u32,
                    )?);
                }
                MoovChild::Trak(index) => {
                    if *index != track_cursor {
                        return Err(E_STRUCTURE.into());
                    }
                    let plan = &plans[track_cursor];
                    let track = &parts[0].tracks[track_cursor];
                    let template = &track.template;
                    let tkhd = serialize_tkhd(
                        &parse_tkhd(&template.tkhd_raw)?,
                        (track_cursor + 1) as u32,
                        plan.tkhd_duration,
                    )?;
                    let edits = plan.edits.clone();
                    let elst = serialize_elst(&edits, false)?;
                    let edts = make_box(b"edts", &elst)?;
                    let mdhd =
                        serialize_mdhd(&parse_mdhd(&template.mdhd_raw)?, plan.mdhd_duration)?;
                    // stbl
                    let mut stbl_body = Vec::new();
                    let template_has_ctts = template.stbl_order.iter().any(|kind| kind == b"ctts");
                    let template_has_stss = template.stbl_order.iter().any(|kind| kind == b"stss");
                    let template_has_stts = template.stbl_order.iter().any(|kind| kind == b"stts");
                    let template_has_chunks = template
                        .stbl_order
                        .iter()
                        .any(|kind| kind == b"stco" || kind == b"co64");
                    let append_table = |kind: &[u8; 4],
                                        stbl_body: &mut Vec<u8>|
                     -> Result<bool, String> {
                        match kind {
                            b"stsd" => {
                                stbl_body.extend_from_slice(&track.output_stsd);
                            }
                            b"stts" => {
                                stbl_body.extend_from_slice(&serialize_stts(&plan.stts)?);
                            }
                            b"ctts" => {
                                if let Some((version, entries)) = &plan.ctts {
                                    stbl_body
                                        .extend_from_slice(&serialize_ctts(*version, entries)?);
                                }
                            }
                            b"stss" => {
                                if let Some(entries) = &plan.stss {
                                    stbl_body.extend_from_slice(&serialize_stss(entries)?);
                                }
                            }
                            b"stsc" => {
                                stbl_body.extend_from_slice(&serialize_stsc(&plan.stsc)?);
                            }
                            b"stsz" => {
                                stbl_body.extend_from_slice(&serialize_stsz(
                                    plan.fixed_size,
                                    &plan.sizes,
                                )?);
                            }
                            b"stco" | b"co64" => {
                                let offsets: Vec<u64> = plan
                                    .relative_chunk_offsets
                                    .iter()
                                    .map(|relative| {
                                        chunk_base
                                            .checked_add(*relative)
                                            .ok_or_else(|| E_TOO_LARGE.to_string())
                                    })
                                    .collect::<Result<_, _>>()?;
                                stbl_body
                                    .extend_from_slice(&serialize_chunk_offsets(&offsets, wide)?);
                            }
                            b"sbgp" => {
                                for sbgp in &plan.sbgps {
                                    stbl_body.extend_from_slice(&serialize_sbgp(sbgp)?);
                                }
                            }
                            b"sgpd" => {
                                if let Some(sgpd) = &track.sgpd {
                                    stbl_body.extend_from_slice(sgpd);
                                }
                            }
                            b"free" | b"skip" => {
                                if let Some((_, raw)) =
                                    template.stbl_extra.iter().find(|(extra, _)| extra == kind)
                                {
                                    stbl_body.extend_from_slice(raw);
                                }
                            }
                            _ => return Err(E_STRUCTURE.into()),
                        }
                        Ok(true)
                    };
                    for kind in &template.stbl_order {
                        append_table(kind, &mut stbl_body)?;
                        if kind == b"stts" {
                            if !template_has_ctts && plan.ctts.is_some() {
                                append_table(b"ctts", &mut stbl_body)?;
                            }
                            if !template_has_stss && plan.stss.is_some() {
                                append_table(b"stss", &mut stbl_body)?;
                            }
                        }
                    }
                    if !template_has_ctts && !template_has_stts && plan.ctts.is_some() {
                        append_table(b"ctts", &mut stbl_body)?;
                    }
                    if !template_has_stss && !template_has_stts && plan.stss.is_some() {
                        append_table(b"stss", &mut stbl_body)?;
                    }
                    if !template_has_chunks {
                        return Err(E_STRUCTURE.into());
                    }
                    let stbl = make_box(b"stbl", &stbl_body)?;
                    let mut minf_body = Vec::new();
                    for child in &template.minf_order {
                        match child {
                            MinfChild::Stbl => minf_body.extend_from_slice(&stbl),
                            MinfChild::Raw(raw) => minf_body.extend_from_slice(raw),
                        }
                    }
                    let minf = make_box(b"minf", &minf_body)?;
                    let mut mdia_body = Vec::new();
                    for child in &template.mdia_order {
                        match child {
                            MdiaChild::Mdhd => mdia_body.extend_from_slice(&mdhd),
                            MdiaChild::Minf => mdia_body.extend_from_slice(&minf),
                            MdiaChild::Raw(raw) => mdia_body.extend_from_slice(raw),
                        }
                    }
                    let mdia = make_box(b"mdia", &mdia_body)?;
                    let mut trak_body = Vec::new();
                    let mut wrote_edts = false;
                    for child in &template.trak_order {
                        match child {
                            TrakChild::Tkhd => trak_body.extend_from_slice(&tkhd),
                            TrakChild::Edts => {
                                trak_body.extend_from_slice(&edts);
                                wrote_edts = true;
                            }
                            TrakChild::Mdia => {
                                if !wrote_edts {
                                    trak_body.extend_from_slice(&edts);
                                    wrote_edts = true;
                                }
                                trak_body.extend_from_slice(&mdia);
                            }
                            TrakChild::Raw(raw) => trak_body.extend_from_slice(raw),
                        }
                    }
                    if !wrote_edts {
                        trak_body.extend_from_slice(&edts);
                    }
                    let trak = make_box(b"trak", &trak_body)?;
                    moov_body.extend_from_slice(&trak);
                    track_cursor += 1;
                }
                MoovChild::Raw(raw) => moov_body.extend_from_slice(raw),
            }
        }
        if track_cursor != track_count {
            return Err(E_STRUCTURE.into());
        }
        make_box(b"moov", &moov_body)
    };
    let moov_wide_dummy = build_moov(0, true)?;
    let wide_bound = (ftyp.len() as u64)
        .checked_add(moov_wide_dummy.len() as u64)
        .and_then(|value| value.checked_add(mdat_header_len))
        .and_then(|value| value.checked_add(payload_len))
        .ok_or_else(|| E_TOO_LARGE.to_string())?;
    let (moov, mdat_header_len_final) = if wide_bound <= u32::MAX as u64 + 1 {
        let moov_narrow_dummy = build_moov(0, false)?;
        let narrow_total = (ftyp.len() as u64)
            .checked_add(moov_narrow_dummy.len() as u64)
            .and_then(|value| value.checked_add(mdat_header_len))
            .and_then(|value| value.checked_add(payload_len))
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        let mdat_payload_virtual = (ftyp.len() as u64)
            .checked_add(moov_narrow_dummy.len() as u64)
            .and_then(|value| value.checked_add(mdat_header_len))
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        let max_relative = plans
            .iter()
            .flat_map(|plan| plan.relative_chunk_offsets.iter().copied())
            .max()
            .unwrap_or(0);
        let fits_narrow = narrow_total <= u32::MAX as u64 + 1
            && mdat_payload_virtual
                .checked_add(max_relative)
                .is_some_and(|value| value <= u32::MAX as u64);
        if fits_narrow {
            let moov = build_moov(mdat_payload_virtual, false)?;
            if moov.len() != moov_narrow_dummy.len() {
                return Err(E_STRUCTURE.into());
            }
            (moov, mdat_header_len)
        } else {
            let mdat_payload_virtual = (ftyp.len() as u64)
                .checked_add(moov_wide_dummy.len() as u64)
                .and_then(|value| value.checked_add(mdat_header_len))
                .ok_or_else(|| E_TOO_LARGE.to_string())?;
            let moov = build_moov(mdat_payload_virtual, true)?;
            if moov.len() != moov_wide_dummy.len() {
                return Err(E_STRUCTURE.into());
            }
            (moov, mdat_header_len)
        }
    } else {
        let mdat_payload_virtual = (ftyp.len() as u64)
            .checked_add(moov_wide_dummy.len() as u64)
            .and_then(|value| value.checked_add(mdat_header_len))
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        let moov = build_moov(mdat_payload_virtual, true)?;
        if moov.len() != moov_wide_dummy.len() {
            return Err(E_STRUCTURE.into());
        }
        (moov, mdat_header_len)
    };
    let mut header = Vec::with_capacity(ftyp.len() + moov.len() + 16);
    header.extend_from_slice(&ftyp);
    header.extend_from_slice(&moov);
    if mdat_header_len_final == 8 {
        let size = u32::try_from(
            payload_len
                .checked_add(8)
                .ok_or_else(|| E_TOO_LARGE.to_string())?,
        )
        .map_err(|_| E_TOO_LARGE.to_string())?;
        put_u32(&mut header, size);
        header.extend_from_slice(b"mdat");
    } else {
        put_u32(&mut header, 1);
        header.extend_from_slice(b"mdat");
        put_u64(
            &mut header,
            payload_len
                .checked_add(16)
                .ok_or_else(|| E_TOO_LARGE.to_string())?,
        );
    }
    let total_size = (header.len() as u64)
        .checked_add(payload_len)
        .ok_or_else(|| E_TOO_LARGE.to_string())?;
    if total_size > MAX_VIRTUAL_BYTES {
        return Err(E_TOO_LARGE.into());
    }
    let header_len = header.len() as u64;
    let mut segments = Vec::with_capacity(parts.len());
    let mut virtual_start = header_len;
    for (part_index, part) in parts.iter().enumerate() {
        segments.push(Segment {
            virtual_start,
            source_start: part.mdat_payload_start,
            len: part.mdat_payload_len,
            part: part_index,
        });
        virtual_start = virtual_start
            .checked_add(part.mdat_payload_len)
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
    }
    if virtual_start != total_size {
        return Err(E_STRUCTURE.into());
    }
    let metadata_bytes: u64 = parts.iter().map(|part| part.metadata_bytes).sum();
    let moov_bytes: u64 = parts.iter().map(|part| part.moov_bytes).sum();
    Ok(VirtualIndex {
        invalidated: AtomicBool::new(false),
        header,
        segments,
        total_size,
        duration_secs: movie_duration as f64 / movie_timescale as f64,
        metadata_bytes,
        moov_bytes,
    })
}

// ── Metadata reading (finite HTTP ranges through the production stream route)

struct MetaSource {
    http: reqwest::Client,
    account: AccountGuard,
    url: String,
    size: u64,
    bytes_read: u64,
    remaining_budget: u64,
}
impl MetaSource {
    async fn fetch(&mut self, start: u64, length: u64) -> Result<Vec<u8>, String> {
        self.account.validate()?;
        if length == 0 {
            return Ok(Vec::new());
        }
        let end = start
            .checked_add(length)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
        if end > self.size {
            return Err(E_SOURCE_CHANGED.into());
        }
        if length > self.remaining_budget {
            return Err(E_TOO_LARGE.into());
        }
        self.remaining_budget -= length;
        let response = tokio::select! {
            biased;
            _ = self.account.replaced() => return Err("ACCOUNT_CHANGED".into()),
            response = self.http.get(&self.url).header("Range", format!("bytes={start}-{}", end - 1)).send() => {
                match response {
                    Ok(response) => response,
                    Err(error) if error.is_timeout() => return Err(E_TIMEOUT.into()),
                    Err(_) => return Err(E_UNAVAILABLE.into()),
                }
            }
        };
        if response.status() == reqwest::StatusCode::CONFLICT
            || response.status() == reqwest::StatusCode::NOT_FOUND
        {
            log::warn!(
                "Virtual index metadata fetch rejected: status={} offset={} length={}",
                response.status().as_u16(),
                start,
                length
            );
            return Err(E_SOURCE_CHANGED.into());
        }
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            log::warn!(
                "Virtual index metadata fetch unexpected status={} offset={} length={}",
                response.status().as_u16(),
                start,
                length
            );
            return Err(E_UNAVAILABLE.into());
        }
        let last = end - 1;
        let expected = format!("bytes {start}-{last}/{total}", total = self.size);
        let observed_range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        if observed_range.as_deref() != Some(expected.as_str())
            || response
                .content_length()
                .is_some_and(|value| value != length)
        {
            log::warn!(
                "Virtual index metadata range mismatch: expected={} observed={:?} content_length={:?} size={}",
                expected,
                observed_range,
                response.content_length(),
                self.size
            );
            return Err(E_SOURCE_CHANGED.into());
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::with_capacity(length as usize);
        loop {
            let next = tokio::select! {
                biased;
                _ = self.account.replaced() => return Err("ACCOUNT_CHANGED".into()),
                next = stream.next() => next,
            };
            let Some(next) = next else { break };
            let next = next.map_err(|_| E_UNAVAILABLE.to_string())?;
            if bytes.len() + next.len() > length as usize {
                return Err(E_SOURCE_CHANGED.into());
            }
            bytes.extend_from_slice(&next);
        }
        self.account.validate()?;
        if bytes.len() as u64 != length {
            return Err(E_SOURCE_CHANGED.into());
        }
        self.bytes_read = self.bytes_read.saturating_add(length);
        Ok(bytes)
    }
}

async fn read_moov_input(source: &mut MetaSource, need_ftyp: bool) -> Result<MoovInput, String> {
    let size = source.size;
    if size < 16 {
        return Err(E_STRUCTURE.into());
    }
    let mut offset = 0u64;
    let mut boxes = 0usize;
    let mut moov = None;
    let mut mdat: Option<(u64, u64)> = None;
    let mut ftyp = None;
    let mut has_ftyp = false;
    while offset < size {
        boxes += 1;
        if boxes > MAX_TOP_BOXES {
            return Err(E_TOO_LARGE.into());
        }
        let remaining = size - offset;
        let header_len = remaining.min(16) as usize;
        let header = source.fetch(offset, header_len as u64).await?;
        if header.len() < 8 {
            return Err(E_STRUCTURE.into());
        }
        let size32 = be_u32(&header, 0)? as u64;
        let kind: [u8; 4] = header[4..8]
            .try_into()
            .map_err(|_| E_STRUCTURE.to_string())?;
        let (box_size, box_header) = if size32 == 1 {
            if header.len() < 16 {
                return Err(E_STRUCTURE.into());
            }
            (be_u64(&header, 8)?, 16u64)
        } else if size32 == 0 {
            (remaining, 8u64)
        } else {
            (size32, 8u64)
        };
        if box_size < box_header || box_size > remaining {
            return Err(E_STRUCTURE.into());
        }
        match &kind {
            b"ftyp" => {
                if has_ftyp {
                    return Err(E_STRUCTURE.into());
                }
                has_ftyp = true;
                if box_size > MAX_FTYP_BYTES {
                    return Err(E_TOO_LARGE.into());
                }
                if need_ftyp {
                    ftyp = Some(source.fetch(offset, box_size).await?);
                }
            }
            b"moov" => {
                if moov.is_some() {
                    return Err(E_STRUCTURE.into());
                }
                if box_size > MAX_MOOV_BYTES as u64 {
                    return Err(E_TOO_LARGE.into());
                }
                moov = Some(source.fetch(offset, box_size).await?);
            }
            b"mdat" => {
                if mdat.is_some() {
                    return Err(E_STRUCTURE.into());
                }
                let payload_start = offset
                    .checked_add(box_header)
                    .ok_or_else(|| E_STRUCTURE.to_string())?;
                let payload_len = box_size - box_header;
                mdat = Some((payload_start, payload_len));
            }
            b"free" | b"skip" | b"wide" | b"udta" => {}
            b"uuid" if box_size >= box_header + 16 => {}
            b"moof" | b"mfra" => return Err(E_FRAGMENTED.into()),
            _ => {
                log::warn!("Virtual index rejected top-level box type={kind:02x?} offset={offset} size={box_size}");
                return Err(E_STRUCTURE.into());
            }
        }
        offset = offset
            .checked_add(box_size)
            .ok_or_else(|| E_STRUCTURE.to_string())?;
    }
    if offset != size {
        return Err(E_STRUCTURE.into());
    }
    let (mdat_payload_start, mdat_payload_len) = mdat.ok_or_else(|| E_STRUCTURE.to_string())?;
    if need_ftyp && ftyp.is_none() {
        return Err(E_STRUCTURE.into());
    }
    Ok(MoovInput {
        ftyp,
        moov: moov.ok_or_else(|| E_STRUCTURE.to_string())?,
        mdat_payload_start,
        mdat_payload_len,
        metadata_bytes: source.bytes_read,
    })
}

struct BuildTicket(Option<String>);

// Count declared samples before allocating expanded sample arrays.
fn declared_samples(input: &MoovInput) -> Result<usize, String> {
    let moov = &input.moov;
    let children = child_boxes(moov, 8, moov.len(), 64)?;
    let mut total = 0usize;
    for track in children.iter().filter(|span| &span.kind == b"trak") {
        let mut container = *track;
        for kind in [b"mdia", b"minf", b"stbl", b"stsz"] {
            let boxes = child_boxes(moov, container.body, container.end, 64)?;
            container = *only_box(&boxes, kind)?;
        }
        let count = be_u32(moov, container.body + 8)? as usize;
        total = total
            .checked_add(count)
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        if total > MAX_TOTAL_SAMPLES {
            return Err(E_TOO_LARGE.into());
        }
    }
    Ok(total)
}
impl Drop for BuildTicket {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            crate::media_access::revoke(&token);
        }
    }
}

/// Bounded container probe used only when a resume lacks timeline hints.
pub(crate) async fn probe_duration(
    account: &AccountGuard,
    folder: Option<i64>,
    part: SourcePart,
) -> Result<f64, String> {
    let token = crate::media_access::issue_internal(
        account.clone(),
        folder,
        &[part.message],
        Some(HashMap::from([(part.message, part.document)])),
    )?;
    let _ticket = BuildTicket(Some(token.clone()));
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| E_UNAVAILABLE.to_string())?;
    let mut source = MetaSource {
        http,
        account: account.clone(),
        url: format!(
            "{}/stream/{}/{}?token={token}",
            crate::stream_base_url(),
            folder.map_or_else(|| "home".into(), |value| value.to_string()),
            part.message
        ),
        size: part.size,
        bytes_read: 0,
        remaining_budget: MAX_BUILD_METADATA_BYTES,
    };
    let input = read_moov_input(&mut source, false).await?;
    let boxes = child_boxes(&input.moov, 8, input.moov.len(), 64)?;
    let span = only_box(&boxes, b"mvhd")?;
    let mvhd = parse_mvhd(&input.moov[span.start..span.end])?;
    if mvhd.timescale == 0 || mvhd.duration == 0 {
        return Err(E_STRUCTURE.into());
    }
    Ok(mvhd.duration as f64 / mvhd.timescale as f64)
}

async fn build_index(
    account: AccountGuard,
    folder: Option<i64>,
    parts: Vec<SourcePart>,
    on_progress: impl Fn(usize, usize),
) -> Result<VirtualIndex, String> {
    account.validate()?;
    if parts.len() < 2 || parts.len() > MAX_PARTS {
        return Err(E_TRACKS.into());
    }
    let messages: Vec<i32> = parts.iter().map(|part| part.message).collect();
    let documents: HashMap<i32, i64> = parts
        .iter()
        .map(|part| (part.message, part.document))
        .collect();
    let token =
        crate::media_access::issue_internal(account.clone(), folder, &messages, Some(documents))
            .map_err(|_| E_BUSY.to_string())?;
    let _ticket = BuildTicket(Some(token.clone()));
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| E_UNAVAILABLE.to_string())?;
    let base = crate::stream_base_url();
    let folder_name = folder.map_or_else(|| "home".into(), |value| value.to_string());
    let mut parsed_parts = Vec::with_capacity(parts.len());
    let mut remaining_budget = MAX_BUILD_METADATA_BYTES;
    let mut total_samples = 0usize;
    for (index, part) in parts.iter().enumerate() {
        on_progress(index + 1, parts.len());
        account.validate()?;
        let mut source = MetaSource {
            http: http.clone(),
            account: account.clone(),
            url: format!("{base}/stream/{folder_name}/{}?token={token}", part.message),
            size: part.size,
            bytes_read: 0,
            remaining_budget,
        };
        let input = read_moov_input(&mut source, index == 0)
            .await
            .inspect_err(|error| {
                log::warn!(
                    "Virtual index rejected phase=container part={}/{} code={error}",
                    index + 1,
                    parts.len()
                );
            })?;
        remaining_budget = source.remaining_budget;
        total_samples = total_samples
            .checked_add(declared_samples(&input)?)
            .ok_or_else(|| E_TOO_LARGE.to_string())?;
        if total_samples > MAX_TOTAL_SAMPLES {
            return Err(E_TOO_LARGE.into());
        }
        // Parse and release each raw moov before reading the next part.
        let mut parsed = tokio::task::spawn_blocking(move || parse_part(input))
            .await
            .map_err(|_| E_UNAVAILABLE.to_string())?
            .inspect_err(|error| {
                log::warn!(
                    "Virtual index rejected phase=tracks part={}/{} code={error}",
                    index + 1,
                    parts.len()
                );
            })?;
        if index > 0 {
            parsed.moov_layout.clear();
        }
        parsed_parts.push(parsed);
    }
    account.validate()?;
    let index = tokio::task::spawn_blocking(move || merge_parts(&parsed_parts))
        .await
        .map_err(|_| E_UNAVAILABLE.to_string())?
        .inspect_err(|error| {
            log::warn!("Virtual index rejected phase=merge code={error}");
        })?;
    Ok(index)
}

// ── Index cache and shared builds ───────────────────────────────────────────

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    root: PathBuf,
    owner: i64,
    generation: u64,
    folder: Option<i64>,
    parts: Vec<(i32, i64, u64)>,
    version: u32,
}
fn cache_key(account: &AccountGuard, folder: Option<i64>, parts: &[SourcePart]) -> CacheKey {
    CacheKey {
        root: account.root.clone(),
        owner: account.owner,
        generation: account.generation(),
        folder,
        parts: parts
            .iter()
            .map(|part| (part.message, part.document, part.size))
            .collect(),
        version: INDEX_FORMAT_VERSION,
    }
}
struct CacheEntry {
    key: CacheKey,
    account: AccountGuard,
    index: Arc<VirtualIndex>,
    bytes: usize,
    last_used: Instant,
}
struct BuildSlot {
    waiters: std::sync::atomic::AtomicUsize,
    cancelled: AtomicBool,
    result: Mutex<Option<Result<Arc<VirtualIndex>, String>>>,
    done: watch::Sender<()>,
    progress: watch::Sender<(usize, usize)>,
    cancel: Notify,
}
impl BuildSlot {
    fn new(parts: usize) -> Self {
        let (done, _) = watch::channel(());
        let (progress, _) = watch::channel((0, parts));
        Self {
            waiters: std::sync::atomic::AtomicUsize::new(1),
            cancelled: AtomicBool::new(false),
            result: Mutex::new(None),
            done,
            progress,
            cancel: Notify::new(),
        }
    }
    fn finish(&self, result: Result<Arc<VirtualIndex>, String>) {
        if let Ok(mut slot) = self.result.lock() {
            if slot.is_none() {
                *slot = Some(result);
            }
        }
        let _ = self.done.send(());
    }
}

static INDEX_CACHE: LazyLock<Mutex<Vec<CacheEntry>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static BUILDING: LazyLock<Mutex<HashMap<CacheKey, Arc<BuildSlot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<VirtualSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn index_size(index: &VirtualIndex) -> usize {
    index.header.len() + index.segments.len() * std::mem::size_of::<Segment>()
}
fn evict_cache(cache: &mut Vec<CacheEntry>, incoming: usize) {
    while cache.len() >= MAX_CACHE_INDEXES
        || cache.iter().map(|entry| entry.bytes).sum::<usize>() + incoming > MAX_CACHE_BYTES
    {
        let Some(oldest) = cache
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(index, _)| index)
        else {
            break;
        };
        cache.remove(oldest);
    }
}
fn insert_cache(account: &AccountGuard, key: CacheKey, index: Arc<VirtualIndex>) {
    let Ok(mut cache) = INDEX_CACHE.lock() else {
        return;
    };
    cache.retain(|entry| entry.account.same_session(account) && entry.key != key);
    let bytes = index_size(&index);
    evict_cache(&mut cache, bytes);
    cache.push(CacheEntry {
        key,
        account: account.clone(),
        index,
        bytes,
        last_used: Instant::now(),
    });
}

pub(crate) fn lookup(
    account: &AccountGuard,
    folder: Option<i64>,
    parts: &[SourcePart],
) -> Option<Arc<VirtualIndex>> {
    if account.validate().is_err() {
        return None;
    }
    let key = cache_key(account, folder, parts);
    let Ok(mut cache) = INDEX_CACHE.lock() else {
        return None;
    };
    cache.retain(|entry| {
        entry.account.validate().is_ok()
            && entry.account.same_session(account)
            && entry.account.generation() == account.generation()
    });
    let entry = cache.iter_mut().find(|entry| entry.key == key)?;
    entry.last_used = Instant::now();
    Some(entry.index.clone())
}

struct WaitGuard {
    slot: Arc<BuildSlot>,
    key: CacheKey,
    armed: bool,
}
impl Drop for WaitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.slot.waiters.fetch_sub(1, Ordering::SeqCst) == 1 {
            let has_result = self
                .slot
                .result
                .lock()
                .map(|result| result.is_some())
                .unwrap_or(false);
            if !has_result {
                self.slot.cancelled.store(true, Ordering::Release);
                self.slot.cancel.notify_waiters();
                if let Ok(mut building) = BUILDING.lock() {
                    if building
                        .get(&self.key)
                        .is_some_and(|slot| Arc::ptr_eq(slot, &self.slot))
                    {
                        building.remove(&self.key);
                    }
                }
            }
        }
    }
}

pub(crate) async fn obtain_building(
    account: AccountGuard,
    folder: Option<i64>,
    parts: Vec<SourcePart>,
    on_progress: impl Fn(usize, usize),
) -> Result<Arc<VirtualIndex>, String> {
    account.validate()?;
    let key = cache_key(&account, folder, &parts);
    if let Some(index) = lookup(&account, folder, &parts) {
        return Ok(index);
    }
    enum SlotChoice {
        Join(Arc<BuildSlot>),
        Lead(Arc<BuildSlot>),
    }
    let choice = {
        let mut building = BUILDING.lock().map_err(|_| E_BUSY.to_string())?;
        if let Some(slot) = building.get(&key) {
            let done = slot
                .result
                .lock()
                .map(|result| result.is_some())
                .unwrap_or(true);
            if !slot.cancelled.load(Ordering::Acquire) && !done {
                slot.waiters.fetch_add(1, Ordering::SeqCst);
                SlotChoice::Join(slot.clone())
            } else {
                let slot = Arc::new(BuildSlot::new(parts.len()));
                building.insert(key.clone(), slot.clone());
                SlotChoice::Lead(slot)
            }
        } else {
            let slot = Arc::new(BuildSlot::new(parts.len()));
            building.insert(key.clone(), slot.clone());
            SlotChoice::Lead(slot)
        }
    };
    let slot = match choice {
        SlotChoice::Join(slot) => slot,
        SlotChoice::Lead(slot) => {
            let build_slot = slot.clone();
            let build_key = key.clone();
            let build_account = account.clone();
            let build_parts = parts.clone();
            let timeout = build_timeout(build_parts.len());
            tokio::spawn(async move {
                let started = Instant::now();
                let progress_slot = build_slot.clone();
                let outcome = {
                    let cancelled = async {
                        loop {
                            if build_slot.cancelled.load(Ordering::Acquire) {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    };
                    tokio::pin!(cancelled);
                    tokio::select! {
                        biased;
                        _ = &mut cancelled => Err(E_CANCELLED.to_string()),
                        _ = build_account.replaced() => Err("ACCOUNT_CHANGED".to_string()),
                        _ = tokio::time::sleep(timeout) => Err(E_TIMEOUT.to_string()),
                        result = build_index(build_account.clone(), folder, build_parts.clone(), move |done, total| {
                            let _ = progress_slot.progress.send((done, total));
                        }) => result,
                    }
                };
                // Clearing and publishing use the same lock and lock order,
                // so a cleared build cannot publish after its cancellation.
                let mut building = BUILDING.lock().unwrap_or_else(|error| error.into_inner());
                let final_result = match outcome {
                    Ok(index) => {
                        if build_slot.cancelled.load(Ordering::Acquire) {
                            Err(E_CANCELLED.to_string())
                        } else if build_account.validate().is_err() {
                            Err("ACCOUNT_CHANGED".to_string())
                        } else {
                            log::info!(
                                "Virtual index built owner={} folder={:?} parts={} virtual_bytes={} metadata_bytes={} moov_bytes={} duration_ms={}",
                                build_account.owner,
                                folder,
                                build_parts.len(),
                                index.total_size,
                                index.metadata_bytes,
                                index.moov_bytes,
                                started.elapsed().as_millis(),
                            );
                            let index = Arc::new(index);
                            insert_cache(&build_account, build_key.clone(), index.clone());
                            Ok(index)
                        }
                    }
                    Err(error) => Err(error),
                };
                build_slot.finish(final_result);
                if building
                    .get(&build_key)
                    .is_some_and(|current| Arc::ptr_eq(current, &build_slot))
                {
                    building.remove(&build_key);
                }
            });
            slot
        }
    };
    let mut guard = WaitGuard {
        slot: slot.clone(),
        key,
        armed: true,
    };
    let mut receiver = slot.done.subscribe();
    let mut progress = slot.progress.subscribe();
    let (done, total) = *progress.borrow_and_update();
    if done > 0 {
        on_progress(done, total);
    }
    loop {
        if let Ok(result) = slot.result.lock() {
            if let Some(result) = result.as_ref() {
                guard.armed = false;
                let cloned = match result {
                    Ok(index) => Ok(index.clone()),
                    Err(error) => Err(error.clone()),
                };
                return cloned;
            }
        }
        tokio::select! {
            biased;
            changed = receiver.changed() => {
                if changed.is_err() {
                    guard.armed = false;
                    return Err(E_UNAVAILABLE.into());
                }
            }
            changed = progress.changed() => {
                if changed.is_ok() {
                    let (done, total) = *progress.borrow_and_update();
                    on_progress(done, total);
                }
            }
        }
    }
}

// ── Sessions and virtual HTTP route ─────────────────────────────────────────

pub(crate) struct OpenSession {
    session: Arc<VirtualSession>,
    url: String,
    duration_secs: f64,
}

pub(crate) fn open_session(
    account: &AccountGuard,
    folder: Option<i64>,
    parts: &[SourcePart],
    index: Arc<VirtualIndex>,
) -> Result<OpenSession, String> {
    account.validate()?;
    let _publishing = BUILDING.lock().map_err(|_| E_BUSY.to_string())?;
    if index.invalidated.load(Ordering::Acquire) {
        return Err(E_CANCELLED.into());
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let session = Arc::new(VirtualSession {
        id: id.clone(),
        token: token.clone(),
        index: index.clone(),
        account: account.clone(),
        folder,
        documents: parts.to_vec(),
        last_used: Mutex::new(Instant::now()),
        closed: AtomicBool::new(false),
        cancel: Notify::new(),
        dirty_sources: Mutex::new(HashMap::new()),
    });
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.retain(|_, session| {
            let keep = session.account.validate().is_ok()
                && session.account.same_session(account)
                && !session.is_closed()
                && session
                    .last_used
                    .lock()
                    .map(|last| last.elapsed() < SESSION_IDLE)
                    .unwrap_or(false);
            if !keep {
                session.mark_closed();
            }
            keep
        });
        while sessions.len() >= MAX_SESSIONS {
            let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| {
                    session
                        .last_used
                        .lock()
                        .map(|last| *last)
                        .unwrap_or_else(|_| Instant::now())
                })
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(removed) = sessions.remove(&oldest) {
                removed.mark_closed();
            }
        }
        sessions.insert(id.clone(), session.clone());
    } else {
        return Err(E_BUSY.into());
    }
    let url = format!(
        "{}/media-virtual/{id}/movie.mp4?token={token}",
        crate::stream_base_url()
    );
    log::info!(
        "Virtual MP4 session opened owner={} parts={} duration_ms={} total_bytes={}",
        account.owner,
        parts.len(),
        (index.duration_secs * 1000.0).round() as u64,
        index.total_size,
    );
    Ok(OpenSession {
        session,
        url,
        duration_secs: index.duration_secs,
    })
}

pub(crate) fn close_session(session: &Arc<VirtualSession>) {
    if let Ok(mut sessions) = SESSIONS.lock() {
        if sessions
            .get(&session.id)
            .is_some_and(|registered| Arc::ptr_eq(registered, session))
        {
            sessions.remove(&session.id);
        }
    }
    session.mark_closed();
}

fn key_matches_file(key: &CacheKey, file_key: Option<&str>) -> bool {
    file_key.is_none_or(|file_key| {
        key.parts.iter().any(|(message, _, _)| {
            file_key == format!("{}_{}_{}", key.owner, key.folder.unwrap_or(0), message)
        })
    })
}

pub(crate) fn invalidate_sources(account: &AccountGuard, folder: Option<i64>, ids: &[i32]) {
    if let Ok(sessions) = SESSIONS.lock() {
        for session in sessions
            .values()
            .filter(|session| session.account.same_session(account) && session.folder == folder)
        {
            if let Ok(mut dirty) = session.dirty_sources.lock() {
                for (index, _) in session
                    .documents
                    .iter()
                    .enumerate()
                    .filter(|(_, part)| ids.is_empty() || ids.contains(&part.message))
                {
                    let revision = dirty.entry(index).or_insert(0);
                    *revision = revision.wrapping_add(1);
                }
            }
        }
    }
}
fn session_matches_file(
    session: &VirtualSession,
    account: &AccountGuard,
    file_key: Option<&str>,
) -> bool {
    session.account.same_session(account)
        && file_key.is_none_or(|file_key| {
            session.documents.iter().any(|part| {
                file_key
                    == format!(
                        "{}_{}_{}",
                        account.owner,
                        session.folder.unwrap_or(0),
                        part.message
                    )
            })
        })
}

/// Stop builds, close sessions and drop indexes affected by cache clearing or
/// account replacement. Build cancellation is scoped to the affected keys.
pub(crate) async fn clear_account(
    account: &AccountGuard,
    file_key: Option<&str>,
) -> Result<(), String> {
    account.validate()?;
    // Fence publication before revoking reads. Otherwise a cancelled build
    // can report a transient read failure to its player during cache clear.
    let building = BUILDING.lock();
    crate::media_access::revoke_scope(account, file_key);
    let mut building = building.map_err(|_| E_BUSY.to_string())?;
    if let Ok(mut cache) = INDEX_CACHE.lock() {
        cache.retain(|entry| {
            let affected =
                entry.account.same_session(account) && key_matches_file(&entry.key, file_key);
            if affected {
                entry.index.invalidated.store(true, Ordering::Release);
            }
            !affected
        });
    }
    {
        let keys: Vec<CacheKey> = building
            .keys()
            .filter(|key| {
                key.root == account.root
                    && key.owner == account.owner
                    && key.generation == account.generation()
                    && key_matches_file(key, file_key)
            })
            .cloned()
            .collect();
        for key in keys {
            if let Some(slot) = building.remove(&key) {
                slot.cancelled.store(true, Ordering::Release);
                slot.finish(Err(E_CANCELLED.to_string()));
                slot.cancel.notify_waiters();
            }
        }
    }
    let affected: Vec<Arc<VirtualSession>> = SESSIONS
        .lock()
        .map(|mut sessions| {
            let ids: Vec<String> = sessions
                .iter()
                .filter(|(_, session)| session_matches_file(session, account, file_key))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id))
                .collect()
        })
        .unwrap_or_default();
    for session in affected {
        session.mark_closed();
    }
    account.validate()
}

#[derive(serde::Deserialize)]
struct VirtualAccess {
    token: Option<String>,
}

fn authorized_session(
    id: &str,
    token: Option<&str>,
) -> Result<Arc<VirtualSession>, actix_web::http::StatusCode> {
    let session = SESSIONS
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(id).cloned())
        .ok_or(actix_web::http::StatusCode::NOT_FOUND)?;
    if !token.is_some_and(|token| {
        constant_time_eq::constant_time_eq(token.as_bytes(), session.token.as_bytes())
    }) {
        return Err(actix_web::http::StatusCode::FORBIDDEN);
    }
    if session.is_closed() || session.account.validate().is_err() {
        close_session(&session);
        return Err(actix_web::http::StatusCode::NOT_FOUND);
    }
    if let Ok(mut last) = session.last_used.lock() {
        *last = Instant::now();
    }
    Ok(session)
}

#[cfg(all(feature = "native-e2e", desktop))]
fn fixture_path(account: &AccountGuard, folder: Option<i64>, part: &SourcePart) -> Option<PathBuf> {
    crate::native_e2e::media_hls::direct_fixture_path(account, folder, part.message, part.document)
}

struct ResolvedSource {
    client: Option<grammers_client::Client>,
    media: grammers_client::types::Media,
    document: i64,
}

#[cfg(all(feature = "native-e2e", desktop))]
fn disk_stream(
    path: PathBuf,
    start: u64,
    length: u64,
    account: AccountGuard,
    trace: Option<Arc<crate::server::media_trace::MediaTrace>>,
) -> impl futures::Stream<Item = Result<web::Bytes, actix_web::Error>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    crate::server::media_reader::ordered_chunks(
        start,
        length,
        Some(account),
        Duration::from_secs(15),
        trace,
        move |offset, limit| {
            let path = path.clone();
            async move {
                let mut file = tokio::fs::File::open(path)
                    .await
                    .map_err(actix_web::error::ErrorBadGateway)?;
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(actix_web::error::ErrorBadGateway)?;
                let mut block = vec![0; limit as usize];
                let count = file
                    .read(&mut block)
                    .await
                    .map_err(actix_web::error::ErrorBadGateway)?;
                block.truncate(count);
                Ok(web::Bytes::from(block))
            }
        },
    )
}

fn source_stream<'a>(
    session: &'a VirtualSession,
    account: &'a AccountGuard,
    resolved: &'a ResolvedSource,
    part_index: usize,
    source_start: u64,
    length: u64,
    trace: Option<Arc<crate::server::media_trace::MediaTrace>>,
) -> impl futures::Stream<Item = Result<web::Bytes, actix_web::Error>> + use<'a> {
    async_stream::stream! {
        #[cfg(all(feature = "native-e2e", desktop))]
        if let Some(part) = session.documents.get(part_index) {
            if let Some(path) = fixture_path(account, session.folder, part) {
                if resolved.document == part.document {
                    let stream = disk_stream(path, source_start, length, account.clone(), trace);
                    futures::pin_mut!(stream);
                    while let Some(item) = stream.next().await {
                        yield item;
                    }
                    return;
                }
            }
        }
        let _ = (session.documents.get(part_index), resolved.document);
        let Some(client) = &resolved.client else {
            yield Err(actix_web::error::ErrorBadGateway("Virtual media source is unavailable"));
            return;
        };
        let stream = crate::server::media_reader::telegram_chunks(
            client,
            &resolved.media,
            source_start,
            length,
            Some(account.clone()),
            trace,
        );
        futures::pin_mut!(stream);
        while let Some(item) = stream.next().await {
            yield item;
        }
    }
}

async fn wait_closed(session: &VirtualSession) {
    loop {
        if session.is_closed() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn virtual_chunks(
    session: Arc<VirtualSession>,
    index: Arc<VirtualIndex>,
    resolved: Arc<HashMap<usize, ResolvedSource>>,
    start: u64,
    length: u64,
    account: AccountGuard,
    trace: Option<Arc<crate::server::media_trace::MediaTrace>>,
) -> impl futures::Stream<Item = Result<web::Bytes, actix_web::Error>> + 'static {
    async_stream::stream! {
        let aligned = start;
        // The shared HTTP slicer consumes an alignment prefix. Supply that
        // prefix without resolving/reading bytes outside the requested range.
        let padding = (start % READ_ALIGNMENT) as usize;
        if padding > 0 { yield Ok(web::Bytes::from(vec![0; padding])); }
        let end = match start.checked_add(length) {
            Some(end) => end.min(index.total_size),
            None => index.total_size,
        };
        let header_len = index.header.len() as u64;
        if aligned < header_len {
            let to = end.min(header_len);
            if to > aligned {
                yield Ok(web::Bytes::copy_from_slice(&index.header[aligned as usize..to as usize]));
            }
        }
        let mut cursor = aligned.max(header_len);
        while cursor < end {
            if session.is_closed() {
                yield Err(actix_web::error::ErrorNotFound("Virtual media session closed"));
                return;
            }
            let Some(segment) = index.segments.iter().find(|segment| {
                cursor >= segment.virtual_start
                    && cursor < segment.virtual_start.saturating_add(segment.len)
            }) else {
                yield Err(actix_web::error::ErrorBadGateway("Virtual media mapping is incomplete"));
                return;
            };
            let segment_end = segment.virtual_start.saturating_add(segment.len);
            let slice_end = end.min(segment_end);
            let source_start = segment.source_start + (cursor - segment.virtual_start);
            let source_len = slice_end - cursor;
            let Some(part) = resolved.get(&segment.part) else {
                yield Err(actix_web::error::ErrorBadGateway("Virtual media source is unavailable"));
                return;
            };
            let stream = source_stream(
                &session,
                &account,
                part,
                segment.part,
                source_start,
                source_len,
                trace.clone(),
            );
            futures::pin_mut!(stream);
            let mut skip = (source_start % READ_ALIGNMENT) as usize;
            let mut remaining = source_len as usize;
            while remaining > 0 {
                if session.dirty_sources.lock().map_or(true, |dirty| dirty.contains_key(&segment.part)) {
                    yield Err(actix_web::error::ErrorBadGateway("Virtual media source needs revalidation"));
                    return;
                }
                let next = tokio::select! {
                    biased;
                    _ = wait_closed(&session) => {
                        yield Err(actix_web::error::ErrorNotFound("Virtual media session closed"));
                        return;
                    }
                    next = stream.next() => next,
                };
                match next {
                    Some(Ok(mut bytes)) => {
                        if skip >= bytes.len() {
                            skip -= bytes.len();
                            continue;
                        }
                        if skip > 0 {
                            bytes = bytes.slice(skip..);
                            skip = 0;
                        }
                        if bytes.len() > remaining {
                            bytes = bytes.slice(..remaining);
                        }
                        if bytes.is_empty() {
                            continue;
                        }
                        remaining -= bytes.len();
                        yield Ok(bytes);
                    }
                    Some(Err(error)) => {
                        if !session.is_closed() && account.validate().is_ok() {
                            if let Some(part) = session.documents.get(segment.part) {
                                crate::commands::video_metadata::invalidate_plain_video(&account, session.folder, &[part.message]);
                            }
                        }
                        yield Err(error);
                        return;
                    }
                    None => {
                        yield Err(actix_web::error::ErrorBadGateway("Virtual media source ended early"));
                        return;
                    }
                }
            }
            cursor = slice_end;
        }
    }
}

#[actix_web::route("/media-virtual/{id}/movie.mp4", method = "GET", method = "HEAD")]
async fn serve_virtual(
    req: HttpRequest,
    id: web::Path<String>,
    access: web::Query<VirtualAccess>,
) -> HttpResponse {
    let session = match authorized_session(&id, access.token.as_deref()) {
        Ok(session) => session,
        Err(status) => {
            return HttpResponse::build(status).finish();
        }
    };
    let Some(root) = req.app_data::<web::Data<crate::share_routes::ShareAccountRoot>>() else {
        return HttpResponse::ServiceUnavailable().finish();
    };
    let Ok(account) = AccountGuard::open(&root.0, None) else {
        close_session(&session);
        return HttpResponse::NotFound().finish();
    };
    if !session.account.same_session(&account) || account.validate().is_err() {
        close_session(&session);
        return HttpResponse::NotFound().finish();
    }
    let Some(state) = req
        .app_data::<web::Data<Arc<crate::commands::TelegramState>>>()
        .map(|value| value.get_ref().clone())
    else {
        return HttpResponse::ServiceUnavailable().finish();
    };
    // Resolve only sources intersecting this exact request (plus locally
    // invalidated identities). HEAD and index-only reads need no remote lookup.
    let requested = match crate::server::select_range(&req, session.index.total_size) {
        crate::server::RangeSelection::Full => 0..session.index.total_size,
        crate::server::RangeSelection::Partial(start, end) => start..end + 1,
        crate::server::RangeSelection::Unsatisfiable => 0..0,
    };
    let dirty_revisions = session
        .dirty_sources
        .lock()
        .map(|dirty| dirty.clone())
        .unwrap_or_default();
    let mut needed: std::collections::HashSet<usize> = dirty_revisions.keys().copied().collect();
    if req.method() != actix_web::http::Method::HEAD {
        needed.extend(
            session
                .index
                .segments
                .iter()
                .filter(|segment| {
                    segment.virtual_start < requested.end
                        && segment.virtual_start.saturating_add(segment.len) > requested.start
                })
                .map(|segment| segment.part),
        );
    }
    // Cached media is never a cached authorization: recheck local protection.
    for part in &session.documents {
        if crate::workspace::envelope_cache::require_unregistered(
            &account,
            session.folder,
            part.message,
            Some(part.document),
        )
        .await
        .is_err()
        {
            close_session(&session);
            return HttpResponse::Conflict().body("MEDIA_SOURCE_CHANGED");
        }
    }
    let mut resolved = HashMap::with_capacity(needed.len());
    for part_index in needed {
        let part = &session.documents[part_index];
        let pair = tokio::select! {
            biased;
            _ = session.account.replaced() => return HttpResponse::NotFound().finish(),
            result = crate::commands::video_metadata::plain_video(&state, &account, session.folder, part.message) => result,
        };
        let (client, media) = match pair {
            Ok(Some(pair)) => pair,
            Ok(None) => return HttpResponse::ServiceUnavailable().finish(),
            Err(error)
                if error == "File not found"
                    || error == "No media"
                    || error == "Not a document"
                    || error.contains("ENCRYPTED")
                    || error.contains("PROTECTED")
                    || error == crate::multipart::presentation::UNAVAILABLE =>
            {
                close_session(&session);
                return HttpResponse::Conflict().body("MEDIA_SOURCE_CHANGED");
            }
            Err(_) => return HttpResponse::ServiceUnavailable().finish(),
        };
        let identity = match &media {
            grammers_client::types::Media::Document(document) => {
                Some((document.id(), document.size()))
            }
            _ => None,
        };
        if identity != Some((part.document, part.size as i64)) {
            close_session(&session);
            return HttpResponse::Conflict().body("MEDIA_SOURCE_CHANGED");
        }
        resolved.insert(
            part_index,
            ResolvedSource {
                client: Some(client),
                media,
                document: part.document,
            },
        );
        if let Ok(mut dirty) = session.dirty_sources.lock() {
            if dirty.get(&part_index) == dirty_revisions.get(&part_index) {
                dirty.remove(&part_index);
            }
        }
    }
    if !session.account.same_session(&account) || account.validate().is_err() {
        close_session(&session);
        return HttpResponse::NotFound().finish();
    }
    let Some(bandwidth) = req
        .app_data::<web::Data<Arc<crate::bandwidth::BandwidthManager>>>()
        .map(|value| value.get_ref().clone())
    else {
        return HttpResponse::ServiceUnavailable().finish();
    };
    let Some(network) = req
        .app_data::<web::Data<Arc<crate::vpn_optimizer::NetworkConfig>>>()
        .map(|value| value.get_ref().clone())
    else {
        return HttpResponse::ServiceUnavailable().finish();
    };
    let index = session.index.clone();
    let session_for_stream = session.clone();
    let resolved = Arc::new(resolved);
    let account_for_stream = account.clone();
    crate::server::build_media_response_from_source(
        index.total_size,
        &req,
        "video/mp4",
        None,
        crate::server::StreamingExtras {
            bandwidth,
            network,
            extra_headers: vec![("Cache-Control", "private, no-store".into())],
            log_label: "Virtual MP4",
        },
        Some(account),
        move |start, length, trace| {
            virtual_chunks(
                session_for_stream,
                index,
                resolved,
                start,
                length,
                account_for_stream,
                trace,
            )
        },
    )
}

pub(crate) fn configure_routes(config: &mut web::ServiceConfig) {
    config.service(serve_virtual);
}

impl OpenSession {
    pub(crate) fn into_parts(self) -> (Arc<VirtualSession>, String, f64) {
        (self.session, self.url, self.duration_secs)
    }
}
pub(crate) type VirtualSessionHandle = Arc<VirtualSession>;

#[cfg(feature = "native-e2e")]
pub(crate) fn cache_report() -> serde_json::Value {
    let entries = INDEX_CACHE
        .lock()
        .map(|cache| {
            cache
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "parts": entry.key.parts.iter().map(|(message, document, size)| serde_json::json!([message, document, size])).collect::<Vec<_>>(),
                        "bytes": entry.bytes,
                        "duration_secs": entry.index.duration_secs,
                        "total_size": entry.index.total_size,
                        "metadata_bytes": entry.index.metadata_bytes,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let sessions = SESSIONS.lock().map(|sessions| sessions.len()).unwrap_or(0);
    let building = BUILDING.lock().map(|building| building.len()).unwrap_or(0);
    serde_json::json!({"indexes": entries, "sessions": sessions, "building": building, "source_tickets": crate::media_access::ticket_count(), "source_snapshots": crate::commands::video_metadata::retained_source_count()})
}
