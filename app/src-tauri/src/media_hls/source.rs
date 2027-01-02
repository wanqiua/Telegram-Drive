//! Bounded MP4 metadata ranges. No media payload/full source is cached here.
use super::*;
use mp4parse::{CodecType, SampleEntry, TimeOffsetVersion, TrackType};

pub(super) struct SourceIndex {
    pub duration: f64,
    pub boundaries: Vec<f64>,
    pub content_end: u64,
    pub total_size: u64,
}

pub(super) async fn range(
    http: &reqwest::Client,
    account: &AccountGuard,
    url: &str,
    start: u64,
    length: u64,
    total: u64,
) -> Result<Vec<u8>, String> {
    account.validate()?;
    let response = tokio::select! {
        biased;
        _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
        response = http.get(url).header("Range", format!("bytes={start}-{}", start + length - 1)).send() =>
            response.map_err(|_| "MEDIA_HLS_SOURCE_UNAVAILABLE")?,
    };
    let expected = format!("bytes {start}-{}/{total}", start + length - 1);
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT
        || response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            != Some(expected.as_str())
        || response.content_length().is_some_and(|size| size != length)
    {
        return Err("MEDIA_HLS_RANGE_UNAVAILABLE".into());
    }
    use futures::StreamExt;
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::with_capacity(length as usize);
    loop {
        let next = tokio::select! {
            biased;
            _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
            next = stream.next() => next,
        };
        let Some(next) = next else {
            break;
        };
        let next = next.map_err(|_| "MEDIA_HLS_SOURCE_UNAVAILABLE")?;
        if bytes.len() + next.len() > length as usize {
            return Err("MEDIA_HLS_RANGE_UNAVAILABLE".into());
        }
        bytes.extend_from_slice(&next);
    }
    account.validate()?;
    if bytes.len() as u64 != length {
        return Err("MEDIA_HLS_RANGE_UNAVAILABLE".into());
    }
    Ok(bytes)
}

pub(super) async fn index(account: &AccountGuard, url: &str) -> Result<SourceIndex, String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "MEDIA_HLS_SOURCE_UNAVAILABLE")?;
    account.validate()?;
    let response = tokio::select! {
        biased;
        _ = account.replaced() => return Err("ACCOUNT_CHANGED".into()),
        response = http.head(url).send() => response.map_err(|_| "MEDIA_HLS_SOURCE_UNAVAILABLE")?,
    };
    if response.status().as_u16() == 403 || response.status().as_u16() == 423 {
        return Err("MEDIA_HLS_PROTECTED_UNAVAILABLE".into());
    }
    if !response.status().is_success() {
        return Err("MEDIA_HLS_SOURCE_UNAVAILABLE".into());
    }
    // reqwest reports the inert HEAD body as length zero. The advertised
    // representation length is the HTTP header, just as external players use.
    let size = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|size| *size >= 16)
        .ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    let mut offset = 0u64;
    let mut parsed = None;
    let mut content_end = 0;
    for _ in 0..128 {
        if offset + 8 > size {
            break;
        }
        let header = range(&http, account, url, offset, (size - offset).min(16), size).await?;
        let mut length = u32::from_be_bytes(header[..4].try_into().unwrap()) as u64;
        if length == 1 {
            if header.len() < 16 {
                return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
            }
            length = u64::from_be_bytes(header[8..16].try_into().unwrap());
        } else if length == 0 {
            length = size - offset;
        }
        if length < 8 || length > size - offset {
            return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
        }
        if &header[4..8] == b"moov" {
            if length > 16 * 1024 * 1024 {
                return Err("MEDIA_HLS_INDEX_TOO_LARGE".into());
            }
            let bytes = range(&http, account, url, offset, length, size).await?;
            parsed = Some(
                tokio::task::spawn_blocking(move || parse(&bytes))
                    .await
                    .map_err(|_| "MEDIA_HLS_INDEX_UNAVAILABLE")??,
            );
            content_end = content_end.max(offset + length);
        } else if &header[4..8] == b"mdat" {
            content_end = content_end.max(offset + length);
        }
        offset += length;
    }
    let mut parsed = parsed.ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    if offset != size {
        return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
    }
    if content_end == 0 {
        return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
    }
    parsed.content_end = content_end;
    parsed.total_size = size;
    Ok(parsed)
}

fn parse(bytes: &[u8]) -> Result<SourceIndex, String> {
    let context = mp4parse::read_mp4(&mut std::io::Cursor::new(bytes))
        .map_err(|error| format!("MEDIA_HLS_INDEX_UNAVAILABLE: {error:?}"))?;
    let movie_scale = context
        .timescale
        .as_ref()
        .map(|scale| scale.0 as f64)
        .filter(|scale| *scale > 0.0)
        .ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    // Subtitles/data and additional video tracks need a separate rendition
    // path; refusing them preserves the original instead of silently dropping.
    if context
        .tracks
        .iter()
        .filter(|track| track.track_type == TrackType::Video)
        .count()
        != 1
        || context
            .tracks
            .iter()
            .any(|track| !matches!(track.track_type, TrackType::Video | TrackType::Audio))
    {
        return Err("MEDIA_HLS_TRACKS_UNSUPPORTED".into());
    }
    let video = context
        .tracks
        .iter()
        .find(|track| track.track_type == TrackType::Video)
        .ok_or("MEDIA_HLS_CODEC_UNSUPPORTED")?;
    let descriptions = video.stsd.as_ref().ok_or("MEDIA_HLS_CODEC_UNSUPPORTED")?;
    if descriptions.descriptions.iter().any(|description| {
        !matches!(description,
        SampleEntry::Video(entry) if entry.codec_type == CodecType::H264)
    }) {
        return Err("MEDIA_HLS_CODEC_UNSUPPORTED".into());
    }
    for audio in context
        .tracks
        .iter()
        .filter(|track| track.track_type == TrackType::Audio)
    {
        if audio.stsd.as_ref().is_none_or(|descriptions| {
            descriptions.descriptions.iter().any(|description| {
                !matches!(description, SampleEntry::Audio(entry)
                if matches!(entry.codec_type, CodecType::AAC | CodecType::MP3))
            })
        }) {
            return Err("MEDIA_HLS_CODEC_UNSUPPORTED".into());
        }
    }
    let scale = video
        .timescale
        .as_ref()
        .map(|scale| scale.0 as f64)
        .filter(|scale| *scale > 0.0)
        .ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    let duration = video
        .tkhd
        .as_ref()
        .map(|header| header.duration as f64 / movie_scale)
        .filter(|duration| duration.is_finite() && *duration > 0.0 && *duration <= 86400.0)
        .ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    let edit = video
        .media_time
        .as_ref()
        .map_or(0.0, |time| time.0 as f64 / scale);
    let empty = video
        .empty_duration
        .as_ref()
        .map_or(0.0, |time| time.0 as f64 / movie_scale);
    if empty > 0.1 {
        return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
    }
    let timing = video.stts.as_ref().ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    let sync = video.stss.as_ref().ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
    if sync.samples.is_empty() || sync.samples.len() > 100_000 {
        return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
    }
    let mut sync_index = 0usize;
    let mut sample_index = 1u64;
    let mut ticks = 0u64;
    let mut keys = Vec::new();
    let mut composition_index = 0usize;
    let mut composition_start = 1u64;
    for entry in timing.samples.iter() {
        let end = sample_index + entry.sample_count as u64;
        while let Some(sample) = sync.samples.get(sync_index) {
            let sample = *sample as u64;
            if sample >= end {
                break;
            }
            if sample < sample_index {
                return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
            }
            let decode = ticks + (sample - sample_index) * entry.sample_delta as u64;
            let mut composition = 0.0;
            if let Some(offsets) = &video.ctts {
                while let Some(offset) = offsets.samples.get(composition_index) {
                    if sample < composition_start + offset.sample_count as u64 {
                        composition = match offset.time_offset {
                            TimeOffsetVersion::Version0(value) => value as f64,
                            TimeOffsetVersion::Version1(value) => value as f64,
                        };
                        break;
                    }
                    composition_start += offset.sample_count as u64;
                    composition_index += 1;
                }
            }
            let time = ((decode as f64 + composition) / scale - edit + empty).max(0.0);
            if time < duration {
                keys.push(time);
            }
            sync_index += 1;
        }
        ticks = ticks
            .checked_add(entry.sample_count as u64 * entry.sample_delta as u64)
            .ok_or("MEDIA_HLS_INDEX_UNAVAILABLE")?;
        sample_index = end;
    }
    if keys.first().is_none_or(|first| *first > 0.1) || sync_index != sync.samples.len() {
        return Err("MEDIA_HLS_INDEX_UNAVAILABLE".into());
    }
    let mut boundaries = vec![0.0];
    for time in keys {
        if time >= boundaries[boundaries.len() - 1] + 4.0 - 0.001 && duration - time > 0.05 {
            boundaries.push(time);
        }
    }
    boundaries.push(duration);
    if boundaries
        .windows(2)
        .any(|pair| pair[1] - pair[0] > 20.0 || pair[1] <= pair[0])
    {
        return Err("MEDIA_HLS_GOP_UNSUPPORTED".into());
    }
    Ok(SourceIndex {
        duration,
        boundaries,
        content_end: 0,
        total_size: 0,
    })
}
