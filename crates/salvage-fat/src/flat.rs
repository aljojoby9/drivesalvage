//! Flat entry list plus the streaming read path shared by both readers.

use crate::util::{read_zero_fill, STREAM_CHUNK};
use salvage_io::{
    CancelToken, EntryId, Extent, FsEntry, FsKind, Result, SalvageError, SharedSource,
};
use std::collections::HashSet;
use std::io::Write;

/// Collects entries during the walk, keeping ids unique.
#[derive(Default)]
pub(crate) struct EntryList {
    pub entries: Vec<FsEntry>,
    /// Per entry: how many bytes come from the extents; the rest of `size` reads as zero.
    pub read_limits: Vec<u64>,
    ids: HashSet<EntryId>,
}

impl EntryList {
    pub fn push(&mut self, mut entry: FsEntry, read_limit: u64) -> bool {
        if !self.ids.insert(entry.id) {
            return false;
        }
        // Volumes can hold millions of files, so spare room in each one adds up.
        entry.name.shrink_to_fit();
        entry.extents.shrink_to_fit();
        self.entries.push(entry);
        self.read_limits.push(read_limit);
        true
    }
}

pub(crate) struct FlatFs {
    pub src: SharedSource,
    pub kind: FsKind,
    pub label: Option<String>,
    pub cluster_size: u32,
    pub entries: Vec<FsEntry>,
    pub notes: Vec<String>,
    read_limits: Vec<u64>,
    /// Indices into `entries`, sorted by entry id.
    by_id: Vec<usize>,
}

impl FlatFs {
    pub fn new(
        src: SharedSource,
        kind: FsKind,
        label: Option<String>,
        cluster_size: u32,
        list: EntryList,
        notes: Vec<String>,
    ) -> Self {
        let EntryList {
            mut entries,
            mut read_limits,
            ids,
        } = list;
        drop(ids);
        entries.shrink_to_fit();
        read_limits.shrink_to_fit();
        let mut by_id: Vec<usize> = (0..entries.len()).collect();
        by_id.sort_unstable_by_key(|&i| entries[i].id);
        Self {
            src,
            kind,
            label,
            cluster_size,
            entries,
            notes,
            read_limits,
            by_id,
        }
    }

    pub fn read_file(&self, id: EntryId, out: &mut dyn Write, cancel: &CancelToken) -> Result<u64> {
        let i = self
            .by_id
            .binary_search_by_key(&id, |&i| self.entries[i].id)
            .map(|at| self.by_id[at])
            .map_err(|_| SalvageError::Other(format!("no entry with id {id}")))?;
        let entry = &self.entries[i];
        if entry.is_dir {
            return Ok(0);
        }
        stream(
            &*self.src,
            &entry.extents,
            self.read_limits[i],
            entry.size,
            out,
            cancel,
        )
    }
}

/// Writes exactly `size` bytes: extent data up to `read_limit`, then zeros.
fn stream(
    src: &dyn salvage_io::BlockSource,
    extents: &[Extent],
    read_limit: u64,
    size: u64,
    out: &mut dyn Write,
    cancel: &CancelToken,
) -> Result<u64> {
    let mut buf = vec![0u8; STREAM_CHUNK.min(size.max(1) as usize)];
    let mut written = 0u64;
    let mut from_disk = read_limit.min(size);
    'extents: for ext in extents {
        let mut pos = ext.offset;
        let mut left = ext.len;
        while left > 0 {
            if from_disk == 0 {
                break 'extents;
            }
            cancel.check()?;
            let n = left.min(from_disk).min(buf.len() as u64) as usize;
            read_zero_fill(src, pos, &mut buf[..n])?;
            out.write_all(&buf[..n])?;
            pos += n as u64;
            left -= n as u64;
            from_disk -= n as u64;
            written += n as u64;
        }
    }
    buf.fill(0);
    while written < size {
        cancel.check()?;
        let n = (size - written).min(buf.len() as u64) as usize;
        out.write_all(&buf[..n])?;
        written += n as u64;
    }
    Ok(written)
}
