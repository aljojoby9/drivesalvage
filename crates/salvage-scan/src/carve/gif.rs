use super::reader::Reader;
use super::Found;

const MAX_BLOCKS: u32 = 1_000_000;

fn table_len(packed: u8) -> u64 {
    if packed & 0x80 != 0 {
        3 << ((packed & 7) + 1)
    } else {
        0
    }
}

/// Skips length-prefixed sub-blocks up to and including the zero terminator.
fn skip_sub_blocks(r: &mut Reader, mut pos: u64, end: u64) -> Option<u64> {
    loop {
        let n = r.u8(pos)? as u64;
        pos += 1 + n;
        if pos > end {
            return None;
        }
        if n == 0 {
            return Some(pos);
        }
    }
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let screen = r.bytes(off + 6, 7)?;
    let (width, height, packed) = (
        u16::from_le_bytes([screen[0], screen[1]]),
        u16::from_le_bytes([screen[2], screen[3]]),
        screen[4],
    );
    if width == 0 || height == 0 {
        return None;
    }
    let mut pos = off + 13 + table_len(packed);
    let mut images = 0u32;
    for _ in 0..MAX_BLOCKS {
        if pos >= end {
            return None;
        }
        match r.u8(pos)? {
            0x3B => {
                return (images > 0).then_some(Found {
                    len: pos + 1 - off,
                    exact: true,
                    ext: "gif",
                });
            }
            0x21 => {
                let label = r.u8(pos + 1)?;
                if !matches!(label, 0x01 | 0xF9 | 0xFE | 0xFF) {
                    return None;
                }
                pos = skip_sub_blocks(r, pos + 2, end)?;
            }
            0x2C => {
                let d = r.bytes(pos + 1, 9)?;
                let (w, h, local) = (
                    u16::from_le_bytes([d[4], d[5]]),
                    u16::from_le_bytes([d[6], d[7]]),
                    d[8],
                );
                if w == 0 || h == 0 {
                    return None;
                }
                pos += 10 + table_len(local);
                if !(1..=11).contains(&r.u8(pos)?) {
                    return None;
                }
                pos = skip_sub_blocks(r, pos + 1, end)?;
                images += 1;
            }
            _ => return None,
        }
    }
    None
}
