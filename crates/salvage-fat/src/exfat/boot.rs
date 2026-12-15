//! exFAT boot region parsing: main (sectors 0-11) and backup (sectors 12-23).

use crate::util::{le16, le32, le64, read_vec};
use salvage_io::{BlockSource, Result};

#[derive(Debug, Clone)]
pub(super) struct Boot {
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub fat_offset: u64,
    pub fat_length: u64,
    pub heap_offset: u64,
    pub cluster_count: u32,
    pub root_cluster: u32,
    pub fat_count: u32,
    pub volume_length: u64,
    pub volume_flags: u16,
}

impl Boot {
    pub fn cluster_size(&self) -> u64 {
        u64::from(self.bytes_per_sector) * u64::from(self.sectors_per_cluster)
    }

    pub fn max_cluster(&self) -> u32 {
        self.cluster_count.saturating_add(1)
    }
}

pub(super) struct Candidate {
    pub boot: Boot,
    pub checksum_ok: bool,
}

/// Validates the fields of a boot sector. `source_len` bounds the metadata areas.
pub(super) fn parse_fields(s: &[u8], source_len: u64) -> std::result::Result<Boot, String> {
    if s.len() < 512 {
        return Err("short boot sector".into());
    }
    if &s[3..11] != b"EXFAT   " {
        return Err("missing \"EXFAT   \" file system name".into());
    }
    if s[510] != 0x55 || s[511] != 0xAA {
        return Err("missing 0x55AA boot signature".into());
    }
    let bps_shift = u32::from(s[108]);
    let spc_shift = u32::from(s[109]);
    if !(9..=12).contains(&bps_shift) || spc_shift > 25 - bps_shift {
        return Err(format!(
            "invalid sector/cluster shifts {bps_shift}/{spc_shift}"
        ));
    }
    let fat_count = u32::from(s[110]);
    if !(1..=2).contains(&fat_count) {
        return Err(format!("invalid FAT count {fat_count}"));
    }
    let boot = Boot {
        bytes_per_sector: 1 << bps_shift,
        sectors_per_cluster: 1 << spc_shift,
        fat_offset: u64::from(le32(s, 80)),
        fat_length: u64::from(le32(s, 84)),
        heap_offset: u64::from(le32(s, 88)),
        cluster_count: le32(s, 92),
        root_cluster: le32(s, 96),
        fat_count,
        volume_length: le64(s, 72),
        volume_flags: le16(s, 106),
    };
    if boot.cluster_count == 0 || boot.cluster_count > 0xFFFF_FFF5 {
        return Err(format!("implausible cluster count {}", boot.cluster_count));
    }
    if boot.fat_offset < 24 || boot.fat_length == 0 {
        return Err("FAT area overlaps the boot region or is empty".into());
    }
    let fats_end = boot
        .fat_offset
        .saturating_add(boot.fat_length.saturating_mul(u64::from(fat_count)));
    if boot.heap_offset < fats_end {
        return Err("cluster heap overlaps the FAT".into());
    }
    let bps = u64::from(boot.bytes_per_sector);
    if boot.heap_offset.saturating_mul(bps) >= source_len {
        return Err("cluster heap starts past the end of the volume".into());
    }
    if !(2..=boot.max_cluster()).contains(&boot.root_cluster) {
        return Err(format!(
            "root directory cluster {} out of range",
            boot.root_cluster
        ));
    }
    Ok(boot)
}

/// The spec's BootChecksum over sectors 0..=10, ignoring VolumeFlags and PercentInUse.
pub(super) fn boot_checksum(sectors: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in sectors.iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = (if sum & 1 == 1 { 0x8000_0000 } else { 0 }) + (sum >> 1) + u32::from(b);
    }
    sum
}

/// Reads and validates the 12-sector region whose first sector sits at `base`.
pub(super) fn read_region(
    src: &dyn BlockSource,
    base: u64,
    bps_hint: Option<u32>,
) -> Result<std::result::Result<Candidate, String>> {
    let len = src.len();
    if base.saturating_add(512) > len {
        return Ok(Err("region lies past the end of the volume".into()));
    }
    let first = read_vec(src, base, 512)?;
    let boot = match parse_fields(&first, len) {
        Ok(b) => b,
        Err(e) => return Ok(Err(e)),
    };
    if bps_hint.is_some_and(|h| h != boot.bytes_per_sector) {
        return Ok(Err(
            "sector size disagrees with the location of this region".into(),
        ));
    }
    let bps = u64::from(boot.bytes_per_sector);
    let region = read_vec(src, base, (12 * bps) as usize)?;
    let checked = &region[..(11 * bps) as usize];
    let sum = boot_checksum(checked);
    let checksum_sector = &region[(11 * bps) as usize..];
    let checksum_ok = checksum_sector
        .as_chunks::<4>()
        .0
        .iter()
        .all(|w| le32(w, 0) == sum);
    Ok(Ok(Candidate { boot, checksum_ok }))
}
