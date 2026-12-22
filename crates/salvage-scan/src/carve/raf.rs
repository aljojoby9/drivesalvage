//! Fujifilm RAW: the header lists where each part of the file is.

use super::reader::Reader;
use super::Found;

/// Offset/length pairs (big-endian) of the preview, the metadata and the sensor data.
const PARTS: [u64; 3] = [84, 92, 100];
const HEADER: u64 = 108;

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let mut end = 0u64;
    for at in PARTS {
        let start = u64::from(r.u32be(off + at)?);
        let len = u64::from(r.u32be(off + at + 4)?);
        if len == 0 {
            continue;
        }
        if start < HEADER || start + len > limit {
            return None;
        }
        end = end.max(start + len);
    }
    let preview = off + u64::from(r.u32be(off + PARTS[0])?);
    if end == 0 || r.bytes(preview, 2)? != [0xFF, 0xD8] {
        return None;
    }
    Some(Found {
        len: end,
        exact: true,
        ext: "raf",
    })
}

#[cfg(test)]
mod tests {
    use super::super::test_util::carve_one;

    #[test]
    fn length_is_the_end_of_the_last_part() {
        let mut f = b"FUJIFILMCCD-RAW 0201".to_vec();
        f.resize(200, 0);
        for (at, v) in [
            (84, 200u32),
            (88, 50),
            (92, 250),
            (96, 30),
            (100, 280),
            (104, 5000),
        ] {
            f[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        f.extend_from_slice(&[0xFF, 0xD8]);
        f.resize(5280, 0x33);
        assert_eq!(carve_one(&f), Some(("raf".into(), 5280, true)));
    }
}
