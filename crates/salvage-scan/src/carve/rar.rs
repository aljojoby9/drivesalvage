use super::reader::Reader;
use super::Found;

const MAX_BLOCKS: u32 = 1_000_000;

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let sig = r.bytes(off, 8)?;
    if sig[6] == 0 {
        v4(r, off, limit)
    } else if sig[6] == 1 && sig[7] == 0 {
        v5(r, off, limit)
    } else {
        None
    }
}

fn v4(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let mut pos = off + 7;
    let mut blocks = 0u32;
    for _ in 0..MAX_BLOCKS {
        let Some(h) = r.bytes(pos, 7) else { break };
        let crc = u16::from_le_bytes([h[0], h[1]]);
        let kind = h[2];
        let flags = u16::from_le_bytes([h[3], h[4]]);
        let size = u16::from_le_bytes([h[5], h[6]]) as u64;
        if !(0x72..=0x7B).contains(&kind) || size < 7 || (blocks == 0 && kind != 0x73) {
            break;
        }
        let Some(body) = r.bytes(pos + 2, size as usize - 2) else {
            break;
        };
        if crc32fast::hash(body) as u16 != crc {
            break;
        }
        let add = if flags & 0x8000 != 0 {
            r.u32le(pos + 7).unwrap_or(0) as u64
        } else {
            0
        };
        pos += size + add;
        blocks += 1;
        if pos > end {
            return (blocks >= 2).then_some(Found {
                len: end - off,
                exact: false,
                ext: "rar",
            });
        }
        if kind == 0x7B {
            return Some(Found {
                len: pos - off,
                exact: true,
                ext: "rar",
            });
        }
    }
    (blocks >= 2).then_some(Found {
        len: pos - off,
        exact: false,
        ext: "rar",
    })
}

/// RAR5 variable-length integer: 7 bits per byte, high bit means "more".
fn vint(r: &mut Reader, pos: u64) -> Option<(u64, u64)> {
    let mut value = 0u64;
    for i in 0..10u64 {
        let b = r.u8(pos + i)?;
        value |= ((b & 0x7F) as u64) << (7 * i);
        if b & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn v5(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let mut pos = off + 8;
    let mut blocks = 0u32;
    for _ in 0..MAX_BLOCKS {
        let Some(stored) = r.u32le(pos) else { break };
        let Some((header_size, vlen)) = vint(r, pos + 4) else {
            break;
        };
        if header_size == 0 || header_size > 64 << 10 {
            break;
        }
        let Some(covered) = r.bytes(pos + 4, (vlen + header_size) as usize) else {
            break;
        };
        if crc32fast::hash(covered) != stored {
            break;
        }
        let body = pos + 4 + vlen;
        let Some((kind, k)) = vint(r, body) else {
            break;
        };
        let Some((flags, f)) = vint(r, body + k) else {
            break;
        };
        if blocks == 0 && kind != 1 && kind != 4 {
            break;
        }
        let mut cursor = body + k + f;
        if flags & 1 != 0 {
            let Some((_, n)) = vint(r, cursor) else { break };
            cursor += n;
        }
        let data = if flags & 2 != 0 {
            vint(r, cursor).map_or(0, |(d, _)| d)
        } else {
            0
        };
        pos = body + header_size + data;
        blocks += 1;
        if pos > end {
            return (blocks >= 2).then_some(Found {
                len: end - off,
                exact: false,
                ext: "rar",
            });
        }
        if kind == 5 {
            return Some(Found {
                len: pos - off,
                exact: true,
                ext: "rar",
            });
        }
    }
    (blocks >= 2).then_some(Found {
        len: pos - off,
        exact: false,
        ext: "rar",
    })
}
