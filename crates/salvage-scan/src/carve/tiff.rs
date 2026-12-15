use super::reader::Reader;
use super::Found;

const MAX_IFDS: usize = 64;
const MAX_ENTRIES: u64 = 4096;
const MAX_ARRAY: u64 = 65_536;

fn type_size(t: u16) -> Option<u64> {
    match t {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 | 13 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

struct Endian(bool);

impl Endian {
    fn u16(&self, r: &mut Reader, o: u64) -> Option<u64> {
        if self.0 { r.u16be(o) } else { r.u16le(o) }.map(u64::from)
    }

    fn u32(&self, r: &mut Reader, o: u64) -> Option<u64> {
        if self.0 { r.u32be(o) } else { r.u32le(o) }.map(u64::from)
    }

    /// Reads up to `MAX_ARRAY` SHORT/LONG values.
    fn values(&self, r: &mut Reader, at: u64, ty: u16, count: u64) -> Vec<u64> {
        let mut out = Vec::new();
        for i in 0..count.min(MAX_ARRAY) {
            let v = match ty {
                3 => self.u16(r, at + i * 2),
                4 => self.u32(r, at + i * 4),
                _ => None,
            };
            match v {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }
}

/// Estimates the file size as the highest byte referenced by any IFD, value block or
/// image strip/tile. TIFF has no end marker, so the result is never exact.
pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let e = Endian(r.bytes(off, 2)? == b"MM");
    let first = e.u32(r, off + 4)?;
    if first < 8 || first >= limit {
        return None;
    }
    let mut max_end = 8u64;
    let mut queue = vec![first];
    let mut visited: Vec<u64> = Vec::new();

    while let Some(ifd) = queue.pop() {
        if visited.contains(&ifd) || visited.len() >= MAX_IFDS {
            continue;
        }
        visited.push(ifd);
        let is_first = visited.len() == 1;
        match walk_ifd(r, &e, off, ifd, limit, &mut queue) {
            Some(end) => max_end = max_end.max(end),
            None if is_first => return None,
            None => {}
        }
    }
    Some(Found {
        len: max_end,
        exact: false,
        ext: "tif",
    })
}

fn walk_ifd(
    r: &mut Reader,
    e: &Endian,
    off: u64,
    ifd: u64,
    limit: u64,
    queue: &mut Vec<u64>,
) -> Option<u64> {
    let count = e.u16(r, off + ifd)?;
    if count == 0 || count > MAX_ENTRIES {
        return None;
    }
    let table_end = ifd + 2 + count * 12 + 4;
    if table_end > limit {
        return None;
    }
    let mut max_end = table_end;
    let mut prev_tag = None;
    let (mut offsets, mut sizes): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());

    for i in 0..count {
        let at = off + ifd + 2 + i * 12;
        let tag = e.u16(r, at)?;
        let ty = e.u16(r, at + 2)? as u16;
        let n = e.u32(r, at + 4)?;
        let unit = type_size(ty)?;
        if prev_tag.is_some_and(|p| tag <= p) {
            return None;
        }
        prev_tag = Some(tag);
        let bytes = unit * n;
        let data_at = if bytes > 4 {
            let rel = e.u32(r, at + 8)?;
            if rel.checked_add(bytes)? > limit {
                return None;
            }
            max_end = max_end.max(rel + bytes);
            off + rel
        } else {
            at + 8
        };
        match tag {
            0x0111 | 0x0144 => offsets = e.values(r, data_at, ty, n),
            0x0117 | 0x0145 => sizes = e.values(r, data_at, ty, n),
            0x014A | 0x8769 | 0x8825 | 0xA005 => {
                queue.extend(
                    e.values(r, data_at, 4, n)
                        .into_iter()
                        .filter(|&o| o >= 8 && o < limit),
                );
            }
            _ => {}
        }
    }
    for (o, s) in offsets.iter().zip(&sizes) {
        if o.saturating_add(*s) <= limit {
            max_end = max_end.max(o + s);
        }
    }
    let next = e.u32(r, off + ifd + 2 + count * 12)?;
    if next != 0 && next >= 8 && next < limit {
        queue.push(next);
    }
    Some(max_end)
}
