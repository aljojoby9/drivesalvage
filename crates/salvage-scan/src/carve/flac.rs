//! FLAC audio. Frames carry no length, so each one is found by its checksummed header
//! and the end of the last by its CRC-16.

use super::reader::Reader;
use super::Found;

const MAX_METADATA_BLOCKS: u32 = 1024;
/// Largest frame searched when the stream does not state its own maximum.
const FRAME_CAP: u64 = 1 << 20;

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, &b| {
        (0..8).fold(
            crc ^ b,
            |c, _| if c & 0x80 != 0 { c << 1 ^ 0x07 } else { c << 1 },
        )
    })
}

/// CRC-16 of every byte value, so that a frame takes one step per byte instead of eight.
const CRC16: [u16; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                crc << 1 ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc16_step(crc: u16, b: u8) -> u16 {
    crc << 8 ^ CRC16[usize::from((crc >> 8) as u8 ^ b)]
}

/// Checks a frame header and returns its frame (or first-sample) number.
fn frame_number(h: &[u8]) -> Option<u64> {
    if h[0] != 0xFF || h[1] & 0xFE != 0xF8 || h[2] >> 4 == 0 || h[2] & 0xF == 0xF || h[3] & 1 != 0 {
        return None;
    }
    // UTF-8 style variable-length number.
    let extra = match h[4].leading_ones() {
        0 => 0,
        n @ 2..=7 => n as usize - 1,
        _ => return None,
    };
    let mut number = if extra == 0 {
        u64::from(h[4])
    } else {
        u64::from(h[4]) & (0x7F >> (extra + 1))
    };
    for &b in &h[5..5 + extra] {
        if b & 0xC0 != 0x80 {
            return None;
        }
        number = number << 6 | u64::from(b & 0x3F);
    }
    let mut end = 5 + extra;
    end += match h[2] >> 4 {
        6 => 1,
        7 => 2,
        _ => 0,
    };
    end += match h[2] & 0xF {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    (crc8(&h[..end]) == h[end]).then_some(number)
}

const HEADER_MAX: usize = 16;

fn header_at(r: &mut Reader, pos: u64, end: u64) -> Option<u64> {
    let n = (end - pos).min(HEADER_MAX as u64) as usize;
    let mut h = [0u8; HEADER_MAX];
    h[..n].copy_from_slice(r.bytes(pos, n)?);
    frame_number(&h)
}

/// Start of the next frame after the one at `pos`: a valid header with a higher number.
fn next_frame(r: &mut Reader, pos: u64, number: u64, end: u64) -> Option<u64> {
    let mut at = pos + 2;
    while at < end {
        let tail = r.tail(at)?;
        let n = tail.len().min((end - at) as usize);
        match memchr::memchr(0xFF, &tail[..n]) {
            None => at += n as u64,
            Some(k) => {
                at += k as u64;
                if header_at(r, at, end).is_some_and(|x| x > number) {
                    return Some(at);
                }
                at += 1;
            }
        }
    }
    None
}

/// End of the frame at `pos`: where the running CRC-16 (which covers its own stored
/// value) returns to zero.
fn frame_end(r: &mut Reader, pos: u64, min: u64, end: u64) -> Option<u64> {
    let mut crc = 0u16;
    let mut at = pos;
    while at < end {
        let tail = r.tail(at)?;
        let n = tail.len().min((end - at) as usize);
        for (i, &b) in tail[..n].iter().enumerate() {
            crc = crc16_step(crc, b);
            let here = at + i as u64 + 1;
            if crc == 0 && here - pos >= min {
                return Some(here);
            }
        }
        at += n as u64;
    }
    None
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let mut pos = off + 4;
    let (mut min_frame, mut max_frame) = (0u64, 0u64);
    for i in 0..MAX_METADATA_BLOCKS {
        let head = r.u32be(pos)?;
        let (kind, size) = (head >> 24 & 0x7F, u64::from(head & 0xFF_FFFF));
        if (i == 0) != (kind == 0) || kind == 127 || (i == 0 && size != 34) {
            return None;
        }
        if i == 0 {
            min_frame = u64::from(r.u32be(pos + 8)? >> 8);
            max_frame = u64::from(r.u32be(pos + 11)? >> 8);
        }
        pos += 4 + size;
        if pos > end {
            return None;
        }
        if head >> 31 == 1 {
            break;
        }
    }
    let span = if max_frame == 0 {
        FRAME_CAP
    } else {
        max_frame + HEADER_MAX as u64
    };
    let mut number = header_at(r, pos, end)?;
    while let Some(next) = next_frame(r, pos, number, end.min(pos + span)) {
        number = header_at(r, next, end)?;
        pos = next;
    }
    let min = min_frame.max(8);
    let tail_end = frame_end(r, pos, min, end.min(pos + span));
    Some(Found {
        len: tail_end.unwrap_or(pos) - off,
        exact: tail_end.is_some(),
        ext: "flac",
    })
}

#[cfg(test)]
mod tests {
    use super::crc16_step;

    #[test]
    fn crc16_matches_its_published_check_value() {
        let crc = b"123456789".iter().fold(0, |crc, &b| crc16_step(crc, b));
        assert_eq!(crc, 0xFEE8);
    }
}
