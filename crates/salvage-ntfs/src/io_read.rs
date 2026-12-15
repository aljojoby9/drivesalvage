//! Streaming file content out of resident, non-resident and LZNT1-compressed streams.

use crate::facts::{Content, ContentKind};
use crate::lznt1;
use crate::mft::Mft;
use crate::runs::RunMap;
use salvage_io::{BlockSource, CancelToken, SalvageError};
use std::io::Write;

const CHUNK: usize = 1 << 20;

pub(crate) fn read_content(
    src: &dyn BlockSource,
    mft: &Mft,
    content: &Content,
    out: &mut dyn Write,
    cancel: &CancelToken,
) -> salvage_io::Result<u64> {
    if content.encrypted {
        return Err(SalvageError::Other(
            "file is EFS-encrypted; its contents cannot be decrypted without the owner's key"
                .into(),
        ));
    }
    let size = content.size;
    match &content.kind {
        ContentKind::Empty => Ok(0),
        ContentKind::Resident {
            record,
            offset,
            len,
        } => {
            let data = resident_bytes(src, mft, *record, *offset as usize, *len as usize);
            out.write_all(&data)?;
            Ok(data.len() as u64)
        }
        ContentKind::NonResident {
            map,
            init,
            unit_clusters: None,
        } => stream_plain(src, mft.cluster_size, map, *init, size, out, cancel),
        ContentKind::NonResident {
            map,
            init,
            unit_clusters: Some(u),
        } => stream_compressed(src, mft.cluster_size, map, *init, *u, size, out, cancel),
    }
}

/// Resident data is re-read from its MFT record; a record that no longer parses yields zeros.
fn resident_bytes(
    src: &dyn BlockSource,
    mft: &Mft,
    record: u64,
    off: usize,
    len: usize,
) -> Vec<u8> {
    let slice = mft.read_record(src, record).and_then(|(buf, _)| {
        off.checked_add(len)
            .and_then(|end| buf.get(off..end).map(<[u8]>::to_vec))
    });
    slice.unwrap_or_else(|| vec![0u8; len])
}

fn stream_plain(
    src: &dyn BlockSource,
    cs: u64,
    map: &RunMap,
    init: u64,
    size: u64,
    out: &mut dyn Write,
    cancel: &CancelToken,
) -> salvage_io::Result<u64> {
    let mut buf = vec![0u8; CHUNK.min(size as usize)];
    let mut pos = 0u64;
    while pos < size {
        cancel.check()?;
        let n = (size - pos).min(CHUNK as u64) as usize;
        let valid = init.saturating_sub(pos).min(n as u64) as usize;
        if valid > 0 {
            map.read_at(src, cs, pos, &mut buf[..valid]);
        }
        buf[valid..n].fill(0);
        out.write_all(&buf[..n])?;
        pos += n as u64;
    }
    Ok(size)
}

#[allow(clippy::too_many_arguments)]
fn stream_compressed(
    src: &dyn BlockSource,
    cs: u64,
    map: &RunMap,
    init: u64,
    unit_clusters: u64,
    size: u64,
    out: &mut dyn Write,
    cancel: &CancelToken,
) -> salvage_io::Result<u64> {
    let unit_bytes = (unit_clusters * cs) as usize;
    let mut raw = vec![0u8; unit_bytes];
    let mut plain = vec![0u8; unit_bytes];
    let mut pos = 0u64;
    while pos < size {
        cancel.check()?;
        let n = (size - pos).min(unit_bytes as u64) as usize;
        let first_vcn = pos / cs;
        let allocated = map.allocated_in(first_vcn, unit_clusters);
        if allocated == 0 {
            plain.fill(0);
        } else if allocated >= unit_clusters {
            map.read_at(src, cs, pos, &mut plain);
        } else {
            let stored = (allocated * cs) as usize;
            map.read_at(src, cs, pos, &mut raw[..stored]);
            plain.fill(0);
            let (_, ok) = lznt1::decompress(&raw[..stored], &mut plain);
            if !ok {
                log::warn!("malformed LZNT1 data in compression unit at byte {pos}");
            }
        }
        let valid = init.saturating_sub(pos).min(n as u64) as usize;
        plain[valid..n].fill(0);
        out.write_all(&plain[..n])?;
        pos += n as u64;
    }
    Ok(size)
}
