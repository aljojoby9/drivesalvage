//! Volume detection: partition tables first, then (optionally) a surface scan.

mod deep;
mod gpt;
mod mbr;

use crate::probe::{parse_boot, BootInfo};
use crate::progress::Throttle;
use salvage_io::model::{
    CarveOptions, CarvedFile, DetectOptions, DetectedVolume, ScanProgress, VolumeOrigin,
};
use salvage_io::{BlockSource, CancelToken, FsKind, Result, SalvageError};

/// A partition-table entry before filesystem probing.
pub(crate) struct Candidate {
    pub start: u64,
    pub len: u64,
    pub number: Option<u32>,
    pub description: String,
    pub origin: VolumeOrigin,
}

pub fn detect_volumes(
    src: &dyn BlockSource,
    opts: &DetectOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    cancel: &CancelToken,
) -> Result<Vec<DetectedVolume>> {
    let disk_len = src.len();
    let mut throttle = Throttle::new();
    progress(&ScanProgress {
        position: 0,
        total: disk_len,
        found: 0,
    });
    cancel.check()?;

    let mut volumes = table_volumes(src, disk_len)?;
    cancel.check()?;
    progress(&ScanProgress {
        position: 0,
        total: disk_len,
        found: volumes.len() as u64,
    });

    if opts.deep || (volumes.is_empty() && !opts.tables_only) {
        let found = deep::scan(src, &volumes, progress, &mut throttle, cancel)?;
        volumes.extend(found);
    }
    volumes.sort_by_key(|v| (v.offset, v.partition_number.unwrap_or(0)));
    progress(&ScanProgress {
        position: disk_len,
        total: disk_len,
        found: volumes.len() as u64,
    });
    Ok(volumes)
}

/// Searches the whole surface once for both files (by content) and lost partitions.
///
/// Returns the partitions not already in `known`, together with how the scan ended. Those
/// partitions and `files` include everything seen before an error or cancellation.
pub fn deep_scan(
    src: &dyn BlockSource,
    known: &[DetectedVolume],
    opts: &CarveOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    files: &mut Vec<CarvedFile>,
    cancel: &CancelToken,
) -> (Vec<DetectedVolume>, Result<()>) {
    let mut finder = deep::BootFinder::default();
    let result = crate::carve::carve_with(
        src,
        opts,
        &mut |pos, data| finder.look_at(pos, data),
        progress,
        files,
        cancel,
    );
    (finder.volumes(src, known), result)
}

fn read_prefix(src: &dyn BlockSource, offset: u64, want: usize) -> Result<Vec<u8>> {
    let avail = src.len().saturating_sub(offset).min(want as u64) as usize;
    let mut buf = vec![0u8; avail];
    src.read_exact_at(offset, &mut buf)
        .map_err(|source| SalvageError::IoAt { offset, source })?;
    Ok(buf)
}

fn table_volumes(src: &dyn BlockSource, disk_len: u64) -> Result<Vec<DetectedVolume>> {
    let sector0 = read_prefix(src, 0, 4096)?;
    if sector0.len() < 512 {
        return Ok(Vec::new());
    }

    // A FAT/NTFS/exFAT boot sector also ends in 55AA, so it must be ruled out first.
    if let Some(info) = parse_boot(&sector0) {
        return Ok(vec![DetectedVolume {
            offset: 0,
            len: info.volume_bytes.min(disk_len),
            fs_hint: Some(info.kind),
            origin: VolumeOrigin::WholeDevice,
            partition_number: None,
            description: format!("{} (no partition table)", info.kind.display_name()),
        }]);
    }

    let src_ss = match src.sector_size() {
        512 | 4096 => src.sector_size(),
        _ => 512,
    };
    let entries = mbr::parse_sector(&sector0);
    let protective = entries
        .as_ref()
        .is_some_and(|e| e.iter().any(|x| x.kind == 0xEE));
    // A wiped MBR with an intact GPT is common, so GPT is also tried when the MBR is absent.
    let gpt_table = if protective || entries.is_none() {
        gpt::read(src, disk_len, src_ss)?
    } else {
        None
    };

    let (candidates, ss_used) = match (gpt_table, entries) {
        (Some(table), _) => (table.candidates, table.sector_size),
        (None, Some(entries)) => {
            let ss = mbr::pick_sector_size(src, &entries, src_ss, disk_len);
            (mbr::candidates(src, &entries, ss, disk_len), ss)
        }
        (None, None) => (Vec::new(), src_ss),
    };

    Ok(candidates
        .into_iter()
        .filter_map(|c| finish(src, c, ss_used, disk_len))
        .collect())
}

/// Validates a table entry against the disk, probes its filesystem and falls back to
/// backup boot sectors when the first sector is unreadable or damaged.
fn finish(src: &dyn BlockSource, c: Candidate, ss: u32, disk_len: u64) -> Option<DetectedVolume> {
    if c.start >= disk_len || c.len == 0 {
        log::warn!(
            "partition entry at byte {} is outside the disk; skipped",
            c.start
        );
        return None;
    }
    let mut len = c.len;
    let mut description = c.description;
    if c.start.saturating_add(len) > disk_len {
        len = disk_len - c.start;
        description.push_str(" [entry extends past end of disk; truncated]");
    }

    let mut fs_hint = None;
    let mut first = [0u8; 512];
    if src.read_exact_at(c.start, &mut first).is_ok() {
        fs_hint = parse_boot(&first).map(|b| b.kind);
    }
    if fs_hint.is_none() {
        if let Some(info) = backup_boot(src, c.start, len, ss) {
            fs_hint = Some(info.kind);
            description.push_str(" [primary boot sector damaged; backup used]");
        }
    }
    Some(DetectedVolume {
        offset: c.start,
        len,
        fs_hint,
        origin: c.origin,
        partition_number: c.number,
        description,
    })
}

/// Looks for a backup boot sector where the volume's filesystem would keep one:
/// the last sector (NTFS), sector 6 (FAT32) or sector 12 (exFAT).
fn backup_boot(src: &dyn BlockSource, start: u64, len: u64, ss: u32) -> Option<BootInfo> {
    let mut sizes = vec![ss as u64, 512, 4096];
    sizes.dedup();
    let mut buf = [0u8; 512];
    for bps in sizes {
        let mut spots = vec![
            (start + 6 * bps, FsKind::Fat32),
            (start + 12 * bps, FsKind::ExFat),
        ];
        if len >= bps {
            spots.push((start + len - bps, FsKind::Ntfs));
        }
        for (at, expect) in spots {
            if src.read_exact_at(at, &mut buf).is_err() {
                continue;
            }
            let Some(info) = parse_boot(&buf) else {
                continue;
            };
            if info.kind != expect || info.bytes_per_sector as u64 != bps {
                continue;
            }
            let consistent = match info.backup_offset {
                Some(off) => start + off == at,
                None => false,
            };
            if consistent {
                return Some(info);
            }
        }
    }
    None
}
