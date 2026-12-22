use super::reader::Reader;
use super::{Found, Memo};

/// An archive of archives holds one end record per member before its own.
const MAX_EOCD_CANDIDATES: u32 = 64;
const MAX_CENTRAL_ENTRIES: u32 = 50_000;

/// Remembers where end-of-archive records are, so that a long run of archive members
/// without one cannot make the scan search the same gigabytes again and again.
#[derive(Default)]
pub(crate) struct EndIndex {
    /// Every record starting in `[from, to)` is in `ends`.
    from: u64,
    to: u64,
    ends: Vec<u64>,
}

impl EndIndex {
    /// First end record at or after `at` that starts before `limit`.
    fn next(&mut self, r: &mut Reader, at: u64, limit: u64) -> Option<u64> {
        if at < self.from || at > self.to {
            self.from = at;
            self.to = at;
            self.ends.clear();
        }
        let i = self.ends.partition_point(|&e| e < at);
        if let Some(&e) = self.ends.get(i) {
            return (e < limit).then_some(e);
        }
        if self.to >= limit {
            return None;
        }
        match r.find(self.to, limit, b"PK\x05\x06") {
            Some(p) => {
                self.ends.push(p);
                self.to = p + 1;
                Some(p)
            }
            None => {
                if !r.cancelled() && r.error.is_none() {
                    // A record could still straddle the limit.
                    self.to = self.to.max(limit.saturating_sub(3));
                }
                None
            }
        }
    }
}

fn valid_method(m: u16) -> bool {
    matches!(m, 0..=6 | 8 | 9 | 10 | 12 | 14 | 18 | 19 | 20 | 93..=99)
}

pub(super) fn validate(r: &mut Reader, memo: &mut Memo, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let h = r.bytes(off, 30)?;
    let version = u16::from_le_bytes([h[4], h[5]]);
    let method = u16::from_le_bytes([h[8], h[9]]);
    let name_len = u16::from_le_bytes([h[26], h[27]]) as u64;
    if version > 99 || !valid_method(method) || name_len == 0 {
        return None;
    }
    let name = r.bytes(off + 30, name_len.min(256) as usize)?;
    if name.iter().any(|&b| b < 0x20) {
        return None;
    }

    let mut from = off + 30 + name_len;
    for _ in 0..MAX_EOCD_CANDIDATES {
        let p = memo.zip_ends.next(r, from, end)?;
        if let Some(found) = check_eocd(r, off, p, end) {
            return Some(found);
        }
        from = p + 4;
    }
    None
}

fn check_eocd(r: &mut Reader, start: u64, p: u64, end: u64) -> Option<Found> {
    let e = r.bytes(p, 22)?;
    let disk = u16::from_le_bytes([e[4], e[5]]);
    let cd_disk = u16::from_le_bytes([e[6], e[7]]);
    let mut entries = u16::from_le_bytes([e[10], e[11]]) as u64;
    let mut cd_size = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64;
    let mut cd_off = u32::from_le_bytes([e[16], e[17], e[18], e[19]]) as u64;
    let comment = u16::from_le_bytes([e[20], e[21]]) as u64;
    let file_end = p + 22 + comment;
    if disk != 0 || cd_disk != 0 || file_end > end {
        return None;
    }

    // Where the central directory must end: at the EOCD, or at the ZIP64 records.
    let mut cd_end = p;
    if entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
        let loc = p.checked_sub(20)?;
        if r.bytes(loc, 4)? != b"PK\x06\x07" {
            return None;
        }
        let rel = r.u64le(loc + 8)?;
        let rec = start.checked_add(rel)?;
        if r.bytes(rec, 4)? != b"PK\x06\x06" {
            return None;
        }
        entries = r.u64le(rec + 32)?;
        cd_size = r.u64le(rec + 40)?;
        cd_off = r.u64le(rec + 48)?;
        cd_end = rec;
    }
    if entries == 0 || cd_size == 0 || start.checked_add(cd_off)?.checked_add(cd_size)? != cd_end {
        return None;
    }
    if r.bytes(start + cd_off, 4)? != b"PK\x01\x02" {
        return None;
    }
    let ext = classify(r, start, cd_off, cd_end);
    Some(Found {
        len: file_end - start,
        exact: true,
        ext,
    })
}

/// Picks the extension from entry names in the central directory.
fn classify(r: &mut Reader, start: u64, cd_off: u64, cd_end: u64) -> &'static str {
    let (mut word, mut xl, mut ppt, mut meta_inf, mut mimetype) =
        (false, false, false, false, false);
    let (mut manifest, mut dex) = (false, false);
    let mut pos = start + cd_off;
    for _ in 0..MAX_CENTRAL_ENTRIES {
        if pos + 46 > cd_end {
            break;
        }
        let Some(h) = r.bytes(pos, 46) else { break };
        if &h[0..4] != b"PK\x01\x02" {
            break;
        }
        let name_len = u16::from_le_bytes([h[28], h[29]]) as u64;
        let extra = u16::from_le_bytes([h[30], h[31]]) as u64;
        let comment = u16::from_le_bytes([h[32], h[33]]) as u64;
        let Some(name) = r.bytes(pos + 46, name_len.min(256) as usize) else {
            break;
        };
        word |= name.starts_with(b"word/");
        xl |= name.starts_with(b"xl/");
        ppt |= name.starts_with(b"ppt/");
        meta_inf |= name.starts_with(b"META-INF/");
        mimetype |= name == b"mimetype";
        manifest |= name == b"AndroidManifest.xml";
        dex |= name == b"classes.dex";
        pos += 46 + name_len + extra + comment;
    }
    if word {
        "docx"
    } else if xl {
        "xlsx"
    } else if ppt {
        "pptx"
    } else if mimetype {
        mimetype_extension(r, start)
    } else if manifest && dex {
        "apk"
    } else if meta_inf {
        "jar"
    } else {
        "zip"
    }
}

/// OpenDocument and EPUB store their type as the first, uncompressed entry.
fn mimetype_extension(r: &mut Reader, start: u64) -> &'static str {
    let Some(h) = r.bytes(start, 30) else {
        return "zip";
    };
    let size = u32::from_le_bytes([h[22], h[23], h[24], h[25]]) as u64;
    let name_len = u16::from_le_bytes([h[26], h[27]]) as u64;
    let extra = u16::from_le_bytes([h[28], h[29]]) as u64;
    if h[8] != 0 || h[9] != 0 || size == 0 || size > 128 || name_len != 8 {
        return "zip";
    }
    if r.bytes(start + 30, 8) != Some(b"mimetype") {
        return "zip";
    }
    let Some(content) = r.bytes(start + 30 + name_len + extra, size as usize) else {
        return "zip";
    };
    match content {
        b"application/epub+zip" => "epub",
        b"application/vnd.oasis.opendocument.text" => "odt",
        b"application/vnd.oasis.opendocument.spreadsheet" => "ods",
        b"application/vnd.oasis.opendocument.presentation" => "odp",
        b"application/vnd.oasis.opendocument.graphics" => "odg",
        _ => "zip",
    }
}
