//! exFAT directory entry sets.

use crate::util::{exfat_time, le16, le32, le64, name_is_sane, utf16_to_string};

const IN_USE: u8 = 0x80;
const TYPE_BITMAP: u8 = 0x81;
const TYPE_UPCASE: u8 = 0x82;
const TYPE_LABEL: u8 = 0x83;
const TYPE_FILE: u8 = 0x85;
const TYPE_STREAM: u8 = 0xC0;
const TYPE_NAME: u8 = 0xC1;
const ATTR_DIRECTORY: u16 = 0x10;

#[derive(Debug, Clone)]
pub(super) struct RawSet {
    /// Byte offset of the primary (0x85) entry within the directory data.
    pub index: usize,
    pub deleted: bool,
    pub name: String,
    pub is_dir: bool,
    pub no_fat_chain: bool,
    pub first_cluster: u32,
    pub data_length: u64,
    pub valid_length: u64,
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub checksum_ok: bool,
}

#[derive(Debug, Default)]
pub(super) struct SystemEntry {
    pub first_cluster: u32,
    pub length: u64,
    /// Upcase table checksum (unused for the bitmap).
    pub checksum: u32,
}

#[derive(Debug, Default)]
pub(super) struct ParsedDir {
    pub sets: Vec<RawSet>,
    pub label: Option<String>,
    pub bitmap: Option<SystemEntry>,
    pub upcase: Option<SystemEntry>,
    pub rejected: u32,
}

/// The spec's SetChecksum; the checksum field itself (bytes 2-3 of the primary) is skipped.
pub(super) fn set_checksum(set: &[u8]) -> u16 {
    let mut sum = 0u16;
    for (i, &b) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u16::from(b));
    }
    sum
}

pub(super) fn parse_dir(data: &[u8]) -> ParsedDir {
    let mut out = ParsedDir::default();
    let mut slot = 0usize;
    let slots = data.len() / 32;
    while slot < slots {
        let at = slot * 32;
        let e = &data[at..at + 32];
        match e[0] {
            0 => break,
            TYPE_BITMAP if out.bitmap.is_none() => {
                out.bitmap = Some(SystemEntry {
                    first_cluster: le32(e, 20),
                    length: le64(e, 24),
                    checksum: 0,
                });
            }
            TYPE_UPCASE if out.upcase.is_none() => {
                out.upcase = Some(SystemEntry {
                    first_cluster: le32(e, 20),
                    length: le64(e, 24),
                    checksum: le32(e, 4),
                });
            }
            TYPE_LABEL if out.label.is_none() => {
                let count = usize::from(e[1]).min(11);
                let units: Vec<u16> = (0..count).map(|i| le16(e, 2 + 2 * i)).collect();
                let label = utf16_to_string(&units);
                if !label.is_empty() && name_is_sane(&label) {
                    out.label = Some(label);
                }
            }
            t if t == TYPE_FILE || t == TYPE_FILE & !IN_USE => {
                match parse_set(data, slot, t == TYPE_FILE) {
                    Some((set, consumed)) => {
                        out.sets.push(set);
                        slot += consumed;
                        continue;
                    }
                    None => out.rejected += 1,
                }
            }
            _ => {}
        }
        slot += 1;
    }
    out
}

fn parse_set(data: &[u8], slot: usize, in_use: bool) -> Option<(RawSet, usize)> {
    let at = slot * 32;
    let primary = &data[at..at + 32];
    let secondaries = usize::from(primary[1]);
    if !(2..=18).contains(&secondaries) {
        return None;
    }
    let total = 1 + secondaries;
    let set = data.get(at..at + total * 32)?;

    let (stream_type, name_type) = if in_use {
        (TYPE_STREAM, TYPE_NAME)
    } else {
        (TYPE_STREAM & !IN_USE, TYPE_NAME & !IN_USE)
    };
    let stream = &set[32..64];
    if stream[0] != stream_type {
        return None;
    }
    let name_length = usize::from(stream[3]);
    if name_length == 0 {
        return None;
    }
    let name_entries = name_length.div_ceil(15);
    if name_entries > secondaries - 1 {
        return None;
    }
    let mut units: Vec<u16> = Vec::with_capacity(name_entries * 15);
    for k in 0..name_entries {
        let ne = &set[(2 + k) * 32..(3 + k) * 32];
        if ne[0] != name_type {
            return None;
        }
        units.extend((0..15).map(|i| le16(ne, 2 + 2 * i)));
    }
    units.truncate(name_length);
    let name = utf16_to_string(&units);
    if !name_is_sane(&name) {
        return None;
    }

    let stored = le16(primary, 2);
    let mut probe = set.to_vec();
    if !in_use {
        // Checksums were computed over the entries while in use.
        for entry in probe.as_chunks_mut::<32>().0 {
            entry[0] |= IN_USE;
        }
    }
    let checksum_ok = set_checksum(&probe) == stored;

    let attributes = le16(primary, 4);
    let data_length = le64(stream, 24);
    Some((
        RawSet {
            index: at,
            deleted: !in_use,
            name,
            is_dir: attributes & ATTR_DIRECTORY != 0,
            no_fat_chain: stream[1] & 0x02 != 0,
            first_cluster: le32(stream, 20),
            data_length,
            valid_length: le64(stream, 8).min(data_length),
            modified: exfat_time(le32(primary, 12), primary[21], primary[23]),
            created: exfat_time(le32(primary, 8), primary[20], primary[22]),
            checksum_ok,
        },
        total,
    ))
}
