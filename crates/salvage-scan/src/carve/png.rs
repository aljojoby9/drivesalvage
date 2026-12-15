use super::reader::Reader;
use super::Found;

const MAX_CHUNKS: u32 = 1_000_000;

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    if r.u32be(off + 8)? != 13 || r.bytes(off + 12, 4)? != b"IHDR" {
        return None;
    }
    let ihdr = r.bytes(off + 12, 17)?;
    let width = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
    let height = u32::from_be_bytes([ihdr[8], ihdr[9], ihdr[10], ihdr[11]]);
    let (depth, color, compression, filter, interlace) =
        (ihdr[12], ihdr[13], ihdr[14], ihdr[15], ihdr[16]);
    let crc = crc32fast::hash(ihdr);
    if r.u32be(off + 29)? != crc {
        return None;
    }
    let depth_ok = matches!(
        (color, depth),
        (0, 1 | 2 | 4 | 8 | 16) | (2 | 4 | 6, 8 | 16) | (3, 1 | 2 | 4 | 8)
    );
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return None;
    }
    if !depth_ok || compression != 0 || filter != 0 || interlace > 1 {
        return None;
    }

    let mut pos = off + 8;
    let mut idat = false;
    for _ in 0..MAX_CHUNKS {
        if pos + 12 > end {
            return None;
        }
        let len = r.u32be(pos)? as u64;
        let ty: [u8; 4] = r.bytes(pos + 4, 4)?.try_into().ok()?;
        if len > i32::MAX as u64
            || !ty.iter().all(u8::is_ascii_alphabetic)
            || !ty[2].is_ascii_uppercase()
        {
            return None;
        }
        let next = pos + 12 + len;
        if next > end {
            return None;
        }
        match &ty {
            b"IDAT" => idat = true,
            b"IEND" => {
                let ok = len == 0 && idat && r.u32be(pos + 8)? == 0xAE42_6082;
                return ok.then_some(Found {
                    len: next - off,
                    exact: true,
                    ext: "png",
                });
            }
            _ => {}
        }
        pos = next;
    }
    None
}
