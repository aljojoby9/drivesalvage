//! Boot-sector parsing shared by volume detection.

use salvage_io::{BlockSource, FsKind};

/// What to look for at a known offset inside a volume to tell a real volume start
/// from a backup boot sector that merely looks like one.
#[derive(Debug, Clone, Copy)]
pub(crate) enum LayoutCheck {
    /// NTFS: the MFT must begin with a FILE record.
    Mft { rel_offset: u64 },
    /// FAT12/16/32: first FAT byte repeats the media descriptor.
    Fat { rel_offset: u64, media: u8 },
    /// exFAT: FAT[0] is 0xFFFFFFF8.
    ExFatFat { rel_offset: u64 },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BootInfo {
    pub kind: FsKind,
    pub bytes_per_sector: u32,
    /// Size of the filesystem in bytes, including NTFS's trailing backup sector.
    pub volume_bytes: u64,
    /// Bytes from the volume start to the backup boot sector, if the format has one.
    pub backup_offset: Option<u64>,
    pub layout: LayoutCheck,
}

impl BootInfo {
    /// Smallest extent that must exist on the disk for the volume to be plausible.
    /// NTFS volumes keep working with a missing trailing backup sector.
    pub(crate) fn min_extent(&self) -> u64 {
        if self.kind == FsKind::Ntfs {
            self.volume_bytes
                .saturating_sub(self.bytes_per_sector as u64)
        } else {
            self.volume_bytes
        }
    }
}

/// Identifies the filesystem from its boot sector (at least 512 bytes).
///
/// FAT12 vs FAT16 is decided by cluster count as the specification requires. FAT32
/// is decided by the BPB layout (no root directory, 32-bit FAT size), because tools
/// do create FAT32 volumes with fewer than 65525 clusters and every OS mounts those
/// by layout.
/// Validates a candidate boot sector for one filesystem layout.
type BootCheck = fn(&[u8], u8) -> bool;

pub fn probe_filesystem(boot_sector: &[u8]) -> Option<FsKind> {
    parse_boot(boot_sector).map(|b| b.kind)
}

fn le16(s: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([s[o], s[o + 1]]) as u64
}

fn le32(s: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([s[o], s[o + 1], s[o + 2], s[o + 3]]) as u64
}

fn le64(s: &[u8], o: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&s[o..o + 8]);
    u64::from_le_bytes(b)
}

fn valid_sector_size(v: u64) -> bool {
    matches!(v, 512 | 1024 | 2048 | 4096)
}

pub(crate) fn parse_boot(s: &[u8]) -> Option<BootInfo> {
    if s.len() < 512 || s[510] != 0x55 || s[511] != 0xAA {
        return None;
    }
    match &s[3..11] {
        b"NTFS    " => parse_ntfs(s),
        b"EXFAT   " => parse_exfat(s),
        _ => parse_fat(s),
    }
}

fn parse_ntfs(s: &[u8]) -> Option<BootInfo> {
    let bps = le16(s, 11);
    if !valid_sector_size(bps) {
        return None;
    }
    let spc_raw = s[13];
    let cluster_bytes = match spc_raw {
        1 | 2 | 4 | 8 | 16 | 32 | 64 | 128 => bps * spc_raw as u64,
        // Values >= 0xF4 encode the cluster size as 2^(256 - value) bytes.
        0xF4..=0xFF => 1u64 << (256 - spc_raw as u32),
        _ => return None,
    };
    if cluster_bytes < bps || cluster_bytes > 2 << 20 {
        return None;
    }
    // Fields that are always zero on NTFS.
    if le16(s, 14) != 0 || s[16] != 0 || le16(s, 17) != 0 || le16(s, 19) != 0 || le16(s, 22) != 0 {
        return None;
    }
    if s[21] < 0xF0 {
        return None;
    }
    let total = le64(s, 40);
    let mft = le64(s, 48);
    let mirror = le64(s, 56);
    if total < 16 || total > (1u64 << 62) / bps || mft == 0 || mirror == 0 || mft == mirror {
        return None;
    }
    let mft_bytes = mft.checked_mul(cluster_bytes)?;
    if mft_bytes >= total * bps || mirror.checked_mul(cluster_bytes)? >= total * bps {
        return None;
    }
    let record = s[64] as i8;
    let record_bytes = if record > 0 {
        (record as u64) * cluster_bytes
    } else if (-16..=-8).contains(&record) {
        1u64 << (-(record as i32))
    } else {
        return None;
    };
    if !(256..=65536).contains(&record_bytes) || !record_bytes.is_power_of_two() {
        return None;
    }
    if s[68] == 0 {
        return None;
    }
    Some(BootInfo {
        kind: FsKind::Ntfs,
        bytes_per_sector: bps as u32,
        volume_bytes: (total + 1) * bps,
        backup_offset: Some(total * bps),
        layout: LayoutCheck::Mft {
            rel_offset: mft_bytes,
        },
    })
}

fn parse_exfat(s: &[u8]) -> Option<BootInfo> {
    if s[11..64].iter().any(|&b| b != 0) {
        return None;
    }
    let bps_shift = s[0x6C] as u32;
    let spc_shift = s[0x6D] as u32;
    if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
        return None;
    }
    let fats = s[0x6E];
    if fats != 1 && fats != 2 {
        return None;
    }
    let bps = 1u64 << bps_shift;
    let volume_len = le64(s, 0x48);
    let fat_off = le32(s, 0x50);
    let fat_len = le32(s, 0x54);
    let heap_off = le32(s, 0x58);
    let clusters = le32(s, 0x5C);
    let root = le32(s, 0x60);
    if volume_len < (1 << 20) / bps || volume_len > (1u64 << 62) / bps {
        return None;
    }
    if fat_off < 24 || fat_len == 0 || clusters == 0 || root < 2 || root > clusters + 1 {
        return None;
    }
    if heap_off < fat_off + fat_len * fats as u64 {
        return None;
    }
    let heap_end = heap_off + (clusters << spc_shift);
    if heap_end > volume_len {
        return None;
    }
    Some(BootInfo {
        kind: FsKind::ExFat,
        bytes_per_sector: bps as u32,
        volume_bytes: volume_len * bps,
        backup_offset: Some(12 * bps),
        layout: LayoutCheck::ExFatFat {
            rel_offset: fat_off * bps,
        },
    })
}

fn parse_fat(s: &[u8]) -> Option<BootInfo> {
    if !(s[0] == 0xE9 || (s[0] == 0xEB && s[2] == 0x90)) {
        return None;
    }
    let bps = le16(s, 11);
    let spc = s[13] as u64;
    let reserved = le16(s, 14);
    let fats = s[16] as u64;
    let root_entries = le16(s, 17);
    let total16 = le16(s, 19);
    let media = s[21];
    let fat16_sectors = le16(s, 22);
    let total32 = le32(s, 32);
    if !valid_sector_size(bps) || spc == 0 || !spc.is_power_of_two() || spc > 128 {
        return None;
    }
    if reserved == 0 || !(1..=2).contains(&fats) || media != 0xF0 && media < 0xF8 {
        return None;
    }
    let total = if total16 != 0 { total16 } else { total32 };
    if total == 0 {
        return None;
    }
    let volume_bytes = total * bps;

    if fat16_sectors == 0 && root_entries == 0 {
        let fat32_sectors = le32(s, 36);
        let version = le16(s, 42);
        let root_cluster = le32(s, 44);
        let backup_sector = le16(s, 50);
        if fat32_sectors == 0 || version != 0 || root_cluster < 2 {
            return None;
        }
        let meta = reserved + fats * fat32_sectors;
        if meta >= total {
            return None;
        }
        let clusters = (total - meta) / spc;
        if clusters == 0 || (clusters + 2) * 4 > fat32_sectors * bps {
            return None;
        }
        if backup_sector >= reserved {
            return None;
        }
        return Some(BootInfo {
            kind: FsKind::Fat32,
            bytes_per_sector: bps as u32,
            volume_bytes,
            backup_offset: (backup_sector != 0).then_some(backup_sector * bps),
            layout: LayoutCheck::Fat {
                rel_offset: reserved * bps,
                media,
            },
        });
    }

    if fat16_sectors == 0 || root_entries == 0 {
        return None;
    }
    let root_sectors = (root_entries * 32).div_ceil(bps);
    let meta = reserved + fats * fat16_sectors + root_sectors;
    if meta >= total {
        return None;
    }
    let clusters = (total - meta) / spc;
    let (kind, fat_bytes) = if clusters < 4085 {
        (FsKind::Fat12, ((clusters + 2) * 3).div_ceil(2))
    } else if clusters < 65525 {
        (FsKind::Fat16, (clusters + 2) * 2)
    } else {
        return None;
    };
    if clusters == 0 || fat_bytes > fat16_sectors * bps {
        return None;
    }
    Some(BootInfo {
        kind,
        bytes_per_sector: bps as u32,
        volume_bytes,
        backup_offset: None,
        layout: LayoutCheck::Fat {
            rel_offset: reserved * bps,
            media,
        },
    })
}

/// True when the structure a boot sector points at really exists at `start`.
pub(crate) fn verify_layout(src: &dyn BlockSource, start: u64, info: &BootInfo) -> bool {
    let (rel, check): (u64, BootCheck) = match info.layout {
        LayoutCheck::Mft { rel_offset } => (rel_offset, |b, _| b == b"FILE" || b == b"BAAD"),
        LayoutCheck::Fat { rel_offset, .. } => {
            (rel_offset, |b, m| b[0] == m && b[1] == 0xFF && b[2] == 0xFF)
        }
        LayoutCheck::ExFatFat { rel_offset } => (rel_offset, |b, _| b == [0xF8, 0xFF, 0xFF, 0xFF]),
    };
    let media = match info.layout {
        LayoutCheck::Fat { media, .. } => media,
        _ => 0,
    };
    let mut buf = [0u8; 4];
    let n = match info.layout {
        LayoutCheck::Fat { .. } => 3,
        _ => 4,
    };
    let Some(at) = start.checked_add(rel) else {
        return false;
    };
    src.read_exact_at(at, &mut buf[..n]).is_ok() && check(&buf[..n], media)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn fat32_sector() -> Vec<u8> {
        let mut s = vec![0u8; 512];
        s[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        s[3..11].copy_from_slice(b"MSDOS5.0");
        s[11..13].copy_from_slice(&512u16.to_le_bytes());
        s[13] = 1;
        s[14..16].copy_from_slice(&32u16.to_le_bytes());
        s[16] = 2;
        s[21] = 0xF8;
        s[32..36].copy_from_slice(&70000u32.to_le_bytes());
        s[36..40].copy_from_slice(&600u32.to_le_bytes());
        s[44..48].copy_from_slice(&2u32.to_le_bytes());
        s[50..52].copy_from_slice(&6u16.to_le_bytes());
        s[510] = 0x55;
        s[511] = 0xAA;
        s
    }

    #[test]
    fn recognises_fat32_and_rejects_noise() {
        let s = fat32_sector();
        assert_eq!(probe_filesystem(&s), Some(FsKind::Fat32));
        assert_eq!(probe_filesystem(&[0u8; 512]), None);
        assert_eq!(probe_filesystem(&s[..100]), None);
        let mut bad = s.clone();
        bad[13] = 3;
        assert_eq!(probe_filesystem(&bad), None);
        let mut bad = s;
        bad[510] = 0;
        assert_eq!(probe_filesystem(&bad), None);
    }

    #[test]
    fn fat16_vs_fat12_by_cluster_count() {
        let mut s = vec![0u8; 512];
        s[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        s[11..13].copy_from_slice(&512u16.to_le_bytes());
        s[13] = 4;
        s[14..16].copy_from_slice(&4u16.to_le_bytes());
        s[16] = 2;
        s[17..19].copy_from_slice(&512u16.to_le_bytes());
        s[21] = 0xF8;
        s[22..24].copy_from_slice(&64u16.to_le_bytes());
        s[510] = 0x55;
        s[511] = 0xAA;
        s[19..21].copy_from_slice(&20000u16.to_le_bytes());
        assert_eq!(probe_filesystem(&s), Some(FsKind::Fat16));
        s[13] = 8;
        s[19..21].copy_from_slice(&8000u16.to_le_bytes());
        s[22..24].copy_from_slice(&6u16.to_le_bytes());
        assert_eq!(probe_filesystem(&s), Some(FsKind::Fat12));
    }
}
