//! Photoshop documents: a fixed header, three sized sections and the merged image, whose
//! size follows from the header, so the file length is exact.

use super::reader::Reader;
use super::Found;

const RAW: u16 = 0;
const RLE: u16 = 1;

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    // PSB ("large document") widens some of the size fields.
    let large = match r.u16be(off + 4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    if r.bytes(off + 6, 6)?.iter().any(|&b| b != 0) {
        return None;
    }
    let channels = u64::from(r.u16be(off + 12)?);
    let height = u64::from(r.u32be(off + 14)?);
    let width = u64::from(r.u32be(off + 18)?);
    let depth = u64::from(r.u16be(off + 22)?);
    if !(1..=56).contains(&channels)
        || !(1..=300_000).contains(&height)
        || !(1..=300_000).contains(&width)
        || !matches!(depth, 1 | 8 | 16 | 32)
    {
        return None;
    }

    let mut pos = off + 26;
    for section in 0..3 {
        let (size, field) = if section == 2 && large {
            (r.u64be(pos)?, 8)
        } else {
            (u64::from(r.u32be(pos)?), 4)
        };
        pos = pos.checked_add(field)?.checked_add(size)?;
        if pos > off + limit {
            return None;
        }
    }
    let rows = channels * height;
    let end = match r.u16be(pos)? {
        RAW => pos + 2 + rows * (width * depth).div_ceil(8),
        RLE => {
            let field = if large { 4 } else { 2 };
            let mut data = 0u64;
            for row in 0..rows {
                let at = pos + 2 + row * field;
                data += if large {
                    u64::from(r.u32be(at)?)
                } else {
                    u64::from(r.u16be(at)?)
                };
            }
            pos + 2 + rows * field + data
        }
        _ => return None,
    };
    Some(Found {
        len: end - off,
        exact: true,
        ext: if large { "psb" } else { "psd" },
    })
}

#[cfg(test)]
mod tests {
    use super::super::test_util::carve_one;

    fn psd(compression: u16, image: &[u8]) -> Vec<u8> {
        let mut f = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
        f.extend_from_slice(&4u32.to_be_bytes()); // height
        f.extend_from_slice(&10u32.to_be_bytes()); // width
        f.extend_from_slice(&[0, 8, 0, 3]);
        for size in [0u32, 20, 40] {
            f.extend_from_slice(&size.to_be_bytes());
            f.resize(f.len() + size as usize, 0x11);
        }
        f.extend_from_slice(&compression.to_be_bytes());
        f.extend_from_slice(image);
        f
    }

    #[test]
    fn raw_and_packed_images_have_exact_lengths() {
        let raw = psd(0, &[7; 3 * 4 * 10]);
        let mut rows = Vec::new();
        for n in 1..=12u16 {
            rows.extend_from_slice(&n.to_be_bytes());
        }
        rows.resize(rows.len() + (1..=12).sum::<usize>(), 9);
        for file in [raw, psd(1, &rows)] {
            let want = file.len() as u64;
            assert_eq!(carve_one(&file), Some(("psd".into(), want, true)));
        }
    }
}
