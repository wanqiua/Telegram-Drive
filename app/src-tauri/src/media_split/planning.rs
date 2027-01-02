//! Source metadata is streamed; only keyframe boundaries and a small durable
//! recipe are retained. No complete group of media files is prepared here.
use super::*;
use std::collections::HashMap;
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Clone)]
pub(super) struct Header {
    pub streams: Vec<StreamDescriptor>,
    pub primary: u32,
    pub start: f64,
    pub end: f64,
    pub repeated: u64,
}

pub(super) fn probe(ffmpeg: &Path) -> PathBuf {
    ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    })
}

pub(super) async fn header(
    ffmpeg: &Path,
    path: &Path,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<Header, String> {
    let bytes = output(
        Command::new(probe(ffmpeg))
            .args([
                "-v",
                "error",
                "-show_streams",
                "-show_format",
                "-of",
                "json",
            ])
            .arg(path),
        cancel,
        account,
    )
    .await?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "MEDIA_SPLIT_METADATA_INVALID")?;
    let array = value["streams"]
        .as_array()
        .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
    if array.is_empty() || array.len() > 64 {
        return Err("MEDIA_SPLIT_STREAM_LIMIT".into());
    }
    let mut streams = Vec::new();
    let mut repeated = 0_u64;
    for stream in array {
        let index = stream["index"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
        let kind = stream["codec_type"].as_str().unwrap_or("data").to_owned();
        if matches!(stream["codec_tag_string"].as_str(), Some("encv" | "enca")) {
            return Err("MEDIA_SPLIT_CONTAINER_UNSUPPORTED".into());
        }
        let attachment =
            stream["disposition"]["attached_pic"].as_i64() == Some(1) || kind == "attachment";
        let (num, den) = stream["time_base"]
            .as_str()
            .unwrap_or("1/1000")
            .split_once('/')
            .and_then(|(num, den)| Some((num.parse::<i64>().ok()?, den.parse::<i64>().ok()?)))
            .filter(|(num, den)| *num > 0 && *den > 0)
            .ok_or("MEDIA_SPLIT_TIMESTAMPS_UNAVAILABLE")?;
        repeated = repeated.saturating_add(stream["extradata_size"].as_u64().unwrap_or(0));
        streams.push(StreamDescriptor {
            index,
            kind,
            numerator: num,
            denominator: den,
            attachment,
        });
    }
    let primary = streams
        .iter()
        .find(|stream| stream.kind == "video" && !stream.attachment)
        .or_else(|| streams.iter().find(|stream| stream.kind == "audio"))
        .map(|stream| stream.index)
        .ok_or("MEDIA_SPLIT_NO_PLAYABLE_STREAM")?;
    let number = |value: &serde_json::Value| {
        value
            .as_str()
            .and_then(|value| value.parse::<f64>().ok())
            .or_else(|| value.as_f64())
            .filter(|value| value.is_finite())
    };
    let start = number(&value["format"]["start_time"]).unwrap_or(0.0);
    let duration =
        number(&value["format"]["duration"]).ok_or("MEDIA_SPLIT_DURATION_UNAVAILABLE")?;
    if duration <= 0.0 {
        return Err("MEDIA_SPLIT_DURATION_UNAVAILABLE".into());
    }
    Ok(Header {
        streams,
        primary,
        start,
        end: start + duration,
        repeated,
    })
}

#[derive(Clone)]
pub(super) struct Packet {
    pub stream: u32,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub size: u64,
    pub key: bool,
    pub digest: String,
}

fn packet(line: &[u8]) -> Result<Option<Packet>, String> {
    let line = std::str::from_utf8(line).map_err(|_| "MEDIA_SPLIT_METADATA_INVALID")?;
    let fields: HashMap<_, _> = line
        .trim()
        .split('|')
        .filter_map(|field| field.split_once('='))
        .collect();
    let Some(index) = fields.get("stream_index") else {
        return Ok(None);
    };
    let stream = index.parse().map_err(|_| "MEDIA_SPLIT_METADATA_INVALID")?;
    let pts = fields
        .get("pts")
        .and_then(|value| value.parse().ok())
        .or_else(|| fields.get("dts").and_then(|value| value.parse().ok()))
        .ok_or("MEDIA_SPLIT_TIMESTAMPS_UNAVAILABLE")?;
    let dts = fields
        .get("dts")
        .and_then(|value| value.parse().ok())
        .unwrap_or(pts);
    let size = fields
        .get("size")
        .and_then(|value| value.parse().ok())
        .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
    Ok(Some(Packet {
        stream,
        pts,
        dts,
        size,
        duration: fields
            .get("duration")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        key: fields.get("flags").is_some_and(|value| value.contains('K')),
        digest: fields
            .get("data_hash")
            .copied()
            .unwrap_or_default()
            .to_owned(),
    }))
}

pub(super) async fn packets<T, F>(
    ffmpeg: &Path,
    path: &Path,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
    initial: T,
    mut visit: F,
    hash: bool,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnMut(&mut T, Packet) -> Result<(), String> + Send + 'static,
{
    let mut command = Command::new(probe(ffmpeg));
    command.args([
        "-v",
        "error",
        "-show_packets",
        "-show_entries",
        "packet=stream_index,pts,dts,duration,size,flags,data_hash",
        "-of",
        "compact=p=0:nk=0",
    ]);
    if hash {
        command.args(["-show_data_hash", "SHA256"]);
    }
    command.arg(path);
    process::run(&mut command, cancel, account, move |stdout| async move {
        let mut reader = BufReader::new(stdout);
        let mut result = initial;
        loop {
            let mut line = Vec::new();
            loop {
                let buffer = reader.fill_buf().await.map_err(|error| error.to_string())?;
                if buffer.is_empty() {
                    break;
                }
                let length = buffer
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map(|index| index + 1)
                    .unwrap_or(buffer.len());
                if line.len() + length > 65_536 {
                    return Err("MEDIA_SPLIT_METADATA_LIMIT".into());
                }
                let complete = buffer[length - 1] == b'\n';
                line.extend_from_slice(&buffer[..length]);
                reader.consume(length);
                if complete {
                    break;
                }
            }
            if line.is_empty() {
                break;
            }
            if let Some(packet) = packet(&line)? {
                visit(&mut result, packet)?;
            }
        }
        Ok(result)
    })
    .await
}

#[derive(Clone)]
struct Keyframe {
    pts: i64,
    dts: i64,
}
struct Scan {
    header: Header,
    keys: Vec<Keyframe>,
    end: f64,
    chunks: Vec<(i64, i64)>,
    chunk_bytes: u64,
    target: u64,
}

fn seconds(value: i64, stream: &StreamDescriptor) -> f64 {
    value as f64 * stream.numerator as f64 / stream.denominator as f64
}

/// Exact signed ceiling between track clocks; avoid rounding away a boundary
/// packet when audio and video have different time bases.
pub(super) fn rescale(
    value: i64,
    from: &StreamDescriptor,
    to: &StreamDescriptor,
) -> Result<i64, String> {
    let numerator = i128::from(value) * i128::from(from.numerator) * i128::from(to.denominator);
    let denominator = i128::from(from.denominator) * i128::from(to.numerator);
    let rounded = numerator / denominator + i128::from(numerator % denominator > 0);
    i64::try_from(rounded).map_err(|_| "MEDIA_SPLIT_TIMESTAMPS_UNAVAILABLE".into())
}

pub(super) async fn build(
    ffmpeg: &Path,
    path: &Path,
    limit: u64,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<SplitPlan, String> {
    let header = header(ffmpeg, path, cancel, account).await?;
    let margin = (limit / 5).max(4096).min(limit / 2);
    let initial = Scan {
        end: header.end,
        header: header.clone(),
        keys: Vec::new(),
        chunks: Vec::new(),
        chunk_bytes: 0,
        target: limit.saturating_sub(margin).saturating_sub(header.repeated),
    };
    if initial.target == 0 {
        return Err("MEDIA_SPLIT_METADATA_TOO_LARGE".into());
    }
    let mut scan = packets(
        ffmpeg,
        path,
        cancel,
        account,
        initial,
        |scan, packet| {
            let stream = scan
                .header
                .streams
                .iter()
                .find(|stream| stream.index == packet.stream)
                .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
            scan.end = scan
                .end
                .max(seconds(packet.pts.saturating_add(packet.duration), stream));
            if stream.attachment {
                return Ok(());
            }
            let weighted = packet.size.saturating_add(24);
            if packet.stream == scan.header.primary && (packet.key || stream.kind == "audio") {
                let key = Keyframe {
                    pts: packet.pts,
                    dts: packet.dts,
                };
                if scan
                    .keys
                    .last()
                    .is_none_or(|previous| key.pts > previous.pts)
                {
                    if scan.keys.len() >= 2_000_000 {
                        return Err("MEDIA_SPLIT_METADATA_LIMIT".into());
                    }
                    if scan.chunk_bytes >= scan.target && !scan.chunks.is_empty() {
                        scan.chunks.push((key.pts, key.dts));
                        scan.chunk_bytes = 0;
                    } else if scan.chunks.is_empty() {
                        scan.chunks.push((key.pts, key.dts));
                    }
                    scan.keys.push(key);
                }
            }
            scan.chunk_bytes = scan.chunk_bytes.saturating_add(weighted);
            Ok(())
        },
        false,
    )
    .await?;
    if scan.keys.len() < 2 {
        return Err("MEDIA_SPLIT_NO_SAFE_BOUNDARY".into());
    }
    let primary = header
        .streams
        .iter()
        .find(|stream| stream.index == header.primary)
        .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
    if scan.chunks.len() == 1 {
        let middle = (header.start + scan.end) / 2.0;
        let key = scan
            .keys
            .iter()
            .skip(1)
            .min_by(|a, b| {
                (seconds(a.pts, primary) - middle)
                    .abs()
                    .total_cmp(&(seconds(b.pts, primary) - middle).abs())
            })
            .ok_or("MEDIA_SPLIT_NO_SAFE_BOUNDARY")?;
        scan.chunks.push((key.pts, key.dts));
    }
    // An oversized GOP is detected before any media payload is written.
    for _ in 0..8 {
        if scan.chunks.len() > 128 {
            return Err("MEDIA_SPLIT_PART_LIMIT".into());
        }
        let mut parts = Vec::new();
        for index in 0..scan.chunks.len() {
            let start = if index == 0 {
                header.start.min(seconds(scan.chunks[0].0, primary))
            } else {
                seconds(scan.chunks[index].0, primary)
            };
            let end = scan
                .chunks
                .get(index + 1)
                .map(|key| seconds(key.0, primary))
                .unwrap_or(scan.end);
            let ranges = header
                .streams
                .iter()
                .map(|stream| {
                    let dts = stream.kind == "video";
                    let key = scan.chunks[index];
                    let lower = if dts { key.1 } else { key.0 };
                    let upper = scan
                        .chunks
                        .get(index + 1)
                        .map(|key| if dts { key.1 } else { key.0 });
                    Ok(StreamRange {
                        stream: stream.index,
                        start: if index == 0 || stream.attachment {
                            None
                        } else {
                            Some(rescale(lower, primary, stream)?)
                        },
                        end: if stream.attachment {
                            None
                        } else {
                            upper
                                .map(|value| rescale(value, primary, stream))
                                .transpose()?
                        },
                        dts,
                        packets: 0,
                        packet_digest: String::new(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            parts.push(PartSpan {
                start_time: start,
                end_time: end,
                expected_max_bytes: limit,
                ranges,
            });
        }
        let mut plan = SplitPlan {
            version: 1,
            source_start_time: parts[0].start_time,
            source_end_time: scan.end,
            primary_stream: header.primary,
            parts,
            streams: header.streams.clone(),
        };
        let sizes = audit(ffmpeg, path, &mut plan, cancel, account).await?;
        let oversized: Vec<_> = sizes
            .iter()
            .enumerate()
            .filter_map(|(index, size)| (size.saturating_add(margin / 2) > limit).then_some(index))
            .collect();
        if oversized.is_empty() {
            plan.validate(plan.parts.len(), limit)?;
            return Ok(plan);
        }
        for index in oversized.into_iter().rev() {
            let start = plan.parts[index].start_time;
            let end = plan.parts[index].end_time;
            let middle = (start + end) / 2.0;
            let key = scan
                .keys
                .iter()
                .filter(|key| {
                    let time = seconds(key.pts, primary);
                    time > start + 0.000_001 && time < end - 0.000_001
                })
                .min_by(|first, second| {
                    (seconds(first.pts, primary) - middle)
                        .abs()
                        .total_cmp(&(seconds(second.pts, primary) - middle).abs())
                })
                .ok_or("MEDIA_SPLIT_KEYFRAME_TOO_LARGE")?;
            scan.chunks.insert(index + 1, (key.pts, key.dts));
        }
    }
    Err("MEDIA_SPLIT_KEYFRAME_TOO_LARGE".into())
}

struct Audit {
    plan: SplitPlan,
    hashes: Vec<Vec<Sha256>>,
    counts: Vec<Vec<u64>>,
    sizes: Vec<u64>,
}
pub(super) async fn audit(
    ffmpeg: &Path,
    path: &Path,
    plan: &mut SplitPlan,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<Vec<u64>, String> {
    let initial = Audit {
        plan: plan.clone(),
        hashes: vec![vec![Sha256::new(); plan.streams.len()]; plan.parts.len()],
        counts: vec![vec![0; plan.streams.len()]; plan.parts.len()],
        sizes: vec![4096; plan.parts.len()],
    };
    let mut result = packets(
        ffmpeg,
        path,
        cancel,
        account,
        initial,
        |result, packet| {
            let stream_index = result
                .plan
                .streams
                .iter()
                .position(|stream| stream.index == packet.stream)
                .ok_or("MEDIA_SPLIT_METADATA_INVALID")?;
            let attachment = result.plan.streams[stream_index].attachment;
            if packet.digest.len() != 71 || !packet.digest.starts_with("SHA256:") {
                return Err("MEDIA_SPLIT_PACKET_PROOF_UNAVAILABLE".into());
            }
            for (index, part) in result.plan.parts.iter().enumerate() {
                let range = &part.ranges[stream_index];
                let time = if range.dts { packet.dts } else { packet.pts };
                if attachment
                    || range.start.is_none_or(|start| time >= start)
                        && range.end.is_none_or(|end| time < end)
                {
                    result.hashes[index][stream_index].update(packet.digest.as_bytes());
                    result.counts[index][stream_index] += 1;
                    result.sizes[index] = result.sizes[index]
                        .saturating_add(packet.size)
                        .saturating_add(24);
                }
            }
            Ok(())
        },
        true,
    )
    .await?;
    for (index, part) in plan.parts.iter_mut().enumerate() {
        for (stream, range) in part.ranges.iter_mut().enumerate() {
            range.packets = result.counts[index][stream];
            range.packet_digest = format!(
                "{:x}",
                std::mem::take(&mut result.hashes[index][stream]).finalize()
            );
        }
    }
    Ok(result.sizes)
}

pub(super) async fn verify_part(
    ffmpeg: &Path,
    path: &Path,
    plan: &SplitPlan,
    index: usize,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<(), String> {
    let initial = (
        vec![Sha256::new(); plan.streams.len()],
        vec![0_u64; plan.streams.len()],
        plan.streams.clone(),
    );
    let mut result = packets(
        ffmpeg,
        path,
        cancel,
        account,
        initial,
        |result, packet| {
            let index = result
                .2
                .iter()
                .position(|stream| stream.index == packet.stream)
                .ok_or("MEDIA_SPLIT_STREAM_MISMATCH")?;
            result.0[index].update(packet.digest.as_bytes());
            result.1[index] += 1;
            Ok(())
        },
        true,
    )
    .await?;
    for (stream, range) in plan.parts[index].ranges.iter().enumerate() {
        let digest = format!("{:x}", std::mem::take(&mut result.0[stream]).finalize());
        if result.1[stream] != range.packets || digest != range.packet_digest {
            return Err("MEDIA_SPLIT_PACKET_MISMATCH".into());
        }
    }
    Ok(())
}

pub(super) async fn generate(
    ffmpeg: &Path,
    source: &Path,
    plan: &SplitPlan,
    index: usize,
    target: &Path,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
) -> Result<(), String> {
    let part = plan.parts.get(index).ok_or("MEDIA_SPLIT_PLAN_INVALID")?;
    let limit = part.expected_max_bytes;
    let offset_us = (-plan.source_start_time * 1_000_000.0).round() as i64;
    let mut command = Command::new(ffmpeg);
    command.args(["-hide_banner", "-v", "error", "-nostdin", "-copyts"]);
    #[cfg(feature = "native-e2e")]
    if account.root.join(".native-e2e-fixture").is_file()
        && account.root.join(".media-split-slow-source").is_file()
    {
        command.arg("-re");
    }
    if index > 0 {
        command
            .args(["-seek_timestamp", "1", "-ss"])
            .arg(format!("{:.9}", part.start_time - 0.25));
    }
    command
        .arg("-itsoffset")
        .arg(format!("{:.6}", offset_us as f64 / 1_000_000.0))
        .arg("-i")
        .arg(source)
        .args(["-map", "0", "-c", "copy", "-copytb", "1", "-to"])
        .arg(format!(
            "{:.9}",
            part.end_time - plan.source_start_time + 0.5
        ));
    for (stream, range) in plan.streams.iter().zip(&part.ranges) {
        if stream.attachment {
            continue;
        }
        let scaled = i128::from(offset_us) * i128::from(stream.denominator);
        let denominator = 1_000_000_i128 * i128::from(stream.numerator);
        let half = denominator / 2;
        let shift = i64::try_from(if scaled >= 0 {
            (scaled + half) / denominator
        } else {
            (scaled - half) / denominator
        })
        .map_err(|_| "MEDIA_SPLIT_TIMESTAMPS_UNAVAILABLE")?;
        let field = if range.dts { "dts" } else { "pts" };
        let mut drops = Vec::new();
        if let Some(start) = range.start {
            drops.push(format!("lt({field},{})", start.saturating_add(shift)));
        }
        if let Some(end) = range.end {
            drops.push(format!("gte({field},{})", end.saturating_add(shift)));
        }
        if !drops.is_empty() {
            command
                .arg(format!("-bsf:{}", stream.index))
                .arg(format!("noise=amount=0:drop='{}'", drops.join("+")));
        }
    }
    command
        .arg("-output_ts_offset")
        .arg(format!(
            "{:.9}",
            -(part.start_time - plan.source_start_time)
        ))
        .args(["-avoid_negative_ts", "disabled", "-fs"])
        .arg(limit.to_string());
    if is_mp4_family_ext(
        source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default(),
    ) {
        command.args(["-movflags", "+faststart"]);
    }
    command.arg(target);
    output(&mut command, cancel, account).await?;
    let size = std::fs::metadata(target)
        .map_err(|error| error.to_string())?
        .len();
    if size == 0 || size > limit {
        return Err("MEDIA_SPLIT_PART_LIMIT".into());
    }
    verify_part(ffmpeg, target, plan, index, cancel, account).await
}
