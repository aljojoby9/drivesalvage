use super::reader::Reader;
use super::Found;

const MAX_DIMENSION: i64 = 100_000;

pub(super) fn validate(r: &mut Reader, off: u64, _limit: u64) -> Option<Found> {
    let size = r.u32le(off + 2)? as u64;
    let data_off = r.u32le(off + 10)? as u64;
    let dib = r.u32le(off + 14)? as u64;
    if !matches!(dib, 12 | 40 | 52 | 56 | 108 | 124) {
        return None;
    }
    if data_off < 14 + dib || data_off > size {
        return None;
    }
    let (width, height, planes, bpp, compression) = if dib == 12 {
        (
            r.u16le(off + 18)? as i64,
            r.u16le(off + 20)? as i64,
            r.u16le(off + 22)?,
            r.u16le(off + 24)?,
            0,
        )
    } else {
        (
            r.u32le(off + 18)? as i32 as i64,
            r.u32le(off + 22)? as i32 as i64,
            r.u16le(off + 26)?,
            r.u16le(off + 28)?,
            r.u32le(off + 30)?,
        )
    };
    let height = height.abs();
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return None;
    }
    if planes != 1 || !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    if !matches!(compression, 0..=6 | 11..=13) {
        return None;
    }
    if matches!(compression, 0 | 3) {
        let row = (width as u64 * bpp as u64).div_ceil(32) * 4;
        if size < data_off + row * height as u64 {
            return None;
        }
    }
    Some(Found {
        len: size,
        exact: true,
        ext: "bmp",
    })
}
