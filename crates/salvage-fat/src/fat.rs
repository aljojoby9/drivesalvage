//! FAT12/16/32 reader.

use crate::bpb::Bpb;
use crate::dir::{parse_dir, NameSource, RawEntry};
use crate::dirimage::DirImage;
use crate::flat::{EntryList, FlatFs};
use crate::table::{contiguous_run, rank_copies, Chains, Geometry, Run, Table};
use crate::util::{read_vec, Notes};
use salvage_io::{
    BlockSource, CancelToken, EntryId, EntryState, Extent, FileSystemReader, FsEntry, FsKind,
    PatchedSource, Result, SalvageError, SharedSource,
};
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::Arc;

/// FAT directories hold at most 65536 entries (2 MiB); anything larger is damage.
const DIR_CAP_BYTES: usize = 4 << 20;
const MAX_DEPTH: u32 = 256;
/// Clusters examined past the first when guessing the extent of a deleted directory.
const DELETED_DIR_MAX_CLUSTERS: u32 = 32;

pub struct FatReader {
    fs: FlatFs,
}

impl FatReader {
    pub fn open(volume: SharedSource) -> Result<Self> {
        let mut notes = Notes::default();
        let (src, bpb) = select_boot_sector(volume, &mut notes)?;
        for w in &bpb.warnings {
            notes.add(w.clone());
        }
        let claimed = bpb
            .total_sectors
            .saturating_mul(u64::from(bpb.bytes_per_sector));
        if claimed > src.len() {
            notes.add(format!(
                "volume is {} bytes but the boot sector describes {claimed}; data past the end is treated as missing",
                src.len()
            ));
        }
        let tables = load_tables(&*src, &bpb, &mut notes)?;
        let max_cluster = tables
            .first()
            .map_or(bpb.max_cluster(), |(_, t)| t.max_cluster);
        let chains = Chains::new(tables, max_cluster);
        let geom = Geometry {
            data_start: bpb.data_start(),
            cluster_size: bpb.cluster_size(),
            volume_len: src.len(),
            max_cluster,
        };
        let mut builder = Builder {
            src: &*src,
            bpb: &bpb,
            geom,
            chains,
            notes,
            list: EntryList::default(),
            seen_dirs: HashSet::new(),
        };
        let label = builder.walk();
        let Builder { notes, list, .. } = builder;
        let fs = FlatFs::new(
            src,
            bpb.kind,
            label.or_else(|| bpb.label.clone()),
            bpb.cluster_size() as u32,
            list,
            notes.finish(),
        );
        Ok(Self { fs })
    }
}

impl FileSystemReader for FatReader {
    fn kind(&self) -> FsKind {
        self.fs.kind
    }

    fn label(&self) -> Option<String> {
        self.fs.label.clone()
    }

    fn cluster_size(&self) -> u32 {
        self.fs.cluster_size
    }

    fn entries(&self) -> &[FsEntry] {
        &self.fs.list.entries
    }

    fn notes(&self) -> &[String] {
        &self.fs.notes
    }

    fn read_file(&self, id: EntryId, out: &mut dyn Write, cancel: &CancelToken) -> Result<u64> {
        self.fs.read_file(id, out, cancel)
    }
}

/// Picks the primary BPB or, for FAT32, the backup copy patched over sector 0.
fn select_boot_sector(volume: SharedSource, notes: &mut Notes) -> Result<(SharedSource, Bpb)> {
    let len = volume.len();
    if len < 512 {
        return Err(SalvageError::Corrupt(format!(
            "volume is only {len} bytes, smaller than a sector"
        )));
    }
    let head = read_vec(&*volume, 0, 512)?;
    let primary_error = match Bpb::parse(&head, len) {
        Ok(bpb) => return Ok((volume, bpb)),
        Err(why) => why,
    };
    match &head[3..11] {
        b"NTFS    " => return Err(SalvageError::NotThisFs("FAT", "volume is NTFS".into())),
        b"EXFAT   " => return Err(SalvageError::NotThisFs("FAT", "volume is exFAT".into())),
        _ => {}
    }

    // Only FAT32 keeps a backup. If the primary is zeroed its BkBootSec field is lost,
    // so also try the conventional sector 6.
    let hinted = le_backup_hint(&head);
    let mut candidates = vec![6u64];
    candidates.extend(hinted.filter(|&h| h != 6));
    for bps in [512u64, 1024, 2048, 4096] {
        for &sector in &candidates {
            let offset = sector * bps;
            if offset + bps > len {
                continue;
            }
            let bytes = read_vec(&*volume, offset, bps as usize)?;
            let Ok(bpb) = Bpb::parse(&bytes, len) else {
                continue;
            };
            if bpb.kind == FsKind::Fat32
                && u64::from(bpb.bytes_per_sector) == bps
                && u64::from(bpb.reserved_sectors) > sector
            {
                notes.add(format!(
                    "Primary boot sector invalid ({primary_error}); mounted using backup at sector {sector}"
                ));
                let patched = PatchedSource::new(volume).with_patch(0, bytes);
                return Ok((Arc::new(patched), bpb));
            }
        }
    }
    Err(SalvageError::Corrupt(format!(
        "boot sector is invalid ({primary_error}) and no valid FAT32 backup boot sector was found"
    )))
}

fn le_backup_hint(head: &[u8]) -> Option<u64> {
    let v = u64::from(u16::from_le_bytes([head[50], head[51]]));
    (1..=0x400).contains(&v).then_some(v)
}

fn load_tables(src: &dyn BlockSource, bpb: &Bpb, notes: &mut Notes) -> Result<Vec<(usize, Table)>> {
    let width = bpb.width();
    let entries_wanted = u64::from(bpb.max_cluster()) + 1;
    let fat_bytes = bpb.fat_sectors * u64::from(bpb.bytes_per_sector);
    let wanted = width.bytes_for(entries_wanted);
    let read_len = wanted.min(fat_bytes);
    if read_len < wanted {
        notes.add(
            "FAT is smaller than the cluster count requires; clusters past its end are unusable",
        );
    }
    let mut tables = Vec::new();
    for copy in 0..bpb.fat_count {
        let data = read_vec(src, bpb.fat_offset(copy), read_len as usize)?;
        tables.push(Table::new(width, data, bpb.max_cluster()));
    }
    let order = rank_copies(&tables);
    if order.first() != Some(&0) {
        notes.add(format!(
            "FAT #1 looks damaged; using FAT #{} as the primary allocation table",
            order[0] + 1
        ));
    }
    let mut slots: Vec<Option<Table>> = tables.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .filter_map(|i| slots[i].take().map(|t| (i, t)))
        .collect())
}

#[derive(Clone, Copy)]
enum DirLoc {
    FixedRoot,
    Chain(u32),
}

struct Task {
    loc: DirLoc,
    parent: Option<EntryId>,
    /// The directory itself, or an ancestor, is deleted: nothing in it can be trusted
    /// to have an intact chain.
    deleted: bool,
    depth: u32,
}

struct Builder<'a> {
    src: &'a dyn BlockSource,
    bpb: &'a Bpb,
    geom: Geometry,
    chains: Chains,
    notes: Notes,
    list: EntryList,
    seen_dirs: HashSet<u32>,
}

impl Builder<'_> {
    fn in_range(&self, cluster: u32) -> bool {
        cluster >= 2 && cluster <= self.geom.max_cluster
    }

    fn walk(&mut self) -> Option<String> {
        let fat32 = self.bpb.kind == FsKind::Fat32;
        let root = if fat32 {
            let mut c = self.bpb.root_cluster;
            if !self.in_range(c) {
                self.notes.add(format!(
                    "root cluster {c} is out of range; assuming cluster 2"
                ));
                c = 2;
            }
            DirLoc::Chain(c)
        } else {
            DirLoc::FixedRoot
        };
        let mut label = None;
        let mut queue = VecDeque::new();
        queue.push_back(Task {
            loc: root,
            parent: None,
            deleted: false,
            depth: 0,
        });
        let mut first = true;
        while let Some(task) = queue.pop_front() {
            let Some(image) = self.load_dir(&task) else {
                if first {
                    self.notes.add("root directory could not be read");
                }
                first = false;
                continue;
            };
            let parsed = parse_dir(&image.data, fat32);
            if first {
                label = parsed.label.clone();
            }
            if task.deleted {
                // A deleted directory's clusters may already belong to someone else;
                // its own "." entry is the proof that they still hold it.
                if let DirLoc::Chain(c) = task.loc {
                    if parsed.dot_cluster != Some(c) {
                        self.notes
                            .count("deleted directory contents overwritten", || {
                                format!("cluster {c}")
                            });
                        continue;
                    }
                }
            }
            first = false;
            if parsed.rejected > 0 {
                self.notes
                    .count("directory entries rejected as garbage", || {
                        format!("byte offset {}", image.offset_of(0))
                    });
            }
            for raw in parsed.entries {
                self.add_entry(&task, &image, raw, &mut queue);
            }
        }
        label
    }

    fn load_dir(&mut self, task: &Task) -> Option<DirImage> {
        let extents: Vec<Extent> = match task.loc {
            DirLoc::FixedRoot => {
                let offset = self.bpb.root_dir_offset();
                if offset >= self.geom.volume_len {
                    return None;
                }
                let len = self.bpb.root_dir_len().min(self.geom.volume_len - offset);
                vec![Extent { offset, len }]
            }
            DirLoc::Chain(first) => {
                if !self.seen_dirs.insert(first) {
                    self.notes.count("directory cycle or cross-link", || {
                        format!("cluster {first}")
                    });
                    return None;
                }
                let runs = if task.deleted {
                    self.guess_deleted_dir(first)
                } else {
                    self.live_dir_runs(first)
                };
                self.geom.extents(&runs, DIR_CAP_BYTES as u64).0
            }
        };
        match DirImage::read(self.src, &extents, DIR_CAP_BYTES) {
            Ok(image) => Some(image),
            Err(e) => {
                self.notes.count("directory unreadable", || e.to_string());
                None
            }
        }
    }

    /// Follows a live directory's chain, never revisiting a cluster another directory owns.
    fn live_dir_runs(&mut self, first: u32) -> Vec<Run> {
        let cap = (DIR_CAP_BYTES as u64 / self.geom.cluster_size).max(1);
        let chain = self.chains.choose(first, None, cap, &mut self.notes);
        let mut kept: Vec<Run> = Vec::new();
        'runs: for run in &chain.runs {
            for c in run.first..run.first + run.count {
                if c != first && !self.seen_dirs.insert(c) {
                    self.notes
                        .count("directory chain runs into another directory", || {
                            format!("cluster {c}")
                        });
                    break 'runs;
                }
                match kept.last_mut() {
                    Some(r) if r.first + r.count == c => r.count += 1,
                    _ => kept.push(Run { first: c, count: 1 }),
                }
            }
        }
        kept
    }

    fn read_cluster(&self, cluster: u32) -> Option<Vec<u8>> {
        let offset = self.geom.cluster_offset(cluster);
        if offset >= self.geom.volume_len {
            return None;
        }
        let len = self.geom.cluster_size.min(self.geom.volume_len - offset) as usize;
        read_vec(self.src, offset, len).ok()
    }

    /// FAT entries of a deleted directory are zeroed, so extend from its first cluster
    /// over following free clusters that still look like directory data.
    fn guess_deleted_dir(&mut self, first: u32) -> Vec<Run> {
        let mut count = 1u32;
        let fat32 = self.bpb.kind == FsKind::Fat32;
        while count < DELETED_DIR_MAX_CLUSTERS {
            let last = first + count - 1;
            let Some(bytes) = self.read_cluster(last) else {
                break;
            };
            if bytes.as_chunks::<32>().0.iter().any(|e| e[0] == 0) {
                break;
            }
            let next = last + 1;
            let free = self
                .chains
                .tables
                .first()
                .is_some_and(|(_, t)| t.is_free(next));
            if next > self.geom.max_cluster || !free || self.seen_dirs.contains(&next) {
                break;
            }
            let plausible = self.read_cluster(next).is_some_and(|b| {
                let p = parse_dir(&b, fat32);
                p.rejected == 0 && !p.entries.is_empty()
            });
            if !plausible {
                break;
            }
            count += 1;
        }
        vec![Run { first, count }]
    }

    fn file_extents(&mut self, raw: &RawEntry, deleted: bool, id: EntryId) -> Vec<Extent> {
        let size = u64::from(raw.size);
        if size == 0 {
            return Vec::new();
        }
        let needed = size.div_ceil(self.geom.cluster_size);
        let first = raw.first_cluster;
        if !self.in_range(first) {
            self.notes.count("file with invalid start cluster", || {
                format!("'{}' (entry at {id})", raw.name)
            });
            return Vec::new();
        }
        let runs = if deleted {
            let (runs, short) = contiguous_run(first, needed, self.geom.max_cluster);
            if short {
                self.notes
                    .count("deleted file runs past the last cluster", || {
                        format!("'{}'", raw.name)
                    });
            }
            runs
        } else {
            let chain = self
                .chains
                .choose(first, Some(needed), needed, &mut self.notes);
            if chain.len < needed {
                self.notes
                    .count("cluster chain shorter than file size (zero-filled)", || {
                        format!(
                            "'{}' ({:?} after {} of {needed} clusters)",
                            raw.name, chain.end, chain.len
                        )
                    });
            }
            chain.runs
        };
        let (extents, clipped) = self.geom.extents(&runs, size);
        if clipped {
            self.notes
                .count("file data lies beyond the end of the volume", || {
                    format!("'{}'", raw.name)
                });
        }
        extents
    }

    fn add_entry(
        &mut self,
        task: &Task,
        image: &DirImage,
        raw: RawEntry,
        queue: &mut VecDeque<Task>,
    ) {
        let deleted = task.deleted || raw.deleted;
        let id = image.offset_of(raw.index);
        let first = raw.first_cluster;
        if deleted {
            let plausible = if raw.is_dir || raw.size > 0 {
                self.in_range(first)
            } else {
                first == 0 || self.in_range(first)
            };
            if !plausible {
                self.notes.count("deleted entries rejected as garbage", || {
                    format!("'{}'", raw.name)
                });
                return;
            }
        }
        if raw.name_source == NameSource::LongNameRejected && !deleted {
            self.notes.count(
                "long file name failed checksum validation (8.3 name used)",
                || format!("'{}'", raw.name),
            );
        }
        let extents = if raw.is_dir {
            Vec::new()
        } else {
            self.file_extents(&raw, deleted, id)
        };
        let pushed = self.list.push(
            FsEntry {
                id,
                parent: task.parent,
                name: raw.name.clone(),
                is_dir: raw.is_dir,
                size: u64::from(raw.size),
                modified: raw.modified,
                created: raw.created,
                state: if deleted {
                    EntryState::Deleted
                } else {
                    EntryState::Active
                },
                extents,
            },
            u64::MAX,
        );
        if !pushed || !raw.is_dir {
            return;
        }
        if !self.in_range(first) {
            self.notes
                .count("directory with invalid start cluster", || {
                    format!("'{}'", raw.name)
                });
        } else if task.depth + 1 >= MAX_DEPTH {
            self.notes
                .count("directory nesting too deep", || format!("'{}'", raw.name));
        } else {
            queue.push_back(Task {
                loc: DirLoc::Chain(first),
                parent: Some(id),
                deleted,
                depth: task.depth + 1,
            });
        }
    }
}
