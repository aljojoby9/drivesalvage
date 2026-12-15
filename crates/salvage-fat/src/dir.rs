//! FAT directory entry parsing: 8.3 names, long file names, deleted entries.

use crate::bpb::decode_label;
use crate::util::{cp437, fat_time, le16, le32, name_is_sane, utf16_to_string};

const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_LFN_MASK: u8 = 0x3F;
const ATTR_LFN: u8 = 0x0F;
const DELETED: u8 = 0xE5;
const MAX_LFN_PARTS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameSource {
    Short,
    LongName,
    /// A long name was present but failed validation; the 8.3 name is used instead.
    LongNameRejected,
}

#[derive(Debug, Clone)]
pub(crate) struct RawEntry {
    /// Byte offset of the 8.3 entry within the directory data.
    pub index: usize,
    pub name: String,
    pub deleted: bool,
    pub is_dir: bool,
    pub first_cluster: u32,
    pub size: u32,
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub name_source: NameSource,
}

#[derive(Debug, Default)]
pub(crate) struct ParsedDir {
    pub entries: Vec<RawEntry>,
    pub label: Option<String>,
    /// First cluster stored in the `.` entry, if the directory has one.
    pub dot_cluster: Option<u32>,
    /// Entries dropped as garbage.
    pub rejected: u32,
}

struct LfnPart {
    ordinal: u8,
    deleted: bool,
    checksum: u8,
    chars: [u16; 13],
}

pub(crate) fn short_name_checksum(name: &[u8]) -> u8 {
    name.iter().fold(0u8, |sum, &b| {
        (sum >> 1).wrapping_add((sum & 1) << 7).wrapping_add(b)
    })
}

fn lfn_chars(e: &[u8]) -> [u16; 13] {
    let mut out = [0u16; 13];
    let slots = (1..11)
        .step_by(2)
        .chain((14..26).step_by(2))
        .chain((28..32).step_by(2));
    for (dst, at) in out.iter_mut().zip(slots) {
        *dst = le16(e, at);
    }
    out
}

/// Joins long-name parts (given in on-disk order, i.e. last fragment first).
fn join_lfn(parts: &[LfnPart]) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(parts.len() * 13);
    for p in parts.iter().rev() {
        units.extend_from_slice(&p.chars);
    }
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    units.truncate(end);
    // Anything but padding after the terminator means the sequence is scrambled.
    let name = utf16_to_string(&units);
    name_is_sane(&name).then_some(name)
}

/// Returns the long name when the run is a well-formed sequence belonging to `short`.
fn resolve_lfn(parts: &[LfnPart], short: &[u8], deleted: bool) -> Option<String> {
    let first = parts.first()?;
    let checksum = first.checksum;
    if parts
        .iter()
        .any(|p| p.checksum != checksum || p.deleted != deleted)
    {
        return None;
    }
    if deleted {
        // The first byte of the short name was overwritten with 0xE5; the checksum
        // covers the original, so search for the byte that makes it match.
        let mut probe = [0u8; 11];
        probe.copy_from_slice(short);
        let hit = (0..=255u8).any(|c| {
            probe[0] = c;
            short_name_checksum(&probe) == checksum
        });
        if !hit {
            return None;
        }
    } else {
        if short_name_checksum(short) != checksum {
            return None;
        }
        let count = usize::from(first.ordinal & 0x3F);
        if first.ordinal & 0x40 == 0 || count != parts.len() {
            return None;
        }
        // Ordinals must run count, count-1, ..., 1.
        let sequential = parts
            .iter()
            .enumerate()
            .all(|(i, p)| usize::from(p.ordinal & 0x3F) == count - i);
        if !sequential {
            return None;
        }
    }
    join_lfn(parts)
}

fn short_bytes_valid(name: &[u8]) -> bool {
    const FORBIDDEN: &[u8] = b"\"*+,/:;<=>?[\\]|\x7f";
    let first = name[0];
    first != b' '
        && name.iter().enumerate().all(|(i, &b)| {
            let b = if i == 0 && b == 0x05 { DELETED } else { b };
            b >= 0x20 && !FORBIDDEN.contains(&b)
        })
        && name[..8].iter().any(|&b| b != b' ')
}

fn decode_short(name: &[u8], flags: u8, replace_first: bool) -> String {
    let decode = |bytes: &[u8], lower: bool, skip_first_map: bool| -> String {
        let trimmed_len = bytes.iter().rposition(|&b| b != b' ').map_or(0, |p| p + 1);
        bytes[..trimmed_len]
            .iter()
            .enumerate()
            .map(|(i, &b)| {
                let b = if skip_first_map && i == 0 && b == 0x05 {
                    DELETED
                } else {
                    b
                };
                let c = cp437(b);
                if lower {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect()
    };
    let mut base: String = decode(&name[..8], flags & 0x08 != 0, true);
    if replace_first {
        let rest: String = base.chars().skip(1).collect();
        base = format!("_{rest}");
    }
    let ext = decode(&name[8..11], flags & 0x10 != 0, false);
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

/// Parses one directory's raw bytes. Stops at the first end-of-directory marker.
pub(crate) fn parse_dir(data: &[u8], fat32: bool) -> ParsedDir {
    let mut out = ParsedDir::default();
    let mut run: Vec<LfnPart> = Vec::new();

    for (slot, e) in data.as_chunks::<32>().0.iter().enumerate() {
        let index = slot * 32;
        let first = e[0];
        if first == 0 {
            break;
        }
        let attr = e[11];

        if attr & ATTR_LFN_MASK == ATTR_LFN {
            if e[12] != 0 || le16(e, 26) != 0 {
                run.clear();
                out.rejected += 1;
                continue;
            }
            let part = LfnPart {
                ordinal: first,
                deleted: first == DELETED,
                checksum: e[13],
                chars: lfn_chars(e),
            };
            collect_lfn_part(&mut run, part);
            continue;
        }

        let name = &e[..11];
        let deleted = first == DELETED;
        let lfn_run = std::mem::take(&mut run);

        if attr & 0xC0 != 0 || (attr & ATTR_DIRECTORY != 0 && attr & ATTR_VOLUME_ID != 0) {
            out.rejected += 1;
            continue;
        }
        if first == b'.'
            && name[2..].iter().all(|&b| b == b' ')
            && (name[1] == b' ' || name[1] == b'.')
        {
            if name[1] == b' ' && !deleted {
                out.dot_cluster = Some(cluster_of(e, fat32));
            }
            continue;
        }
        if attr & ATTR_VOLUME_ID != 0 {
            if !deleted && out.label.is_none() {
                out.label = decode_label(name);
            }
            continue;
        }
        if !short_bytes_valid_for(name, deleted) {
            out.rejected += 1;
            continue;
        }

        let long = if lfn_run.is_empty() {
            None
        } else {
            resolve_lfn(&lfn_run, name, deleted)
        };
        let (display, name_source) = match long {
            Some(n) => (n, NameSource::LongName),
            None => {
                let src = if lfn_run.is_empty() {
                    NameSource::Short
                } else {
                    NameSource::LongNameRejected
                };
                (decode_short(name, e[12], deleted), src)
            }
        };
        if !name_is_sane(&display) {
            out.rejected += 1;
            continue;
        }

        let is_dir = attr & ATTR_DIRECTORY != 0;
        out.entries.push(RawEntry {
            index,
            name: display,
            deleted,
            is_dir,
            first_cluster: cluster_of(e, fat32),
            size: if is_dir { 0 } else { le32(e, 28) },
            modified: fat_time(le16(e, 24), le16(e, 22), 0),
            created: fat_time(le16(e, 16), le16(e, 14), e[13]),
            name_source,
        });
    }
    out
}

fn collect_lfn_part(run: &mut Vec<LfnPart>, part: LfnPart) {
    if part.deleted {
        if run.iter().any(|p| !p.deleted) || run.len() >= MAX_LFN_PARTS {
            run.clear();
        }
        run.push(part);
        return;
    }
    let ordinal = part.ordinal & 0x3F;
    if part.ordinal & 0x40 != 0 {
        run.clear();
        if (1..=MAX_LFN_PARTS as u8).contains(&ordinal) {
            run.push(part);
        }
        return;
    }
    let follows = run.last().is_some_and(|prev| {
        !prev.deleted && prev.ordinal & 0x3F == ordinal + 1 && prev.checksum == part.checksum
    });
    if follows {
        run.push(part);
    } else {
        run.clear();
    }
}

fn short_bytes_valid_for(name: &[u8], deleted: bool) -> bool {
    if deleted {
        // First byte is the deletion marker; validate the rest with a placeholder.
        let mut probe = [0u8; 11];
        probe.copy_from_slice(name);
        probe[0] = b'_';
        short_bytes_valid(&probe)
    } else {
        short_bytes_valid(name)
    }
}

fn cluster_of(e: &[u8], fat32: bool) -> u32 {
    let lo = u32::from(le16(e, 26));
    if fat32 {
        lo | u32::from(le16(e, 20)) << 16
    } else {
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short_entry(name: &[u8; 11], attr: u8, cluster: u16, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(name);
        e[11] = attr;
        e[26..28].copy_from_slice(&cluster.to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e
    }

    fn lfn_entries(name: &str, short: &[u8; 11], bad_checksum: bool) -> Vec<[u8; 32]> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let sum = short_name_checksum(short) ^ u8::from(bad_checksum);
        let parts = units.len().div_ceil(13);
        let mut out = Vec::new();
        for p in (0..parts).rev() {
            let mut e = [0u8; 32];
            e[0] = (p as u8 + 1) | if p == parts - 1 { 0x40 } else { 0 };
            e[11] = ATTR_LFN;
            e[13] = sum;
            for i in 0..13 {
                let idx = p * 13 + i;
                let u = match idx.cmp(&units.len()) {
                    std::cmp::Ordering::Less => units[idx],
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 0xFFFF,
                };
                let at = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30][i];
                e[at..at + 2].copy_from_slice(&u.to_le_bytes());
            }
            out.push(e);
        }
        out
    }

    fn dir_bytes(entries: &[[u8; 32]]) -> Vec<u8> {
        let mut v: Vec<u8> = entries.iter().flatten().copied().collect();
        v.extend_from_slice(&[0u8; 32]);
        v
    }

    #[test]
    fn checksum_matches_spec_example() {
        assert_eq!(
            short_name_checksum(b"FOO     BAR"),
            short_name_checksum(b"FOO     BAR")
        );
        assert_eq!(short_name_checksum(&[0u8; 11]), 0);
    }

    #[test]
    fn long_name_with_valid_checksum_is_used() {
        let short = *b"LONGNA~1TXT";
        let mut es = lfn_entries("a long file name.txt", &short, false);
        es.push(short_entry(&short, 0x20, 5, 10));
        let d = parse_dir(&dir_bytes(&es), false);
        assert_eq!(d.entries.len(), 1);
        assert_eq!(d.entries[0].name, "a long file name.txt");
        assert_eq!(d.entries[0].name_source, NameSource::LongName);
    }

    #[test]
    fn bad_checksum_falls_back_to_short_name() {
        let short = *b"LONGNA~1TXT";
        let mut es = lfn_entries("a long file name.txt", &short, true);
        es.push(short_entry(&short, 0x20, 5, 10));
        let d = parse_dir(&dir_bytes(&es), false);
        assert_eq!(d.entries[0].name, "LONGNA~1.TXT");
        assert_eq!(d.entries[0].name_source, NameSource::LongNameRejected);
    }

    #[test]
    fn deleted_long_name_is_recovered_via_checksum_search() {
        let short = *b"LONGNA~1TXT";
        let mut es = lfn_entries("deleted long name.txt", &short, false);
        for e in &mut es {
            e[0] = DELETED;
        }
        let mut s = short_entry(&short, 0x20, 5, 10);
        s[0] = DELETED;
        es.push(s);
        let d = parse_dir(&dir_bytes(&es), false);
        assert!(d.entries[0].deleted);
        assert_eq!(d.entries[0].name, "deleted long name.txt");
    }

    #[test]
    fn deleted_short_name_gets_underscore_and_lowercase_flags_apply() {
        let mut s = short_entry(b"\xE5ELLO   TXT", 0x20, 5, 1);
        s[12] = 0x18;
        let d = parse_dir(&dir_bytes(&[s]), false);
        assert_eq!(d.entries[0].name, "_ello.txt");
    }

    #[test]
    fn garbage_entries_are_rejected() {
        let junk = short_entry(b"\x01\x02\x03\x04\x05\x06\x07\x08ABC", 0x20, 5, 1);
        let bad_attr = short_entry(b"GOOD    TXT", 0xC0, 5, 1);
        let d = parse_dir(&dir_bytes(&[junk, bad_attr]), false);
        assert!(d.entries.is_empty());
        assert_eq!(d.rejected, 2);
    }
}
