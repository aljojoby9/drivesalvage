//! NTFS boot sector (BPB) parsing and validation.

use crate::util::{u16_at, u64_at};

pub(crate) const MAX_CLUSTER_SIZE: u64 = 64 << 20;

#[derive(Debug, Clone)]
pub(crate) struct Geometry {
    pub cluster_size: u32,
    pub record_size: u32,
    pub mft_offset: u64,
    pub mftmirr_offset: Option<u64>,
    pub total_sectors: u64,
    pub bytes_per_sector: u32,
}

pub(crate) fn parse_boot(sector: &[u8], volume_len: u64) -> Result<Geometry, String> {
    if sector.len() < 0x48 {
        return Err("boot sector truncated".into());
    }
    if &sector[3..11] != b"NTFS    " {
        return Err("missing NTFS OEM signature".into());
    }
    let bps = u32::from(u16_at(sector, 11).unwrap_or(0));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return Err(format!("invalid bytes per sector {bps}"));
    }
    let cluster_size = match sector[13] {
        0 => return Err("sectors per cluster is zero".into()),
        v @ 1..=0x80 => {
            if !v.is_power_of_two() {
                return Err(format!("sectors per cluster {v} is not a power of two"));
            }
            u64::from(v) * u64::from(bps)
        }
        v => {
            let shift = 256 - u32::from(v);
            if !(9..=26).contains(&shift) {
                return Err(format!("invalid cluster size exponent {shift}"));
            }
            1u64 << shift
        }
    };
    if cluster_size < u64::from(bps) || cluster_size > MAX_CLUSTER_SIZE {
        return Err(format!("implausible cluster size {cluster_size}"));
    }
    let total_sectors = u64_at(sector, 0x28).unwrap_or(0);
    if total_sectors == 0 {
        return Err("total sector count is zero".into());
    }
    let record_size = match sector[0x40] as i8 {
        0 => return Err("MFT record size is zero".into()),
        v if v > 0 => u64::from(v as u8) * cluster_size,
        v => {
            let shift = -i32::from(v);
            if shift > 16 {
                return Err(format!("invalid record size exponent {shift}"));
            }
            1u64 << shift
        }
    };
    if !(512..=65536).contains(&record_size) || !record_size.is_power_of_two() {
        return Err(format!("implausible MFT record size {record_size}"));
    }
    let mft_lcn = u64_at(sector, 0x30).unwrap_or(0);
    let mft_offset = mft_lcn
        .checked_mul(cluster_size)
        .filter(|&o| o < volume_len)
        .ok_or_else(|| format!("MFT cluster {mft_lcn} lies outside the volume"))?;
    let mftmirr_offset = u64_at(sector, 0x38)
        .and_then(|l| l.checked_mul(cluster_size))
        .filter(|&o| o < volume_len && o != mft_offset);
    Ok(Geometry {
        cluster_size: cluster_size as u32,
        record_size: record_size as u32,
        mft_offset,
        mftmirr_offset,
        total_sectors,
        bytes_per_sector: bps,
    })
}

/// Byte offsets where a backup boot sector may live: the last sector, and the one
/// before it (some tools keep the backup inside the volume, others one sector after).
pub(crate) fn backup_candidates(volume_len: u64) -> Vec<u64> {
    let mut v = Vec::new();
    for s in [512u64, 4096] {
        for k in [1u64, 2] {
            if let Some(o) = volume_len.checked_sub(s * k) {
                if o > 0 && !v.contains(&o) {
                    v.push(o);
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> Vec<u8> {
        let mut s = vec![0u8; 512];
        s[3..11].copy_from_slice(b"NTFS    ");
        s[11..13].copy_from_slice(&512u16.to_le_bytes());
        s[13] = 8;
        s[0x28..0x30].copy_from_slice(&100_000u64.to_le_bytes());
        s[0x30..0x38].copy_from_slice(&4u64.to_le_bytes());
        s[0x38..0x40].copy_from_slice(&50u64.to_le_bytes());
        s[0x40] = 0xF6; // -10 => 1024
        s
    }

    #[test]
    fn parses_standard_geometry() {
        let g = parse_boot(&sample(), 100_000 * 512).unwrap();
        assert_eq!(g.cluster_size, 4096);
        assert_eq!(g.record_size, 1024);
        assert_eq!(g.mft_offset, 4 * 4096);
        assert_eq!(g.mftmirr_offset, Some(50 * 4096));
    }

    #[test]
    fn negative_exponent_cluster_size() {
        let mut s = sample();
        s[13] = 0xF0; // 2^16 = 64 KiB
        assert_eq!(parse_boot(&s, 1 << 30).unwrap().cluster_size, 65536);
        s[13] = 0xE6; // 2^26 = 64 MiB
        assert_eq!(parse_boot(&s, 1 << 40).unwrap().cluster_size, 64 << 20);
        s[13] = 0xE5; // 2^27 too large
        assert!(parse_boot(&s, 1 << 40).is_err());
    }

    #[test]
    fn positive_record_size_is_in_clusters() {
        let mut s = sample();
        s[0x40] = 1;
        assert_eq!(parse_boot(&s, 1 << 30).unwrap().record_size, 4096);
    }

    #[test]
    fn rejects_garbage() {
        let mut s = sample();
        s[3] = b'X';
        assert!(parse_boot(&s, 1 << 30).is_err());
        let mut s = sample();
        s[13] = 3;
        assert!(parse_boot(&s, 1 << 30).is_err());
        let mut s = sample();
        s[0x30..0x38].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(parse_boot(&s, 1 << 30).is_err());
        assert!(parse_boot(&[0u8; 512], 1 << 30).is_err());
    }
}
