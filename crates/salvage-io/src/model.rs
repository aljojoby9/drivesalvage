//! Data types shared across crates. Behaviour lives in the owning crates; these are
//! the contracts between them, so they change only by agreement.

use crate::{ByteRange, FsKind};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// ---------- devices (implemented by salvage-device) ----------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// OS path used to open the raw device: `\\.\PhysicalDrive2` or `/dev/disk4`.
    pub path: String,
    /// Disk number on Windows, `disk4` identifier on macOS. Stable for the session.
    pub id: String,
    /// Vendor/model string as reported by the OS.
    pub model: String,
    pub size: u64,
    pub sector_size: u32,
    pub removable: bool,
    /// e.g. "USB", "SATA", "NVMe", "SD".
    pub bus: String,
    /// True for the disk the OS booted from or that holds the system/page file.
    /// The UI refuses to run repair actions on it.
    pub is_system: bool,
    /// Drive letters (`E:`) or mount paths (`/Volumes/USB`) of volumes on this disk.
    pub mount_points: Vec<String>,
}

// ---------- imaging (implemented by salvage-device) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagingOptions {
    /// Size of each read during the fast first pass. Default 1 MiB.
    pub chunk_size: u32,
    /// Extra attempts per bad sector in the final pass. Default 1.
    pub retries: u32,
    /// Save the map file at least this often, in seconds. Default 5.
    pub map_save_interval_secs: u64,
}

impl Default for ImagingOptions {
    fn default() -> Self {
        Self {
            chunk_size: 1024 * 1024,
            retries: 1,
            map_save_interval_secs: 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImagingPhase {
    /// Fast sequential pass, skipping past errors.
    Copying,
    /// Re-reading failed chunks sector by sector.
    Scraping,
    /// Final retries of individual bad sectors.
    Retrying,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagingProgress {
    pub phase: ImagingPhase,
    pub total: u64,
    pub rescued: u64,
    pub bad: u64,
    /// Bytes not yet attempted or awaiting a retry pass.
    pub pending: u64,
    pub position: u64,
    pub bytes_per_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagingReport {
    pub image_path: PathBuf,
    pub map_path: PathBuf,
    pub total: u64,
    pub rescued: u64,
    /// Ranges that could not be read; they are zero-filled in the image.
    pub bad_ranges: Vec<ByteRange>,
    /// False if cancelled before all passes completed. Re-running resumes from the map.
    pub complete: bool,
    pub elapsed_secs: f64,
}

// ---------- repair (implemented by salvage-device) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormatFs {
    ExFat,
    Fat32,
    Ntfs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepairAction {
    /// chkdsk /f (Windows) or diskutil repairVolume (macOS) on each volume of the device.
    CheckAndFix,
    /// Wipe the partition table, create one partition and format it. Destroys all data.
    Reformat { fs: FormatFs, label: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairStep {
    pub program: String,
    pub args: Vec<String>,
    /// Content written to a temp script file and passed via the `{script}` placeholder
    /// in `args` (used for diskpart on Windows).
    pub script: Option<String>,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairOutcome {
    pub success: bool,
    pub log: String,
}

// ---------- volume detection (implemented by salvage-scan) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeOrigin {
    Mbr,
    Gpt,
    /// Primary GPT header was damaged; the backup at the end of the disk was used.
    GptBackup,
    /// No partition table: the filesystem starts at sector 0 (common on pen drives).
    WholeDevice,
    /// Found by scanning for boot sectors after the partition table failed.
    SignatureScan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedVolume {
    /// Byte offset of the volume on the source.
    pub offset: u64,
    pub len: u64,
    /// Filesystem guessed from the boot sector, if recognisable.
    pub fs_hint: Option<FsKind>,
    pub origin: VolumeOrigin,
    /// 1-based partition number when it came from a table.
    pub partition_number: Option<u32>,
    /// GPT partition name or MBR type description.
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DetectOptions {
    /// Also scan the whole surface for boot sectors of lost partitions. Slow.
    pub deep: bool,
    /// Never scan the surface, even when no partition table is found. For callers that
    /// run a deep scan afterwards, which looks for lost partitions itself.
    pub tables_only: bool,
}

// ---------- carving (implemented by salvage-scan) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CarvedKind {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Tiff,
    Pdf,
    /// ZIP container; Office Open XML (docx/xlsx/pptx) is reported via `extension`.
    Zip,
    /// ISO base media: mp4, mov, m4a, heic, 3gp.
    IsoMedia,
    /// RIFF: wav, avi, webp.
    Riff,
    Mp3,
    SevenZip,
    Rar,
    Sqlite,
    /// Legacy MS Office compound file: doc, xls, ppt, msg.
    OleCompound,
    /// EBML container: mkv, webm.
    Matroska,
    Flac,
    /// ogg, opus, ogv.
    Ogg,
    /// Photoshop: psd, psb.
    Psd,
    /// Fujifilm RAW.
    Raf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarvedFile {
    pub offset: u64,
    pub len: u64,
    pub kind: CarvedKind,
    /// Lower-case extension without the dot, e.g. "docx".
    pub extension: String,
    /// True when the length came from the format's own structure (exact end found);
    /// false when it was estimated and the file may contain trailing junk.
    pub exact_length: bool,
    /// Unix seconds, from the photo's or video's own metadata.
    pub taken: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarveOptions {
    /// Empty means all kinds.
    pub kinds: Vec<CarvedKind>,
    /// Files claiming to be larger than this are capped (estimated). Default 4 GiB.
    pub max_file_len: u64,
    /// Start-of-file candidates are checked at multiples of this. Default 512.
    pub alignment: u32,
    /// Areas where no file is looked for, sorted and apart from each other. Default none.
    pub skip: Vec<ByteRange>,
}

impl Default for CarveOptions {
    fn default() -> Self {
        Self {
            kinds: Vec::new(),
            max_file_len: 4 << 30,
            alignment: 512,
            skip: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ScanProgress {
    pub position: u64,
    pub total: u64,
    pub found: u64,
}
