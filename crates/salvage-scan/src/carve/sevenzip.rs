use super::reader::Reader;
use super::Found;

const HEADER_CRC_LIMIT: u64 = 16 << 20;

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let start = r.bytes(off, 32)?;
    if start[6] != 0 || start[7] > 4 {
        return None;
    }
    let stored = u32::from_le_bytes([start[8], start[9], start[10], start[11]]);
    if crc32fast::hash(&start[12..32]) != stored {
        return None;
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&start[12..20]);
    let next_off = u64::from_le_bytes(a);
    a.copy_from_slice(&start[20..28]);
    let next_size = u64::from_le_bytes(a);
    let next_crc = u32::from_le_bytes([start[28], start[29], start[30], start[31]]);

    let total = 32u64.checked_add(next_off)?.checked_add(next_size)?;
    let mut exact = true;
    if total <= limit && next_size > 0 && next_size <= HEADER_CRC_LIMIT {
        // The header database may sit beyond the buffer; hash it in pieces.
        let mut hasher = crc32fast::Hasher::new();
        let mut at = off + 32 + next_off;
        let mut left = next_size;
        while left > 0 {
            let n = left.min(64 << 10) as usize;
            hasher.update(r.bytes(at, n)?);
            at += n as u64;
            left -= n as u64;
        }
        exact = hasher.finalize() == next_crc;
    }
    Some(Found {
        len: total,
        exact,
        ext: "7z",
    })
}
