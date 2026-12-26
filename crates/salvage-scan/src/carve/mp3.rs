use super::reader::Reader;
use super::Found;

const MIN_FRAMES: u32 = 4;
const MAX_TAG: u64 = 64 << 20;
const SECTOR: u64 = 512;
/// Bytes before the end that must not all be zero for the zeros after it to mean anything.
const PROOF: usize = 16;

#[derive(PartialEq, Eq, Clone, Copy)]
struct Frame {
    version: u8,
    layer: u8,
    sample_rate: u32,
    len: u64,
}

fn parse_frame(h: &[u8]) -> Option<Frame> {
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 3; // 0 = 2.5, 2 = 2, 3 = 1
    let layer = (h[1] >> 1) & 3; // 1 = III, 2 = II, 3 = I
    let bitrate_idx = (h[2] >> 4) as usize;
    let rate_idx = ((h[2] >> 2) & 3) as usize;
    let pad = ((h[2] >> 1) & 1) as u64;
    if version == 1 || layer == 0 || bitrate_idx == 0 || bitrate_idx == 15 || rate_idx == 3 {
        return None;
    }
    const V1_L1: [u32; 14] = [
        32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ];
    const V1_L2: [u32; 14] = [
        32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ];
    const V1_L3: [u32; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2_L1: [u32; 14] = [
        32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ];
    const V2_L23: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let table = match (version, layer) {
        (3, 3) => &V1_L1,
        (3, 2) => &V1_L2,
        (3, 1) => &V1_L3,
        (_, 3) => &V2_L1,
        _ => &V2_L23,
    };
    let rates: [u32; 3] = match version {
        3 => [44100, 48000, 32000],
        2 => [22050, 24000, 16000],
        _ => [11025, 12000, 8000],
    };
    let bitrate = table[bitrate_idx - 1] as u64 * 1000;
    let sample_rate = rates[rate_idx];
    let len = match (layer, version) {
        (3, _) => (12 * bitrate / sample_rate as u64 + pad) * 4,
        (1, 3) | (2, _) => 144 * bitrate / sample_rate as u64 + pad,
        _ => 72 * bitrate / sample_rate as u64 + pad,
    };
    Some(Frame {
        version,
        layer,
        sample_rate,
        len,
    })
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let h = r.bytes(off, 10)?;
    if h[4] == 0xFF || h[5] & 0x0F != 0 || h[6..10].iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    let footer = if h[3] == 4 && h[5] & 0x10 != 0 { 10 } else { 0 };
    let tag = ((h[6] as u64) << 21) | ((h[7] as u64) << 14) | ((h[8] as u64) << 7) | h[9] as u64;
    if tag > MAX_TAG {
        return None;
    }
    let mut pos = off + 10 + tag + footer;

    let mut first: Option<Frame> = None;
    let mut frames = 0u32;
    while pos + 4 <= end {
        let Some(frame) = r.bytes(pos, 4).and_then(parse_frame) else {
            break;
        };
        if first.is_some_and(|f| {
            f.version != frame.version
                || f.layer != frame.layer
                || f.sample_rate != frame.sample_rate
        }) || pos + frame.len > end
        {
            break;
        }
        first.get_or_insert(frame);
        pos += frame.len;
        frames += 1;
    }
    if frames < MIN_FRAMES {
        return None;
    }
    let exact = if pos + 128 <= end && r.bytes(pos, 3).is_some_and(|t| t == b"TAG") {
        pos += 128;
        true
    } else {
        ends_in_slack(r, pos)
    };
    Some(Found {
        len: pos - off,
        exact,
        ext: "mp3",
    })
}

/// True when the music stops exactly where a file ended. MP3 has no end marker, but systems
/// fill the last sector of a file with zeros. If the song went on elsewhere on the drive,
/// another file's data would be here instead.
fn ends_in_slack(r: &mut Reader, pos: u64) -> bool {
    let used = (pos % SECTOR) as usize;
    used >= PROOF
        && r.bytes(pos - used as u64, SECTOR as usize)
            .is_some_and(|s| {
                s[used - PROOF..used].iter().any(|&b| b != 0) && s[used..].iter().all(|&b| b == 0)
            })
}
