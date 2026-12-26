//! exFAT reader.

mod boot;
mod dir;

use crate::dirimage::DirImage;
use crate::flat::{EntryList, FlatFs};
use crate::table::{deleted_runs, rank_copies, Chains, Geometry, Run, Table, Width};
use crate::util::{read_vec, Notes};
use boot::{read_region, Boot};
use dir::{parse_dir, RawSet, SystemEntry};
use salvage_io::{
    BlockSource, CancelToken, EntryId, EntryState, Extent, FileSystemReader, FsEntry, FsKind,
    Result, SalvageError, SharedSource,
};
use std::collections::{HashSet, VecDeque};
use std::io::Write;

/// exFAT directories may legally reach 256 MiB; beyond this much is certainly damage.
const DIR_CAP_BYTES: usize = 128 << 20;
const UPCASE_CAP_BYTES: u64 = 1 << 20;
const MAX_DEPTH: u32 = 256;

pub struct ExFatReader {
    fs: FlatFs,
}

impl ExFatReader {
    pub fn open(volume: SharedSource) -> Result<Self> {
        let mut notes = Notes::default();
        let boot = select_boot(&*volume, &mut notes)?;
        let tables = load_tables(&*volume, &boot, &mut notes)?;
        let max_cluster = tables
            .first()
            .map_or(boot.max_cluster(), |(_, t)| t.max_cluster);
        let bps = u64::from(boot.bytes_per_sector);
        let claimed = boot.volume_length.saturating_mul(bps);
        if claimed > volume.len() {
            notes.add(format!(
                "volume is {} bytes but the boot sector describes {claimed}; data past the end is treated as missing",
                volume.len()
            ));
        }
        let geom = Geometry {
            data_start: boot.heap_offset * bps,
            cluster_size: boot.cluster_size(),
            volume_len: volume.len(),
            max_cluster,
        };
        let mut builder = Builder {
            src: &*volume,
            boot: &boot,
            geom,
            chains: Chains::new(tables, max_cluster),
            notes,
            list: EntryList::default(),
            seen_dirs: HashSet::new(),
        };
        let label = builder.walk();
        let Builder { notes, list, .. } = builder;
        let fs = FlatFs::new(
            volume,
            FsKind::ExFat,
            label,
            boot.cluster_size() as u32,
            list,
            notes.finish(),
        );
        Ok(Self { fs })
    }
}

impl FileSystemReader for ExFatReader {
    fn kind(&self) -> FsKind {
        FsKind::ExFat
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

fn select_boot(src: &dyn BlockSource, notes: &mut Notes) -> Result<Boot> {
    let len = src.len();
    if len < 512 * 24 {
        return Err(SalvageError::Corrupt(format!(
            "volume is only {len} bytes, too small for exFAT"
        )));
    }
    let oem = read_vec(src, 3, 8)?;
    match &oem[..] {
        b"NTFS    " => return Err(SalvageError::NotThisFs("exFAT", "volume is NTFS".into())),
        b"MSDOS5.0" | b"mkfs.fat" => {
            return Err(SalvageError::NotThisFs(
                "exFAT",
                "volume looks like FAT".into(),
            ))
        }
        _ => {}
    }

    let main = read_region(src, 0, None)?;
    let backup = match &main {
        Ok(m) => read_region(
            src,
            12 * u64::from(m.boot.bytes_per_sector),
            Some(m.boot.bytes_per_sector),
        )?,
        Err(_) => {
            // Without a trustworthy main sector the sector size is unknown; try each.
            let mut found = Err("no valid backup boot region".to_string());
            for shift in 9..=12u32 {
                let hint = 1u32 << shift;
                if let Ok(c) = read_region(src, 12 * u64::from(hint), Some(hint))? {
                    found = Ok(c);
                    break;
                }
            }
            found
        }
    };

    match (main, backup) {
        (Ok(m), _) if m.checksum_ok => Ok(m.boot),
        (m, Ok(b)) if b.checksum_ok => {
            let why = match &m {
                Ok(_) => "boot checksum mismatch".to_string(),
                Err(e) => e.clone(),
            };
            notes.add(format!(
                "Main boot region invalid ({why}); mounted using the backup boot region"
            ));
            Ok(b.boot)
        }
        (Ok(m), _) => {
            notes.add("Boot region checksum does not match in main or backup; fields look valid so the main region is used");
            Ok(m.boot)
        }
        (Err(why), Ok(b)) => {
            notes.add(format!(
                "Main boot region invalid ({why}); using backup boot region although its checksum does not match"
            ));
            Ok(b.boot)
        }
        (Err(main_err), Err(backup_err)) => Err(SalvageError::Corrupt(format!(
            "exFAT boot regions are both invalid (main: {main_err}; backup: {backup_err})"
        ))),
    }
}

fn load_tables(
    src: &dyn BlockSource,
    boot: &Boot,
    notes: &mut Notes,
) -> Result<Vec<(usize, Table)>> {
    let bps = u64::from(boot.bytes_per_sector);
    let fat_bytes = boot.fat_length * bps;
    let wanted = Width::ExFat.bytes_for(u64::from(boot.max_cluster()) + 1);
    let read_len = wanted.min(fat_bytes);
    if read_len < wanted {
        notes.add(
            "FAT is smaller than the cluster count requires; clusters past its end are unusable",
        );
    }
    // The ActiveFat flag only matters with two FATs (TexFAT); list it first.
    let mut copies: Vec<usize> = (0..boot.fat_count as usize).collect();
    if boot.fat_count == 2 && boot.volume_flags & 1 == 1 {
        copies.swap(0, 1);
    }
    let mut tables = Vec::new();
    for &copy in &copies {
        let offset = (boot.fat_offset + copy as u64 * boot.fat_length) * bps;
        let data = read_vec(src, offset, read_len as usize)?;
        tables.push(Table::new(Width::ExFat, data, boot.max_cluster()));
    }
    let order = rank_copies(&tables);
    if order.first() != Some(&0) {
        notes.add(format!(
            "FAT #{} looks damaged; using FAT #{} instead",
            copies[0] + 1,
            copies[order[0]] + 1
        ));
    }
    let mut slots: Vec<Option<Table>> = tables.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .filter_map(|i| slots[i].take().map(|t| (copies[i], t)))
        .collect())
}

struct Task {
    first: u32,
    length: u64,
    no_fat_chain: bool,
    root: bool,
    parent: Option<EntryId>,
    deleted: bool,
    depth: u32,
}

struct Builder<'a> {
    src: &'a dyn BlockSource,
    boot: &'a Boot,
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
        let mut label = None;
        let mut queue = VecDeque::new();
        queue.push_back(Task {
            first: self.boot.root_cluster,
            length: 0,
            no_fat_chain: false,
            root: true,
            parent: None,
            deleted: false,
            depth: 0,
        });
        while let Some(task) = queue.pop_front() {
            let Some(image) = self.load_dir(&task) else {
                if task.root {
                    self.notes.add("root directory could not be read");
                }
                continue;
            };
            let parsed = parse_dir(&image.data);
            if task.root {
                label = parsed.label.clone();
                self.check_system_entries(&parsed.bitmap, &parsed.upcase);
            }
            if parsed.rejected > 0 {
                self.notes
                    .count("directory entry sets rejected as garbage", || {
                        format!("cluster {}", task.first)
                    });
            }
            for set in parsed.sets {
                self.add_entry(&task, &image, set, &mut queue);
            }
        }
        label
    }

    fn load_dir(&mut self, task: &Task) -> Option<DirImage> {
        if !self.seen_dirs.insert(task.first) {
            self.notes.count("directory cycle or cross-link", || {
                format!("cluster {}", task.first)
            });
            return None;
        }
        let cap_clusters = (DIR_CAP_BYTES as u64 / self.geom.cluster_size).max(1);
        let runs = if task.root {
            self.chains
                .choose(task.first, None, cap_clusters, &mut self.notes)
                .runs
        } else {
            let length = task.length.min(DIR_CAP_BYTES as u64);
            self.data_runs(
                task.first,
                length,
                task.no_fat_chain,
                task.deleted,
                "directory",
            )
        };
        // Claim the clusters so a second directory pointing into them is caught.
        let mut owned: Vec<Run> = Vec::new();
        'runs: for run in &runs {
            for c in run.first..run.first + run.count {
                if c != task.first && !self.seen_dirs.insert(c) {
                    self.notes
                        .count("directory chain runs into another directory", || {
                            format!("cluster {c}")
                        });
                    break 'runs;
                }
                match owned.last_mut() {
                    Some(r) if r.first + r.count == c => r.count += 1,
                    _ => owned.push(Run { first: c, count: 1 }),
                }
            }
        }
        let extents: Vec<Extent> = self.geom.extents(&owned, DIR_CAP_BYTES as u64).0;
        match DirImage::read(self.src, &extents, DIR_CAP_BYTES) {
            Ok(image) => Some(image),
            Err(e) => {
                self.notes.count("directory unreadable", || e.to_string());
                None
            }
        }
    }

    /// Cluster runs holding `length` bytes starting at `first`.
    fn data_runs(
        &mut self,
        first: u32,
        length: u64,
        no_fat_chain: bool,
        deleted: bool,
        what: &str,
    ) -> Vec<Run> {
        if length == 0 {
            return Vec::new();
        }
        let needed = length.div_ceil(self.geom.cluster_size);
        if !self.in_range(first) {
            self.notes.count("data with invalid start cluster", || {
                format!("{what} at cluster {first}")
            });
            return Vec::new();
        }
        if deleted || no_fat_chain {
            let (runs, short) = deleted_runs(None, first, needed, self.geom.max_cluster);
            if short {
                self.notes
                    .count("contiguous data runs past the last cluster", || {
                        format!("{what} at cluster {first}")
                    });
            }
            runs
        } else {
            let chain = self
                .chains
                .choose(first, Some(needed), needed, &mut self.notes);
            if chain.len < needed {
                self.notes.count(
                    "cluster chain shorter than data length (zero-filled)",
                    || {
                        format!(
                            "{what} at cluster {first} ({:?} after {} of {needed} clusters)",
                            chain.end, chain.len
                        )
                    },
                );
            }
            chain.runs
        }
    }

    fn check_system_entries(&mut self, bitmap: &Option<SystemEntry>, upcase: &Option<SystemEntry>) {
        match bitmap {
            None => self
                .notes
                .add("root directory has no allocation bitmap entry"),
            Some(b) if !self.in_range(b.first_cluster) => self
                .notes
                .add("allocation bitmap entry points outside the cluster heap"),
            Some(_) => {}
        }
        let Some(up) = upcase else {
            self.notes.add("root directory has no up-case table entry");
            return;
        };
        if !self.in_range(up.first_cluster) || up.length == 0 || up.length > UPCASE_CAP_BYTES {
            self.notes.add("up-case table entry is invalid");
            return;
        }
        let runs = self.data_runs(up.first_cluster, up.length, false, false, "up-case table");
        let (extents, _) = self.geom.extents(&runs, up.length);
        let mut table = Vec::with_capacity(up.length as usize);
        for e in extents {
            match read_vec(self.src, e.offset, e.len as usize) {
                Ok(b) => table.extend_from_slice(&b),
                Err(_) => break,
            }
        }
        let sum = table
            .iter()
            .fold(0u32, |s, &b| s.rotate_right(1).wrapping_add(u32::from(b)));
        if table.len() as u64 != up.length || sum != up.checksum {
            self.notes
                .add("up-case table failed its checksum (not needed for reading)");
        }
    }

    fn add_entry(
        &mut self,
        task: &Task,
        image: &DirImage,
        set: RawSet,
        queue: &mut VecDeque<Task>,
    ) {
        let deleted = task.deleted || set.deleted;
        let id = image.offset_of(set.index);
        let first = set.first_cluster;
        let size = if set.is_dir { 0 } else { set.data_length };

        if !set.checksum_ok {
            if deleted {
                self.notes
                    .count("deleted entry sets with bad checksum skipped", || {
                        format!("'{}'", set.name)
                    });
                return;
            }
            self.notes
                .count("entry set checksum mismatch (entry kept)", || {
                    format!("'{}'", set.name)
                });
        }
        if deleted && set.data_length > 0 && !self.in_range(first) {
            self.notes.count("deleted entries rejected as garbage", || {
                format!("'{}'", set.name)
            });
            return;
        }

        let (extents, read_limit) = if set.is_dir {
            (Vec::new(), 0)
        } else {
            let runs = self.data_runs(first, set.data_length, set.no_fat_chain, deleted, &set.name);
            let (extents, clipped) = self.geom.extents(&runs, set.data_length);
            if clipped {
                self.notes
                    .count("file data lies beyond the end of the volume", || {
                        format!("'{}'", set.name)
                    });
            }
            (extents, set.valid_length)
        };

        let pushed = self.list.push(
            FsEntry {
                id,
                parent: task.parent,
                name: set.name.clone(),
                is_dir: set.is_dir,
                size,
                modified: set.modified,
                created: set.created,
                state: if deleted {
                    EntryState::Deleted
                } else {
                    EntryState::Active
                },
                extents,
                // A fragmented file's chain is gone once it is deleted; reading it in one piece
                // is only the likeliest guess.
                location_uncertain: deleted && !set.no_fat_chain && size > self.geom.cluster_size,
            },
            read_limit,
        );
        if !pushed || !set.is_dir || set.data_length == 0 {
            return;
        }
        if !self.in_range(first) {
            self.notes
                .count("directory with invalid start cluster", || {
                    format!("'{}'", set.name)
                });
        } else if task.depth + 1 >= MAX_DEPTH {
            self.notes
                .count("directory nesting too deep", || format!("'{}'", set.name));
        } else {
            queue.push_back(Task {
                first,
                length: set.data_length,
                no_fat_chain: set.no_fat_chain,
                root: false,
                parent: Some(id),
                deleted,
                depth: task.depth + 1,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salvage_io::MemorySource;
    use std::sync::Arc;

    const SECTOR: usize = 512;
    const HEAP: usize = 25 * SECTOR;

    /// A deleted file's entries: contiguous files say so, fragmented ones relied on the FAT.
    fn deleted_file(name: char, contiguous: bool, cluster: u32, size: u64) -> [u8; 96] {
        let mut set = [0u8; 96];
        set[0] = 0x85;
        set[1] = 2;
        set[4] = 0x20;
        set[32] = 0xC0;
        set[33] = if contiguous { 3 } else { 1 };
        set[35] = 1;
        set[40..48].copy_from_slice(&size.to_le_bytes());
        set[52..56].copy_from_slice(&cluster.to_le_bytes());
        set[56..64].copy_from_slice(&size.to_le_bytes());
        set[64] = 0xC1;
        set[66] = name as u8;
        let sum = dir::set_checksum(&set);
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        for at in [0, 32, 64] {
            set[at] &= 0x7F;
        }
        set
    }

    #[test]
    fn deleted_fragmented_file_is_flagged() {
        let mut v = vec![0u8; HEAP + 100 * SECTOR];
        v[3..11].copy_from_slice(b"EXFAT   ");
        v[72..80].copy_from_slice(&125u64.to_le_bytes());
        for (at, value) in [(80, 24u32), (84, 1), (88, 25), (92, 100), (96, 2)] {
            v[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        v[108] = 9;
        v[110] = 1;
        v[510..512].copy_from_slice(&[0x55, 0xAA]);
        v[24 * SECTOR + 8..24 * SECTOR + 12].fill(0xFF);
        let sets = [
            deleted_file('a', true, 10, 1500),
            deleted_file('b', false, 20, 1500),
            deleted_file('c', false, 30, 400),
        ];
        v[HEAP..HEAP + 288].copy_from_slice(&sets.concat());

        let fs = ExFatReader::open(Arc::new(MemorySource::new(v, "vol"))).unwrap();
        let got: Vec<_> = fs
            .entries()
            .iter()
            .map(|e| (e.name.as_str(), e.location_uncertain))
            .collect();
        assert_eq!(got, [("a", false), ("b", true), ("c", false)]);
    }
}
