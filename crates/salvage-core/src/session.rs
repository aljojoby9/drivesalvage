use crate::recover::{RecoverOptions, RecoveryProgress, RecoveryReport};
use crate::Result;
use salvage_io::model::{
    CarveOptions, CarvedFile, DetectOptions, DetectedVolume, DeviceInfo, ScanProgress,
};
use salvage_io::{
    BadSectorMap, BlockSource, ByteRange, CancelToken, EntryId, EntryState, FileSource,
    FileSystemReader, FsEntry, FsKind, SalvageError, SharedSource, SubSource, TolerantSource,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub description: String,
    pub size: u64,
    /// The physical device this data comes from (directly, or via an image of it).
    pub device: Option<DeviceInfo>,
    /// Set when the session reads from an image file instead of the device.
    pub image_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub detect: DetectOptions,
    /// Run signature-based file carving over the whole source (finds files when the
    /// filesystem is destroyed). Slow: reads every sector.
    pub carve: bool,
    /// Leave out the space of files that are already listed with their names, on volumes
    /// that show no damage. Much faster on a full drive.
    pub carve_only_unlisted: bool,
    pub carve_options: CarveOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPhase {
    DetectingVolumes,
    ReadingFilesystem { volume: usize },
    DeepScan,
}

#[derive(Debug, Clone)]
pub struct ScanUpdate {
    pub phase: ScanPhase,
    pub progress: Option<ScanProgress>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileRef {
    /// An entry of a mounted volume. Selecting a directory selects its whole subtree.
    Entry { volume: usize, id: EntryId },
    /// Index into [`Session::carved`].
    Carved { index: usize },
}

/// Kept for API completeness: a node in a volume tree as the UI renders it.
#[derive(Debug, Clone, Copy)]
pub struct TreeNode {
    pub entry_index: usize,
    pub depth: usize,
}

/// How many files there are, and their size in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub bytes: u64,
    /// How many of `files` are deleted ones.
    pub deleted: u64,
}

impl Totals {
    fn of(e: &FsEntry) -> Self {
        if e.is_dir {
            return Self::default();
        }
        Self {
            files: 1,
            bytes: e.size,
            deleted: u64::from(e.state == EntryState::Deleted),
        }
    }

    fn add(&mut self, other: Totals) {
        self.files += other.files;
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.deleted += other.deleted;
    }
}

/// The folder tree over a flat entry list, kept as sorted lists because a volume can hold
/// millions of entries. All positions are indices into that entry list.
#[derive(Default)]
struct Tree {
    by_id: Vec<usize>,
    /// Entries grouped by folder, in display order within each.
    listing: Vec<usize>,
    /// Sorted by id; the root comes first.
    folders: Vec<Folder>,
}

struct Folder {
    id: Option<EntryId>,
    /// Its entries in `Tree::listing`.
    range: std::ops::Range<usize>,
    /// Everything below it, at any depth.
    totals: Totals,
}

impl Tree {
    fn new(entries: &[FsEntry]) -> Self {
        let mut by_id: Vec<usize> = (0..entries.len()).collect();
        by_id.sort_by_key(|&i| entries[i].id);
        let mut tree = Self {
            by_id,
            ..Self::default()
        };
        // A parent id that points nowhere would hide the entry; show it at the root.
        let parents: Vec<Option<EntryId>> = entries
            .iter()
            .map(|e| e.parent.filter(|&p| tree.find(entries, p).is_some()))
            .collect();
        let mut listing: Vec<usize> = (0..entries.len()).collect();
        listing.sort_by_key(|&i| parents[i]);

        let mut start = 0;
        for group in listing.chunk_by_mut(|&a, &b| parents[a] == parents[b]) {
            let mut totals = Totals::default();
            for &i in &*group {
                totals.add(Totals::of(&entries[i]));
            }
            tree.folders.push(Folder {
                id: parents[group[0]],
                range: start..start + group.len(),
                totals,
            });
            start += group.len();
            group.sort_by_cached_key(|&i| (!entries[i].is_dir, entries[i].name.to_lowercase()));
        }
        tree.listing = listing;
        tree.folders.shrink_to_fit();
        tree.sum_up(entries, &parents);
        tree
    }

    /// Adds the totals of every folder to the folder it is in, innermost first. Folders that
    /// contain each other, which only damage can cause, are left out.
    fn sum_up(&mut self, entries: &[FsEntry], parents: &[Option<EntryId>]) {
        let outer: Vec<Option<usize>> = self
            .folders
            .iter()
            .map(|f| self.position(parents[self.find(entries, f.id?)?]))
            .collect();
        let mut waiting_for = vec![0usize; self.folders.len()];
        for &o in outer.iter().flatten() {
            waiting_for[o] += 1;
        }
        let mut ready: Vec<usize> = (0..outer.len()).filter(|&f| waiting_for[f] == 0).collect();
        while let Some(f) = ready.pop() {
            let Some(o) = outer[f] else { continue };
            let totals = self.folders[f].totals;
            self.folders[o].totals.add(totals);
            waiting_for[o] -= 1;
            if waiting_for[o] == 0 {
                ready.push(o);
            }
        }
    }

    fn find(&self, entries: &[FsEntry], id: EntryId) -> Option<usize> {
        let at = self
            .by_id
            .binary_search_by_key(&id, |&i| entries[i].id)
            .ok()?;
        Some(self.by_id[at])
    }

    fn position(&self, id: Option<EntryId>) -> Option<usize> {
        self.folders.binary_search_by_key(&id, |f| f.id).ok()
    }

    fn folder(&self, id: Option<EntryId>) -> Option<&Folder> {
        self.position(id).map(|i| &self.folders[i])
    }
}

pub struct MountedVolume {
    pub index: usize,
    pub detected: DetectedVolume,
    pub kind: Option<FsKind>,
    pub label: Option<String>,
    /// Damage found and how it was worked around.
    pub notes: Vec<String>,
    /// Why no filesystem could be read on this volume, if so.
    pub error: Option<String>,
    pub(crate) reader: Option<Box<dyn FileSystemReader>>,
    disk_bad: Arc<BadSectorMap>,
    tree: Tree,
    totals: Totals,
    /// Deleted files whose space other files now use, and how many bytes of it.
    overwritten: HashMap<EntryId, u64>,
}

impl MountedVolume {
    pub(crate) fn new(
        index: usize,
        detected: DetectedVolume,
        reader: std::result::Result<Box<dyn FileSystemReader>, SalvageError>,
        disk_bad: Arc<BadSectorMap>,
    ) -> Self {
        let (kind, label, notes, error, reader) = match reader {
            Ok(r) => (Some(r.kind()), r.label(), r.notes().to_vec(), None, Some(r)),
            Err(e) => (
                detected.fs_hint,
                None,
                Vec::new(),
                Some(e.to_string()),
                None,
            ),
        };
        let entries = reader.as_ref().map_or(&[][..], |r| r.entries());
        let tree = Tree::new(entries);
        let mut totals = Totals::default();
        for e in entries {
            totals.add(Totals::of(e));
        }
        let overwritten = overwritten_files(entries);
        Self {
            index,
            detected,
            kind,
            label,
            notes,
            error,
            reader,
            disk_bad,
            tree,
            totals,
            overwritten,
        }
    }

    pub fn display_name(&self) -> String {
        let fs = self.kind.map(FsKind::display_name).unwrap_or("Unknown");
        let label = self
            .label
            .as_deref()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or("No label");
        match self.detected.partition_number {
            Some(n) => format!("Partition {n} - {label} ({fs})"),
            None => format!("Volume {} - {label} ({fs})", self.index + 1),
        }
    }

    pub fn entries(&self) -> &[FsEntry] {
        self.reader.as_ref().map(|r| r.entries()).unwrap_or(&[])
    }

    /// Indices into [`Self::entries`] of the children of `parent` (`None` = root),
    /// directories first, then by name.
    pub fn children(&self, parent: Option<EntryId>) -> &[usize] {
        self.tree
            .folder(parent)
            .map_or(&[], |f| &self.tree.listing[f.range.clone()])
    }

    /// All files on the volume.
    pub fn totals(&self) -> Totals {
        self.totals
    }

    /// The files in a folder and everything below it.
    pub fn folder_totals(&self, id: EntryId) -> Totals {
        self.tree
            .folder(Some(id))
            .map_or_else(Totals::default, |f| f.totals)
    }

    pub fn entry(&self, id: EntryId) -> Option<&FsEntry> {
        let entries = self.entries();
        self.tree.find(entries, id).map(|i| &entries[i])
    }

    /// Slash-separated path from the volume root, e.g. `Photos/2024/img.jpg`.
    pub fn path_of(&self, id: EntryId) -> String {
        self.ancestry(id)
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The entry and its ancestors, root-most first.
    pub fn ancestry(&self, id: EntryId) -> Vec<&FsEntry> {
        const MAX_DEPTH: usize = 4096;
        let mut chain = Vec::new();
        let mut cur = Some(id);
        while let Some(c) = cur {
            let Some(e) = self.entry(c) else { break };
            // A corrupted parent chain can form a cycle; stop instead of looping forever.
            if chain.len() >= MAX_DEPTH || chain.iter().any(|x: &&FsEntry| x.id == e.id) {
                break;
            }
            chain.push(e);
            cur = e.parent;
        }
        chain.reverse();
        chain
    }

    /// Bytes of this entry's data that lie on unreadable sectors. Reflects sectors found
    /// bad so far, including ones discovered while reading this session.
    pub fn damaged_bytes(&self, id: EntryId) -> u64 {
        let base = self.detected.offset;
        self.entry(id)
            .map(|e| {
                e.extents
                    .iter()
                    .map(|x| self.disk_bad.bad_bytes_in(base + x.offset, x.len))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Bytes of a deleted file whose space now belongs to other files, so its own data there
    /// is gone.
    pub fn overwritten_bytes(&self, id: EntryId) -> u64 {
        self.overwritten.get(&id).copied().unwrap_or(0)
    }

    /// Bytes the filesystem no longer has a location for; they are recovered as zeros.
    pub fn missing_bytes(&self, id: EntryId) -> u64 {
        self.entry(id).map_or(0, |e| self.missing_in(e))
    }

    fn missing_in(&self, e: &FsEntry) -> u64 {
        // On NTFS, small and sparse files legitimately have fewer extents than bytes.
        if e.is_dir || self.kind == Some(FsKind::Ntfs) {
            return 0;
        }
        e.size.saturating_sub(e.extents.iter().map(|x| x.len).sum())
    }

    pub fn is_mounted(&self) -> bool {
        self.reader.is_some()
    }
}

/// For every deleted file, how much of its space live files occupy.
fn overwritten_files(entries: &[FsEntry]) -> HashMap<EntryId, u64> {
    let live = BadSectorMap::from_ranges(
        entries
            .iter()
            .filter(|e| e.state == EntryState::Active)
            .flat_map(|e| &e.extents)
            .map(|x| ByteRange {
                start: x.offset,
                len: x.len,
            }),
    );
    entries
        .iter()
        .filter(|e| e.state == EntryState::Deleted)
        .filter_map(|e| {
            let lost: u64 = e
                .extents
                .iter()
                .map(|x| live.bad_bytes_in(x.offset, x.len))
                .sum();
            (lost > 0).then_some((e.id, lost))
        })
        .collect()
}

pub struct Session {
    pub(crate) info: SourceInfo,
    pub(crate) source: SharedSource,
    pub(crate) bad: Arc<BadSectorMap>,
    pub(crate) volumes: Vec<MountedVolume>,
    pub(crate) carved: Vec<CarvedFile>,
    tolerant: Arc<TolerantSource>,
    duplicates: usize,
}

impl Session {
    /// Reads the device directly (read-only). Unreadable sectors are zero-filled and tracked.
    pub fn open_device(device: &DeviceInfo) -> Result<Self> {
        let raw = salvage_device::open_device(device)?;
        let mut session = Self::open_source(raw);
        session.info.description = format!("{} ({})", device.model, device.path);
        session.info.device = Some(device.clone());
        Ok(session)
    }

    /// Reads any other source, e.g. a simulated drive. Unreadable sectors are zero-filled and
    /// tracked.
    pub fn open_source(raw: SharedSource) -> Self {
        let bad = Arc::new(BadSectorMap::new());
        let source = Arc::new(TolerantSource::new(raw, bad.clone()));
        Self::new(
            SourceInfo {
                description: source.describe(),
                size: source.len(),
                device: None,
                image_path: None,
            },
            source,
            bad,
        )
    }

    /// Reads a disk image. If `<image>.map` exists (written by imaging), its unreadable
    /// and never-read ranges are loaded so files touching them are reported as damaged.
    pub fn open_image(path: &Path, origin_device: Option<DeviceInfo>) -> Result<Self> {
        let file = FileSource::open(path).map_err(|e| {
            SalvageError::Other(format!("cannot open image {}: {e}", path.display()))
        })?;
        let bad = Arc::new(BadSectorMap::new());
        let map_path = salvage_device::map_path_for(path);
        if map_path.exists() {
            let map = salvage_device::load_map(&map_path)?;
            if map.total != file.len() {
                return Err(SalvageError::Other(format!(
                    "{} describes {} bytes but the image is {} bytes; the pair does not belong together",
                    map_path.display(),
                    map.total,
                    file.len()
                )));
            }
            for r in map.bad_ranges.into_iter().chain(map.pending_ranges) {
                bad.insert(r);
            }
        }
        let raw: SharedSource = Arc::new(file);
        let source = Arc::new(TolerantSource::new(raw, bad.clone()));
        Ok(Self::new(
            SourceInfo {
                description: path.display().to_string(),
                size: source.len(),
                device: origin_device,
                image_path: Some(path.to_path_buf()),
            },
            source,
            bad,
        ))
    }

    fn new(info: SourceInfo, tolerant: Arc<TolerantSource>, bad: Arc<BadSectorMap>) -> Self {
        Self {
            info,
            source: tolerant.clone(),
            tolerant,
            duplicates: 0,
            bad,
            volumes: Vec::new(),
            carved: Vec::new(),
        }
    }

    pub fn info(&self) -> &SourceInfo {
        &self.info
    }

    pub fn source(&self) -> &SharedSource {
        &self.source
    }

    pub fn bad_map(&self) -> &Arc<BadSectorMap> {
        &self.bad
    }

    pub fn volumes(&self) -> &[MountedVolume] {
        &self.volumes
    }

    pub fn carved(&self) -> &[CarvedFile] {
        &self.carved
    }

    /// Deep-scan finds left out because the same file is listed with its name.
    pub fn duplicates_hidden(&self) -> usize {
        self.duplicates
    }

    /// Fails once the drive has been unplugged. A lost drive can surface as almost any
    /// parser error, so this is checked instead of inspecting errors.
    pub(crate) fn check_connected(&self) -> Result<()> {
        if self.tolerant.is_lost() {
            return Err(SalvageError::Disconnected);
        }
        Ok(())
    }

    /// The first bytes of a file, for showing a preview without recovering it.
    pub fn preview(&self, file: FileRef, max: usize, cancel: &CancelToken) -> Result<Vec<u8>> {
        let mut out = Capped {
            data: Vec::new(),
            max,
        };
        let result = match file {
            FileRef::Entry { volume, id } => {
                let reader = self
                    .volumes
                    .get(volume)
                    .and_then(|v| v.reader.as_ref())
                    .ok_or_else(|| SalvageError::Other("volume is not mounted".into()))?;
                guarded(|| reader.read_file(id, &mut out, cancel)).map(|_| ())
            }
            FileRef::Carved { index } => {
                let c = self.carved.get(index).ok_or_else(|| {
                    SalvageError::Other(format!("deep-scan result {index} does not exist"))
                })?;
                crate::recover::copy_range(self.source.as_ref(), c.offset, c.len, &mut out, cancel)
            }
        };
        self.check_connected()?;
        // Reaching the cap stops the reader with an error; that is success here.
        if out.data.len() < max {
            result?;
        }
        Ok(out.data)
    }

    /// Detects partitions, mounts every readable filesystem and optionally deep-scans.
    /// Replaces the results of any previous scan. If cancelled during the deep scan, the
    /// volumes and the files carved so far are kept and `Err(Cancelled)` is returned.
    pub fn scan(
        &mut self,
        opts: &ScanOptions,
        on_update: &mut dyn FnMut(&ScanUpdate),
        cancel: &CancelToken,
    ) -> Result<()> {
        self.volumes.clear();
        self.carved.clear();
        self.duplicates = 0;

        on_update(&ScanUpdate {
            phase: ScanPhase::DetectingVolumes,
            progress: None,
            message: "Looking for partitions".into(),
        });
        let source = self.source.clone();
        // A deep scan reads the whole surface anyway and looks for lost partitions on the
        // way, so a separate pass would only double the time.
        let detect = DetectOptions {
            deep: opts.detect.deep && !opts.carve,
            tables_only: opts.carve,
        };
        let detected = guarded(|| {
            salvage_scan::detect_volumes(
                source.as_ref(),
                &detect,
                &mut |p| {
                    on_update(&ScanUpdate {
                        phase: ScanPhase::DetectingVolumes,
                        progress: Some(*p),
                        message: "Searching the whole drive for lost partitions".into(),
                    })
                },
                cancel,
            )
        });
        self.check_connected()?;
        let detected = detected?;
        self.mount_all(&detected, on_update, Some(cancel))?;

        if opts.carve {
            let mut carve_options = opts.carve_options.clone();
            if opts.carve_only_unlisted {
                carve_options.skip = self.listed_space();
            }
            let message = if carve_options.skip.is_empty() {
                "Searching the whole drive for lost files and partitions"
            } else {
                "Searching the space no listed file uses"
            };
            on_update(&ScanUpdate {
                phase: ScanPhase::DeepScan,
                progress: None,
                message: message.into(),
            });
            let mut carved = Vec::new();
            let mut lost_volumes = Vec::new();
            let result = guarded(|| {
                let (volumes, result) = salvage_scan::deep_scan(
                    source.as_ref(),
                    &detected,
                    &carve_options,
                    &mut |p| {
                        on_update(&ScanUpdate {
                            phase: ScanPhase::DeepScan,
                            progress: Some(*p),
                            message: message.into(),
                        })
                    },
                    &mut carved,
                    cancel,
                );
                lost_volumes = volumes;
                result
            });
            // Keep what was found even when the scan was stopped or the drive vanished.
            self.carved = carved;
            self.check_connected()?;
            let mounted = self.mount_all(&lost_volumes, on_update, None);
            self.hide_duplicates();
            mounted?;
            result?;
        }
        Ok(())
    }

    /// Space held by live files, from volumes that give no reason to doubt what they say.
    fn listed_space(&self) -> Vec<ByteRange> {
        let certain = self.volumes.iter().filter_map(|v| {
            if !v.is_mounted() || !v.notes.is_empty() {
                return None;
            }
            let mut held: Vec<ByteRange> = v
                .entries()
                .iter()
                .filter(|e| e.state == EntryState::Active && !e.is_dir)
                .filter(|e| !e.location_uncertain && v.missing_in(e) == 0)
                .flat_map(|e| &e.extents)
                .map(|x| ByteRange {
                    start: v.detected.offset + x.offset,
                    len: x.len,
                })
                .collect();
            held.sort_unstable_by_key(|r| (r.start, r.len));
            // Hard links are several names for the same data.
            held.dedup();
            let contradiction = held.windows(2).any(|w| w[0].end() > w[1].start);
            (!contradiction).then_some(held)
        });
        // Merges files that lie next to each other.
        BadSectorMap::from_ranges(certain.flatten()).ranges()
    }

    fn mount_all(
        &mut self,
        volumes: &[DetectedVolume],
        on_update: &mut dyn FnMut(&ScanUpdate),
        cancel: Option<&CancelToken>,
    ) -> Result<()> {
        for volume in volumes {
            if let Some(c) = cancel {
                c.check()?;
            }
            let index = self.volumes.len();
            on_update(&ScanUpdate {
                phase: ScanPhase::ReadingFilesystem { volume: index },
                progress: None,
                message: format!("Reading files on volume {}", index + 1),
            });
            let view: SharedSource = Arc::new(SubSource::new(
                self.source.clone(),
                volume.offset,
                volume.len,
            ));
            let reader = mount(view, volume.fs_hint);
            self.check_connected()?;
            if let Err(e) = &reader {
                log::warn!("volume at byte {} not mounted: {e}", volume.offset);
            }
            self.volumes.push(MountedVolume::new(
                index,
                volume.clone(),
                reader,
                self.bad.clone(),
            ));
        }
        Ok(())
    }

    /// Deep scan also finds every file that is still listed. Those come back complete and
    /// with their names from the filesystem, so the nameless copies are only clutter.
    fn hide_duplicates(&mut self) {
        let listed: HashSet<u64> = self
            .volumes
            .iter()
            .flat_map(|v| {
                v.entries()
                    .iter()
                    .filter(|e| e.state == EntryState::Active && v.missing_in(e) == 0)
                    .filter_map(|e| Some(v.detected.offset + e.extents.first()?.offset))
            })
            .collect();
        let before = self.carved.len();
        self.carved.retain(|c| !listed.contains(&c.offset));
        self.duplicates = before - self.carved.len();
    }

    /// Copies the selected files to `dest` (which must not be on the source device),
    /// verifying each with SHA-256 and writing CSV + HTML reports.
    pub fn recover(
        &self,
        selection: &[FileRef],
        dest: &Path,
        opts: &RecoverOptions,
        progress: &mut dyn FnMut(&RecoveryProgress),
        cancel: &CancelToken,
    ) -> Result<RecoveryReport> {
        crate::recover::run(self, selection, dest, opts, progress, cancel)
    }
}

/// Collects up to `max` bytes, then stops the reader.
struct Capped {
    data: Vec<u8>,
    max: usize,
}

impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.max - self.data.len());
        if n == 0 && !buf.is_empty() {
            return Err(std::io::Error::other("preview limit reached"));
        }
        self.data.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Tries the filesystem the boot sector suggests first, then the others, because a damaged
/// boot sector can mislead the probe while a backup structure still mounts.
fn mount(
    view: SharedSource,
    hint: Option<FsKind>,
) -> std::result::Result<Box<dyn FileSystemReader>, SalvageError> {
    type Opener = fn(SharedSource) -> std::result::Result<Box<dyn FileSystemReader>, SalvageError>;
    let fat: Opener =
        |v| salvage_fat::FatReader::open(v).map(|r| Box::new(r) as Box<dyn FileSystemReader>);
    let exfat: Opener =
        |v| salvage_fat::ExFatReader::open(v).map(|r| Box::new(r) as Box<dyn FileSystemReader>);
    let ntfs: Opener =
        |v| salvage_ntfs::NtfsReader::open(v).map(|r| Box::new(r) as Box<dyn FileSystemReader>);
    let order: [Opener; 3] = match hint {
        Some(FsKind::Ntfs) => [ntfs, exfat, fat],
        Some(FsKind::ExFat) => [exfat, ntfs, fat],
        _ => [fat, exfat, ntfs],
    };
    let mut first_error = None;
    for open in order {
        match guarded(|| open(view.clone())) {
            Ok(reader) => return Ok(reader),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| SalvageError::Other("no filesystem recognised".into())))
}

/// Runs parser code over hostile on-disk data so that a parser bug on one damaged volume
/// becomes an error for that volume instead of taking the whole application down.
pub(crate) fn guarded<T>(
    f: impl FnOnce() -> std::result::Result<T, SalvageError>,
) -> std::result::Result<T, SalvageError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into());
            log::error!("internal error while parsing damaged data: {what}");
            Err(SalvageError::Corrupt(format!(
                "internal error while parsing damaged data: {what}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: EntryId, parent: Option<EntryId>, name: &str, size: Option<u64>) -> FsEntry {
        FsEntry {
            id,
            parent,
            name: name.into(),
            is_dir: size.is_none(),
            size: size.unwrap_or(0),
            modified: None,
            created: None,
            state: EntryState::Active,
            extents: Vec::new(),
            location_uncertain: false,
        }
    }

    fn names<'a>(tree: &Tree, entries: &'a [FsEntry], folder: Option<EntryId>) -> Vec<&'a str> {
        let range = tree.folder(folder).map_or(0..0, |f| f.range.clone());
        let listed = tree.listing[range].iter();
        listed.map(|&i| entries[i].name.as_str()).collect()
    }

    #[test]
    fn folders_are_listed_first_and_know_what_is_below_them() {
        let entries = [
            entry(9, None, "b.txt", Some(5)),
            entry(4, Some(7), "inner", None),
            entry(8, Some(4), "deep.jpg", Some(100)),
            entry(7, None, "Zoo", None),
            entry(1, None, "A.txt", Some(3)),
            entry(2, Some(7), "a.jpg", Some(10)),
            entry(3, Some(55), "lost parent", Some(1)),
            entry(5, None, "empty", None),
        ];
        let tree = Tree::new(&entries);
        assert_eq!(
            names(&tree, &entries, None),
            ["empty", "Zoo", "A.txt", "b.txt", "lost parent"]
        );
        assert_eq!(names(&tree, &entries, Some(7)), ["inner", "a.jpg"]);
        let totals = |id| tree.folder(id).map(|f| (f.totals.files, f.totals.bytes));
        assert_eq!(totals(None), Some((5, 119)));
        assert_eq!(totals(Some(7)), Some((2, 110)));
        assert_eq!(totals(Some(4)), Some((1, 100)));
        assert_eq!(totals(Some(5)), None);
        assert_eq!(tree.find(&entries, 8), Some(2));
        assert_eq!(tree.find(&entries, 6), None);
    }

    #[test]
    fn folders_that_contain_each_other_do_not_hang() {
        let entries = [
            entry(1, Some(2), "a", None),
            entry(2, Some(1), "b", None),
            entry(3, Some(2), "c.txt", Some(7)),
            entry(4, None, "d.txt", Some(1)),
        ];
        let tree = Tree::new(&entries);
        assert_eq!(tree.folder(None).map(|f| f.totals.bytes), Some(1));
        assert_eq!(names(&tree, &entries, Some(2)), ["a", "c.txt"]);
    }
}
