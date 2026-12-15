use super::reader::Reader;
use super::Found;

pub(super) fn validate(r: &mut Reader, off: u64, _limit: u64) -> Option<Found> {
    let h = r.bytes(off, 100)?;
    let raw_page = u16::from_be_bytes([h[16], h[17]]) as u64;
    let page_size = if raw_page == 1 { 65536 } else { raw_page };
    if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
        return None;
    }
    let be32 = |o: usize| u32::from_be_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
    if !matches!(h[18], 1 | 2) || !matches!(h[19], 1 | 2) {
        return None;
    }
    if h[21] != 64 || h[22] != 32 || h[23] != 32 || !(1..=3).contains(&be32(56)) {
        return None;
    }
    // The page count is only trustworthy when the change counter matches
    // version-valid-for; older writers left it stale.
    let pages = be32(28) as u64;
    if pages == 0 || be32(24) != be32(92) {
        return None;
    }
    Some(Found {
        len: page_size * pages,
        exact: true,
        ext: "sqlite",
    })
}
