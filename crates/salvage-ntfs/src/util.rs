use salvage_io::BlockSource;
use std::io::ErrorKind;

pub(crate) fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    let s = b.get(o..o.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

pub(crate) fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub(crate) fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    let s = b.get(o..o.checked_add(8)?)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

/// Windows FILETIME (100 ns ticks since 1601) to unix seconds. Zero means "not set".
pub(crate) fn filetime_to_unix(t: u64) -> Option<i64> {
    if t == 0 {
        return None;
    }
    Some((t / 10_000_000) as i64 - 11_644_473_600)
}

pub(crate) fn utf16le_lossy(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Fills `buf` from `src`; anything unreadable or past the end becomes zeros.
pub(crate) fn read_zero_fill(src: &dyn BlockSource, offset: u64, buf: &mut [u8]) {
    let mut done = 0usize;
    while done < buf.len() {
        match src.read_at(offset.saturating_add(done as u64), &mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => {
                log::warn!(
                    "read error at byte {}: {e}",
                    offset.saturating_add(done as u64)
                );
                break;
            }
        }
    }
    buf[done..].fill(0);
}
