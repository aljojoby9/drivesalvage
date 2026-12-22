use crate::{CancelToken, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FsKind {
    Fat12,
    Fat16,
    Fat32,
    ExFat,
    Ntfs,
}

impl FsKind {
    pub fn display_name(self) -> &'static str {
        match self {
            FsKind::Fat12 => "FAT12",
            FsKind::Fat16 => "FAT16",
            FsKind::Fat32 => "FAT32",
            FsKind::ExFat => "exFAT",
            FsKind::Ntfs => "NTFS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryState {
    /// Listed in a live directory.
    Active,
    /// Marked deleted; data may be partially overwritten.
    Deleted,
    /// Still allocated but its parent directory is lost or unreadable.
    Orphaned,
}

pub type EntryId = u64;

/// A byte range relative to the start of the volume the reader was opened on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extent {
    pub offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntry {
    /// Unique within one reader. Stable across calls on the same reader.
    pub id: EntryId,
    /// `None` means the entry sits in the volume root (or is an orphan, see `state`).
    pub parent: Option<EntryId>,
    pub name: String,
    pub is_dir: bool,
    /// Logical file size in bytes. 0 for directories.
    pub size: u64,
    /// Unix seconds, UTC.
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub state: EntryState,
    /// Where the file's bytes live on the volume, in file order. Empty when the data is
    /// stored inside metadata (e.g. NTFS resident data) or unknown.
    pub extents: Vec<Extent>,
    /// The filesystem no longer says for certain where the data is, so `extents` is the
    /// best guess and the content needs checking.
    pub location_uncertain: bool,
}

/// A read-only filesystem parser opened over one volume.
///
/// Implementations do all directory walking in their constructor and keep the
/// resulting flat entry list, so the UI can browse instantly.
pub trait FileSystemReader: Send + Sync {
    fn kind(&self) -> FsKind;

    fn label(&self) -> Option<String>;

    fn cluster_size(&self) -> u32;

    /// Every entry found, active and deleted. The root directory itself is not listed.
    fn entries(&self) -> &[FsEntry];

    /// Human-readable notes about damage found and how it was worked around,
    /// e.g. "Primary boot sector invalid; mounted using backup at sector 6".
    fn notes(&self) -> &[String];

    /// Streams the file's content into `out`, writing exactly `entry.size` bytes for
    /// regular files. Unreadable sectors arrive as zeros from the source; they must not
    /// cause an error here. Returns the number of bytes written.
    fn read_file(&self, id: EntryId, out: &mut dyn Write, cancel: &CancelToken) -> Result<u64>;
}
