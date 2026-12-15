use super::reader::Reader;
use super::Found;

/// Real JPEGs larger than this are rare; the cap keeps a bogus header followed by
/// endless entropy-like data from being scanned for gigabytes.
const MAX_SCAN: u64 = 512 << 20;
/// Entropy-coded data never contains this many consecutive zero bytes.
const MAX_ZERO_RUN: u64 = 64 << 10;

fn is_sof(m: u8) -> bool {
    matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC)
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit.min(MAX_SCAN);
    let mut pos = off + 2;
    let mut sof = false;
    let mut sos = false;
    for _ in 0..200_000 {
        if pos + 2 > end || r.u8(pos)? != 0xFF {
            return None;
        }
        let mut p = pos + 1;
        let mut m = r.u8(p)?;
        let mut fill = 0;
        while m == 0xFF {
            fill += 1;
            if fill > 64 {
                return None;
            }
            p += 1;
            m = r.u8(p)?;
        }
        match m {
            0xD9 => {
                return (sof && sos).then_some(Found {
                    len: p + 1 - off,
                    exact: true,
                    ext: "jpg",
                });
            }
            0x01 | 0xD0..=0xD7 => pos = p + 1,
            0xC0..=0xCF | 0xDB | 0xDC | 0xDD | 0xDE | 0xDF | 0xDA | 0xE0..=0xEF | 0xFE => {
                let seg = r.u16be(p + 1)? as u64;
                if seg < 2 || p + 1 + seg > end {
                    return None;
                }
                if is_sof(m) {
                    let nc = r.u8(p + 8)? as u64;
                    let width = r.u16be(p + 6)?;
                    if seg != 8 + 3 * nc || !(1..=4).contains(&nc) || width == 0 {
                        return None;
                    }
                    sof = true;
                } else if m == 0xDA {
                    let ns = r.u8(p + 3)? as u64;
                    if !sof || !(1..=4).contains(&ns) || seg != 6 + 2 * ns {
                        return None;
                    }
                    sos = true;
                    pos = scan_entropy(r, p + 1 + seg, end)?;
                    continue;
                }
                pos = p + 1 + seg;
            }
            _ => return None,
        }
    }
    None
}

/// Returns the offset of the first real marker after entropy-coded data.
fn scan_entropy(r: &mut Reader, mut pos: u64, end: u64) -> Option<u64> {
    let mut zero_run = 0u64;
    while pos < end {
        let tail = r.tail(pos)?;
        let tail = &tail[..tail.len().min((end - pos).min(usize::MAX as u64) as usize)];
        let ff = tail.iter().position(|&b| b == 0xFF);
        let plain = &tail[..ff.unwrap_or(tail.len())];
        if plain.iter().all(|&b| b == 0) {
            zero_run += plain.len() as u64;
            if zero_run > MAX_ZERO_RUN {
                return None;
            }
        } else {
            zero_run = 0;
        }
        let Some(k) = ff else {
            pos += tail.len() as u64;
            continue;
        };
        let at = pos + k as u64;
        match r.u8(at + 1)? {
            0x00 | 0xD0..=0xD7 => pos = at + 2,
            0xFF => {
                // Fill bytes before a marker; a long run is not JPEG.
                let mut p = at + 1;
                while r.u8(p)? == 0xFF {
                    p += 1;
                    if p - at > 64 {
                        return None;
                    }
                }
                return Some(p - 1);
            }
            _ => return Some(at),
        }
    }
    None
}
