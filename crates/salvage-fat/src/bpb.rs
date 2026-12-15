//! FAT12/16/32 BIOS parameter block parsing and validation.

use crate::table::Width;
use crate::util::{cp437, le16, le32};
use salvage_io::FsKind;

#[derive(Debug, Clone)]
pub(crate) struct Bpb {
    pub kind: FsKind,
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub reserved_sectors: u32,
    pub fat_count: u32,
    pub root_entries: u32,
    pub total_sectors: u64,
    pub fat_sectors: u64,
    pub root_cluster: u32,
    pub cluster_count: u32,
    pub label: Option<String>,
    /// Inconsistencies that did not stop the volume from being used.
    pub warnings: Vec<String>,
}

impl Bpb {
    pub fn width(&self) -> Width {
        match self.kind {
            FsKind::Fat12 => Width::Fat12,
            FsKind::Fat16 => Width::Fat16,
            _ => Width::Fat32,
        }
    }

    pub fn cluster_size(&self) -> u64 {
        u64::from(self.bytes_per_sector) * u64::from(self.sectors_per_cluster)
    }

    pub fn fat_offset(&self, copy: u32) -> u64 {
        (u64::from(self.reserved_sectors) + u64::from(copy) * self.fat_sectors)
            * u64::from(self.bytes_per_sector)
    }

    pub fn root_dir_offset(&self) -> u64 {
        self.fat_offset(self.fat_count)
    }

    pub fn root_dir_len(&self) -> u64 {
        u64::from(self.root_entries) * 32
    }

    pub fn data_start(&self) -> u64 {
        self.root_dir_offset() + self.root_dir_sectors() * u64::from(self.bytes_per_sector)
    }

    fn root_dir_sectors(&self) -> u64 {
        let bps = u64::from(self.bytes_per_sector);
        self.root_dir_len().div_ceil(bps)
    }

    pub fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }

    /// Validates `sector` (the first sector of the volume or a backup of it).
    pub fn parse(sector: &[u8], volume_len: u64) -> Result<Bpb, String> {
        if sector.len() < 512 {
            return Err("boot sector shorter than 512 bytes".into());
        }
        if sector[0] != 0xEB && sector[0] != 0xE9 {
            return Err(format!("bad jump instruction byte {:#04x}", sector[0]));
        }
        if sector[510] != 0x55 || sector[511] != 0xAA {
            return Err("missing 0x55AA boot signature".into());
        }
        let bps = u32::from(le16(sector, 11));
        if !(512..=4096).contains(&bps) || !bps.is_power_of_two() {
            return Err(format!("invalid bytes per sector {bps}"));
        }
        let spc = u32::from(sector[13]);
        if spc == 0 || !spc.is_power_of_two() {
            return Err(format!("invalid sectors per cluster {spc}"));
        }
        let reserved = u32::from(le16(sector, 14));
        if reserved == 0 {
            return Err("reserved sector count is zero".into());
        }
        let fat_count = u32::from(sector[16]);
        if !(1..=4).contains(&fat_count) {
            return Err(format!("invalid FAT count {fat_count}"));
        }
        let root_entries = u32::from(le16(sector, 17));
        let total16 = u64::from(le16(sector, 19));
        let total32 = u64::from(le32(sector, 32));
        let total_sectors = if total16 != 0 { total16 } else { total32 };
        let fat16 = u64::from(le16(sector, 22));
        let layout32 = fat16 == 0;
        let fat_sectors = if layout32 {
            u64::from(le32(sector, 36))
        } else {
            fat16
        };
        if total_sectors == 0 {
            return Err("total sector count is zero".into());
        }
        if fat_sectors == 0 {
            return Err("FAT size is zero".into());
        }
        if layout32 && root_entries != 0 {
            return Err("FAT32 layout with a fixed root directory".into());
        }
        if !layout32 && root_entries == 0 {
            return Err("FAT12/16 layout without a root directory".into());
        }

        let bps64 = u64::from(bps);
        let root_sectors = (u64::from(root_entries) * 32).div_ceil(bps64);
        let meta_sectors = u64::from(reserved) + u64::from(fat_count) * fat_sectors + root_sectors;
        if meta_sectors >= total_sectors {
            return Err("metadata area is not smaller than the volume".into());
        }
        if meta_sectors * bps64 > volume_len {
            return Err("metadata area extends past the end of the volume".into());
        }
        let cluster_count = (total_sectors - meta_sectors) / u64::from(spc);
        if cluster_count == 0 || cluster_count > 0x0FFF_FFF5 {
            return Err(format!("implausible cluster count {cluster_count}"));
        }
        let cluster_count = cluster_count as u32;

        let mut warnings = Vec::new();
        let by_count = if cluster_count < 4085 {
            FsKind::Fat12
        } else if cluster_count < 65525 {
            FsKind::Fat16
        } else {
            FsKind::Fat32
        };
        // The two layouts differ on disk, so a FAT32 BPB cannot be read as FAT16 or
        // vice versa; only FAT12 versus FAT16 is decided by the cluster count alone.
        let kind = match (layout32, by_count) {
            (true, FsKind::Fat32) => FsKind::Fat32,
            (true, _) => {
                warnings.push(format!(
                    "FAT32 layout but only {cluster_count} clusters; treated as FAT32"
                ));
                FsKind::Fat32
            }
            (false, FsKind::Fat32) => {
                warnings.push(format!(
                    "FAT12/16 layout with {cluster_count} clusters; treated as FAT16"
                ));
                FsKind::Fat16
            }
            (false, k) => k,
        };

        let (label_at, sig_at) = if layout32 { (71, 66) } else { (43, 38) };
        let label = (sector[sig_at] == 0x29)
            .then(|| decode_label(&sector[label_at..label_at + 11]))
            .flatten()
            .filter(|l| l != "NO NAME");

        Ok(Bpb {
            kind,
            bytes_per_sector: bps,
            sectors_per_cluster: spc,
            reserved_sectors: reserved,
            fat_count,
            root_entries,
            total_sectors,
            fat_sectors,
            root_cluster: if layout32 { le32(sector, 44) } else { 0 },
            cluster_count,
            label,
            warnings,
        })
    }
}

pub(crate) fn decode_label(raw: &[u8]) -> Option<String> {
    let s: String = raw.iter().map(|&b| cp437(b)).collect();
    let s = s.trim_end_matches([' ', '\0']).to_string();
    (!s.is_empty() && !s.chars().any(|c| (c as u32) < 0x20)).then_some(s)
}
