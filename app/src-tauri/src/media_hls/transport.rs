//! Cut complete encoded PES access units at the indexed presentation boundary.
//! FFmpeg stream-copy stops by DTS; B-frame reorder can otherwise duplicate the
//! next GOP in the preceding HLS fragment. Encoded audio/video bytes stay intact.
use std::collections::HashMap;

pub(super) fn trim(bytes: Vec<u8>, start: f64, end: f64) -> Result<Vec<u8>, String> {
    if !bytes.len().is_multiple_of(188) {
        return Err("MEDIA_HLS_TRANSPORT_INVALID".into());
    }
    let mut keep: HashMap<u16, bool> = HashMap::new();
    let mut continuity: HashMap<u16, u8> = HashMap::new();
    let mut output = Vec::with_capacity(bytes.len());
    let mut video = false;
    for packet in bytes.chunks_exact(188) {
        if packet[0] != 0x47 || packet[1] & 0x80 != 0 {
            return Err("MEDIA_HLS_TRANSPORT_INVALID".into());
        }
        let pid = ((packet[1] & 0x1f) as u16) << 8 | packet[2] as u16;
        let payload = packet[3] & 0x10 != 0;
        let mut offset = 4usize;
        if packet[3] & 0x20 != 0 {
            offset += packet[4] as usize + 1;
        }
        if offset > 188 {
            return Err("MEDIA_HLS_TRANSPORT_INVALID".into());
        }
        if payload
            && packet[1] & 0x40 != 0
            && offset + 14 <= 188
            && packet[offset..offset + 3] == [0, 0, 1]
        {
            let stream = packet[offset + 3];
            if (0xc0..=0xef).contains(&stream) {
                if packet[offset + 7] & 0x80 == 0 {
                    return Err("MEDIA_HLS_TRANSPORT_INVALID".into());
                }
                let pts = &packet[offset + 9..offset + 14];
                let ticks = ((pts[0] as u64 & 14) << 29)
                    | ((pts[1] as u64) << 22)
                    | ((pts[2] as u64 & 254) << 14)
                    | ((pts[3] as u64) << 7)
                    | ((pts[4] as u64) >> 1);
                // A negative priming timestamp wraps in the unsigned 33-bit
                // clock. Positive source times can legitimately exceed 2^32.
                let ticks = if ticks > (1u64 << 33) - 90_000 {
                    ticks as i64 - (1i64 << 33)
                } else {
                    ticks as i64
                };
                let seconds = ticks as f64 / 90_000.0;
                // AAC priming at the start of a source remains available.
                // Seeking excludes preceding access units instead of replaying.
                let from = if start == 0.0 && stream < 0xe0 {
                    -0.05
                } else {
                    start - 0.00002
                };
                let selected = seconds >= from && seconds < end - 0.000005;
                keep.insert(pid, selected);
                if selected && stream >= 0xe0 {
                    video = true;
                }
            }
        }
        if !keep.get(&pid).copied().unwrap_or(true) {
            continue;
        }
        let mut packet = packet.to_vec();
        if payload {
            let counter = continuity.entry(pid).or_insert(packet[3] & 15);
            packet[3] = (packet[3] & 0xf0) | *counter;
            *counter = (*counter + 1) & 15;
        }
        output.extend_from_slice(&packet);
    }
    if !video {
        return Err("MEDIA_HLS_TRANSPORT_INVALID".into());
    }
    Ok(output)
}
