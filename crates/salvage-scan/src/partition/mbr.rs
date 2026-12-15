use super::Candidate;
use crate::probe::parse_boot;
use salvage_io::model::VolumeOrigin;
use salvage_io::BlockSource;

const MAX_LOGICALS: u32 = 128;

#[derive(Debug, Clone, Copy)]
pub(super) struct Entry {
    pub slot: u32,
    pub kind: u8,
    pub start_lba: u64,
    pub sectors: u64,
}

fn is_extended(kind: u8) -> bool {
    matches!(kind, 0x05 | 0x0F | 0x85)
}

fn parse_entries(sector: &[u8]) -> Option<Vec<Entry>> {
    if sector.len() < 512 || sector[510] != 0x55 || sector[511] != 0xAA {
        return None;
    }
    let mut out = Vec::with_capacity(4);
    for slot in 0..4u32 {
        let e = &sector[446 + slot as usize * 16..][..16];
        if e[0] != 0x00 && e[0] != 0x80 {
            return None;
        }
        out.push(Entry {
            slot,
            kind: e[4],
            start_lba: u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as u64,
            sectors: u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64,
        });
    }
    Some(out)
}

/// Returns the four entries when `sector0` is a plausible MBR (not a FAT boot sector;
/// the caller has already excluded those).
pub(super) fn parse_sector(sector0: &[u8]) -> Option<Vec<Entry>> {
    let entries = parse_entries(sector0)?;
    entries
        .iter()
        .any(|e| e.kind != 0 && e.sectors > 0)
        .then_some(entries)
}

/// MBR LBAs are in device sectors; on a mis-reported device the other size may be right.
pub(super) fn pick_sector_size(
    src: &dyn BlockSource,
    entries: &[Entry],
    preferred: u32,
    disk_len: u64,
) -> u32 {
    let other = if preferred == 512 { 4096 } else { 512 };
    let score = |ss: u32| -> u32 {
        entries
            .iter()
            .filter(|e| e.kind != 0 && !is_extended(e.kind) && e.sectors > 0)
            .map(|e| {
                let start = e.start_lba * ss as u64;
                if start >= disk_len {
                    return 0;
                }
                let mut s = 1;
                let mut buf = [0u8; 512];
                if src.read_exact_at(start, &mut buf).is_ok() && parse_boot(&buf).is_some() {
                    s += 2;
                }
                s
            })
            .sum()
    };
    if score(other) > score(preferred) {
        other
    } else {
        preferred
    }
}

pub(super) fn candidates(
    src: &dyn BlockSource,
    entries: &[Entry],
    ss: u32,
    disk_len: u64,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    for e in entries {
        if e.kind == 0 {
            continue;
        }
        if e.sectors == 0 {
            log::warn!("MBR slot {} has zero length; skipped", e.slot + 1);
            continue;
        }
        if is_extended(e.kind) {
            walk_extended(src, e, ss, disk_len, &mut out);
        } else if e.kind != 0xEE {
            out.push(Candidate {
                start: e.start_lba * ss as u64,
                len: e.sectors * ss as u64,
                number: Some(e.slot + 1),
                description: type_name(e.kind),
                origin: VolumeOrigin::Mbr,
            });
        }
    }
    out
}

fn walk_extended(
    src: &dyn BlockSource,
    ext: &Entry,
    ss: u32,
    disk_len: u64,
    out: &mut Vec<Candidate>,
) {
    let mut ebr_lba = ext.start_lba;
    let mut visited = Vec::new();
    let mut number = 5;
    for _ in 0..MAX_LOGICALS {
        if visited.contains(&ebr_lba) || ebr_lba * ss as u64 >= disk_len {
            break;
        }
        visited.push(ebr_lba);
        let mut sector = [0u8; 512];
        if src.read_exact_at(ebr_lba * ss as u64, &mut sector).is_err() {
            break;
        }
        let Some(entries) = parse_entries(&sector) else {
            break;
        };
        let logical = entries[0];
        if logical.kind != 0 && logical.sectors > 0 {
            out.push(Candidate {
                start: (ebr_lba + logical.start_lba) * ss as u64,
                len: logical.sectors * ss as u64,
                number: Some(number),
                description: type_name(logical.kind),
                origin: VolumeOrigin::Mbr,
            });
            number += 1;
        }
        let next = entries[1];
        if is_extended(next.kind) && next.start_lba > 0 {
            ebr_lba = ext.start_lba + next.start_lba;
        } else {
            break;
        }
    }
}

pub(crate) fn type_name(kind: u8) -> String {
    let name = match kind {
        0x01 => "FAT12",
        0x04 => "FAT16 (<32 MiB)",
        0x06 => "FAT16",
        0x07 => "NTFS/exFAT/HPFS",
        0x0B => "FAT32 (CHS)",
        0x0C => "FAT32 (LBA)",
        0x0E => "FAT16 (LBA)",
        0x11 => "Hidden FAT12",
        0x14 | 0x16 => "Hidden FAT16",
        0x17 => "Hidden NTFS/exFAT",
        0x1B | 0x1C => "Hidden FAT32",
        0x27 => "Windows recovery environment",
        0x42 => "Windows dynamic disk",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0x8E => "Linux LVM",
        0xA5 | 0xA6 | 0xA9 => "BSD",
        0xA8 => "Apple UFS",
        0xAB => "Apple boot",
        0xAF => "Apple HFS/HFS+",
        0xEE => "GPT protective",
        0xEF => "EFI system",
        0xFD => "Linux RAID",
        _ => return format!("Unknown (type 0x{kind:02X})"),
    };
    name.to_string()
}
