//! Surface scan for boot sectors of volumes whose partition table is gone.

use crate::probe::{parse_boot, verify_layout, BootInfo};
use crate::progress::Throttle;
use salvage_io::model::{DetectedVolume, ScanProgress, VolumeOrigin};
use salvage_io::{BlockSource, CancelToken, Result, SalvageError};
use std::collections::HashSet;

const CHUNK: usize = 4 << 20;
const SECTOR: usize = 512;
/// Upper bound on remembered hits so a disk full of boot-sector lookalikes stays bounded.
const MAX_HITS: usize = 100_000;

pub(super) fn scan(
    src: &dyn BlockSource,
    known: &[DetectedVolume],
    progress: &mut dyn FnMut(&ScanProgress),
    throttle: &mut Throttle,
    cancel: &CancelToken,
) -> Result<Vec<DetectedVolume>> {
    let total = src.len();
    let mut buf = vec![0u8; CHUNK];
    let mut hits: Vec<(u64, BootInfo)> = Vec::new();
    let mut pos = 0u64;
    while pos < total {
        cancel.check()?;
        let want = (total - pos).min(CHUNK as u64) as usize;
        src.read_exact_at(pos, &mut buf[..want])
            .map_err(|source| SalvageError::IoAt {
                offset: pos,
                source,
            })?;
        for (i, sector) in buf[..want].as_chunks::<SECTOR>().0.iter().enumerate() {
            if sector[510] == 0x55 && sector[511] == 0xAA && hits.len() < MAX_HITS {
                if let Some(info) = parse_boot(sector) {
                    hits.push((pos + (i * SECTOR) as u64, info));
                }
            }
        }
        pos += want as u64;
        if throttle.due() {
            progress(&ScanProgress {
                position: pos,
                total,
                found: (known.len() + hits.len()) as u64,
            });
        }
    }
    Ok(resolve(src, known, &hits, total))
}

/// Decides, per boot-sector hit, whether it is a volume's first sector or its backup
/// copy, then drops duplicates and volumes nested inside others.
fn resolve(
    src: &dyn BlockSource,
    known: &[DetectedVolume],
    hits: &[(u64, BootInfo)],
    disk_len: u64,
) -> Vec<DetectedVolume> {
    let mut starts: HashSet<u64> = known.iter().map(|v| v.offset).collect();
    let mut kept: Vec<(u64, u64)> = known.iter().map(|v| (v.offset, v.len)).collect();
    let mut out = Vec::new();

    for (pos, info) in hits {
        let fits = |s: u64| {
            s.checked_add(info.min_extent())
                .is_some_and(|e| e <= disk_len)
        };
        let backup_start = info
            .backup_offset
            .and_then(|o| pos.checked_sub(o))
            .filter(|&s| fits(s));
        let (start, via_backup) = match (fits(*pos), backup_start) {
            (false, None) => continue,
            (true, None) => (*pos, false),
            (false, Some(b)) => (b, true),
            (true, Some(b)) => {
                if verify_layout(src, *pos, info) {
                    (*pos, false)
                } else if verify_layout(src, b, info) {
                    (b, true)
                } else {
                    (*pos, false)
                }
            }
        };
        if starts.contains(&start) {
            continue;
        }
        let len = info.volume_bytes.min(disk_len - start);
        if kept
            .iter()
            .any(|&(s, l)| start > s && start < s.saturating_add(l))
        {
            continue;
        }
        starts.insert(start);
        kept.push((start, len));
        let note = if via_backup {
            ", from backup boot sector"
        } else {
            ""
        };
        out.push(DetectedVolume {
            offset: start,
            len,
            fs_hint: Some(info.kind),
            origin: VolumeOrigin::SignatureScan,
            partition_number: None,
            description: format!("{} (signature scan{note})", info.kind.display_name()),
        });
    }
    out
}
