use crate::recover::{RecoverOptions, RecoveryProgress, RecoveryReport};
use crate::Result;
use salvage_io::model::{
    CarveOptions, CarvedFile, DetectOptions, DetectedVolume, DeviceInfo, ScanProgress,
};
use salvage_io::{
    BadSectorMap, BlockSource, CancelToken, EntryId, FileSource, FileSystemReader, FsEntry, FsKind,
    SalvageError, SharedSource, SubSource, TolerantSource,
};
use std::collections::HashMap;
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
    children: HashMap<Option<EntryId>, Vec<usize>>,
    by_id: HashMap<EntryId, usize>,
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
        let mut children: HashMap<Option<EntryId>, Vec<usize>> = HashMap::new();
        let mut by_id = HashMap::new();
        if let Some(r) = &reader {
            for (i, e) in r.entries().iter().enumerate() {
                by_id.insert(e.id, i);
            }
            for (i, e) in r.entries().iter().enumerate() {
                // A parent id that points nowhere would hide the entry; show it at the root.
                let parent = e.parent.filter(|p| by_id.contains_key(p));
                children.entry(parent).or_default().push(i);
            }
            let entries = r.entries();
            for list in children.values_mut() {
                list.sort_by(|&a, &b| {
                    let (ea, eb) = (&entries[a], &entries[b]);
                    eb.is_dir
                        .cmp(&ea.is_dir)
                        .then_with(|| ea.name.to_lowercase().cmp(&eb.name.to_lowercase()))
                });
            }
        }
        Self {
            index,
            detected,
            kind,
            label,
            notes,
            error,
            reader,
            disk_bad,
            children,
            by_id,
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
        self.children.get(&parent).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn entry(&self, id: EntryId) -> Option<&FsEntry> {
        self.by_id.get(&id).map(|&i| &self.entries()[i])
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

    pub fn is_mounted(&self) -> bool {
        self.reader.is_some()
    }
}

pub struct Session {
    pub(crate) info: SourceInfo,
    pub(crate) source: SharedSource,
    pub(crate) bad: Arc<BadSectorMap>,
    pub(crate) volumes: Vec<MountedVolume>,
    pub(crate) carved: Vec<CarvedFile>,
}

impl Session {
    /// Reads the device directly (read-only). Unreadable sectors are zero-filled and tracked.
    pub fn open_device(device: &DeviceInfo) -> Result<Self> {
        let raw = salvage_device::open_device(device)?;
        let bad = Arc::new(BadSectorMap::new());
        let source: SharedSource = Arc::new(TolerantSource::new(raw, bad.clone()));
        Ok(Self::new(
            SourceInfo {
                description: format!("{} ({})", device.model, device.path),
                size: source.len(),
                device: Some(device.clone()),
                image_path: None,
            },
            source,
            bad,
        ))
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
        let source: SharedSource = Arc::new(TolerantSource::new(raw, bad.clone()));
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

    fn new(info: SourceInfo, source: SharedSource, bad: Arc<BadSectorMap>) -> Self {
        Self {
            info,
            source,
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

        on_update(&ScanUpdate {
            phase: ScanPhase::DetectingVolumes,
            progress: None,
            message: "Looking for partitions".into(),
        });
        let source = self.source.clone();
        let detected = guarded(|| {
            salvage_scan::detect_volumes(
                source.as_ref(),
                &opts.detect,
                &mut |p| {
                    on_update(&ScanUpdate {
                        phase: ScanPhase::DetectingVolumes,
                        progress: Some(*p),
                        message: "Searching the whole drive for lost partitions".into(),
                    })
                },
                cancel,
            )
        })?;

        for (index, volume) in detected.into_iter().enumerate() {
            cancel.check()?;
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
            if let Err(e) = &reader {
                log::warn!("volume at byte {} not mounted: {e}", volume.offset);
            }
            self.volumes
                .push(MountedVolume::new(index, volume, reader, self.bad.clone()));
        }

        if opts.carve {
            on_update(&ScanUpdate {
                phase: ScanPhase::DeepScan,
                progress: None,
                message: "Searching the whole drive for files by their content".into(),
            });
            let carved = &mut self.carved;
            let source = &self.source;
            guarded(|| {
                salvage_scan::carve(
                    source.as_ref(),
                    &opts.carve_options,
                    &mut |p| {
                        on_update(&ScanUpdate {
                            phase: ScanPhase::DeepScan,
                            progress: Some(*p),
                            message: "Searching the whole drive for files by their content".into(),
                        })
                    },
                    &mut |f| carved.push(f.clone()),
                    cancel,
                )
            })?;
        }
        Ok(())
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
