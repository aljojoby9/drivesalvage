//! Read-only, damage-tolerant NTFS reader.
//!
//! The parser is written from scratch rather than built on a general-purpose NTFS
//! driver because recovery has to keep going where a driver gives up: it walks the MFT
//! by record number instead of through directory indexes, accepts records with damaged
//! update-sequence markers when the rest is sound, and falls back to the backup boot
//! sector and `$MFTMirr`.

mod boot;
mod facts;
mod io_read;
mod lznt1;
mod mft;
mod record;
mod runs;
mod scan;
mod util;

use boot::{backup_candidates, parse_boot, Geometry};
use facts::Content;
use mft::Mft;
use salvage_io::{
    CancelToken, EntryId, FileSystemReader, FsEntry, FsKind, PatchedSource, SalvageError,
    SharedSource,
};
use std::io::Write;
use std::sync::Arc;
use util::read_zero_fill;

pub struct NtfsReader {
    source: SharedSource,
    geometry: Geometry,
    mft: Mft,
    entries: Vec<FsEntry>,
    contents: Vec<Content>,
    label: Option<String>,
    notes: Vec<String>,
}

impl NtfsReader {
    /// Opens one NTFS volume (`volume` offset 0 is the boot sector) and enumerates every
    /// MFT record. Never writes to `volume`.
    pub fn open(volume: SharedSource) -> salvage_io::Result<Self> {
        let volume_len = volume.len();
        if volume_len < 4096 {
            return Err(SalvageError::NotThisFs("NTFS", "volume too small".into()));
        }
        let mut notes = Vec::new();
        let (source, geometry) = select_boot_sector(volume, &mut notes)?;
        if geometry
            .total_sectors
            .saturating_mul(u64::from(geometry.bytes_per_sector))
            > volume_len.saturating_add(u64::from(geometry.bytes_per_sector))
        {
            notes.push(format!(
                "Volume is truncated: the boot sector describes {} bytes but only {} are available",
                geometry
                    .total_sectors
                    .saturating_mul(u64::from(geometry.bytes_per_sector)),
                volume_len
            ));
        }
        let plan = mft::locate(source.as_ref(), &geometry, &mut notes);
        let out = scan::enumerate(source.as_ref(), &geometry, &plan, &mut notes);
        Ok(Self {
            source,
            geometry,
            mft: plan.mft,
            entries: out.entries,
            contents: out.contents,
            label: out.label,
            notes,
        })
    }
}

fn select_boot_sector(
    volume: SharedSource,
    notes: &mut Vec<String>,
) -> salvage_io::Result<(SharedSource, Geometry)> {
    let len = volume.len();
    let mut sector = [0u8; 512];
    read_zero_fill(volume.as_ref(), 0, &mut sector);
    let primary_err = match parse_boot(&sector, len) {
        Ok(g) => return Ok((volume, g)),
        Err(e) => e,
    };
    for off in backup_candidates(len) {
        read_zero_fill(volume.as_ref(), off, &mut sector);
        if let Ok(g) = parse_boot(&sector, len) {
            notes.push(format!(
                "Primary boot sector invalid ({primary_err}); using backup boot sector at byte offset {off}"
            ));
            let patched = PatchedSource::new(volume).with_patch(0, sector.to_vec());
            return Ok((Arc::new(patched), g));
        }
    }
    Err(SalvageError::NotThisFs(
        "NTFS",
        format!("primary boot sector invalid ({primary_err}) and no valid backup found"),
    ))
}

impl FileSystemReader for NtfsReader {
    fn kind(&self) -> FsKind {
        FsKind::Ntfs
    }

    fn label(&self) -> Option<String> {
        self.label.clone().filter(|l| !l.is_empty())
    }

    fn cluster_size(&self) -> u32 {
        self.geometry.cluster_size
    }

    fn entries(&self) -> &[FsEntry] {
        &self.entries
    }

    fn notes(&self) -> &[String] {
        &self.notes
    }

    fn read_file(
        &self,
        id: EntryId,
        out: &mut dyn Write,
        cancel: &CancelToken,
    ) -> salvage_io::Result<u64> {
        let pos = self
            .entries
            .binary_search_by_key(&id, |e| e.id)
            .map_err(|_| SalvageError::Other(format!("no such entry: {id}")))?;
        if self.entries[pos].is_dir {
            return Ok(0);
        }
        io_read::read_content(
            self.source.as_ref(),
            &self.mft,
            &self.contents[pos],
            out,
            cancel,
        )
    }
}

impl std::fmt::Debug for NtfsReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NtfsReader")
            .field("entries", &self.entries.len())
            .field("cluster_size", &self.geometry.cluster_size)
            .finish()
    }
}
