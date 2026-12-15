use super::Candidate;
use salvage_io::model::VolumeOrigin;
use salvage_io::{BlockSource, Result, SalvageError};

const MAX_ENTRY_ARRAY: u64 = 4 << 20;

pub(super) struct Table {
    pub sector_size: u32,
    pub candidates: Vec<Candidate>,
}

/// Reads the primary GPT, or the backup at the last LBA when the primary is damaged.
pub(super) fn read(src: &dyn BlockSource, disk_len: u64, hint: u32) -> Result<Option<Table>> {
    let mut sizes = vec![hint, if hint == 512 { 4096 } else { 512 }];
    sizes.dedup();
    for &ss in &sizes {
        if let Some(c) = try_header(src, 1, ss, disk_len, VolumeOrigin::Gpt)? {
            return Ok(Some(Table {
                sector_size: ss,
                candidates: c,
            }));
        }
    }
    for &ss in &sizes {
        let sectors = disk_len / ss as u64;
        if sectors < 2 {
            continue;
        }
        if let Some(c) = try_header(src, sectors - 1, ss, disk_len, VolumeOrigin::GptBackup)? {
            return Ok(Some(Table {
                sector_size: ss,
                candidates: c,
            }));
        }
    }
    Ok(None)
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn le64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

fn try_header(
    src: &dyn BlockSource,
    lba: u64,
    ss: u32,
    disk_len: u64,
    origin: VolumeOrigin,
) -> Result<Option<Vec<Candidate>>> {
    let ssz = ss as u64;
    let at = lba * ssz;
    if at + ssz > disk_len {
        return Ok(None);
    }
    let mut hdr = vec![0u8; ss as usize];
    src.read_exact_at(at, &mut hdr)
        .map_err(|source| SalvageError::IoAt { offset: at, source })?;
    if &hdr[0..8] != b"EFI PART" {
        return Ok(None);
    }
    let hdr_size = le32(&hdr, 12) as usize;
    if !(92..=hdr.len()).contains(&hdr_size) {
        return Ok(None);
    }
    let stored_crc = le32(&hdr, 16);
    let mut copy = hdr[..hdr_size].to_vec();
    copy[16..20].fill(0);
    if crc32fast::hash(&copy) != stored_crc || le64(&hdr, 24) != lba {
        return Ok(None);
    }

    let entries_lba = le64(&hdr, 72);
    let count = le32(&hdr, 80) as u64;
    let entry_size = le32(&hdr, 84) as u64;
    let array_crc = le32(&hdr, 88);
    if count == 0 || entry_size < 128 || !entry_size.is_multiple_of(8) || entry_size > 4096 {
        return Ok(None);
    }
    let array_len = count * entry_size;
    let Some(array_at) = entries_lba.checked_mul(ssz) else {
        return Ok(None);
    };
    if array_len > MAX_ENTRY_ARRAY || array_at.saturating_add(array_len) > disk_len {
        return Ok(None);
    }
    let mut array = vec![0u8; array_len as usize];
    src.read_exact_at(array_at, &mut array)
        .map_err(|source| SalvageError::IoAt {
            offset: array_at,
            source,
        })?;
    if crc32fast::hash(&array) != array_crc {
        return Ok(None);
    }

    let disk_sectors = disk_len / ssz;
    let mut out = Vec::new();
    for (i, raw) in array.chunks_exact(entry_size as usize).enumerate() {
        if raw[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = le64(raw, 32);
        let last = le64(raw, 40);
        if first > last || first >= disk_sectors {
            log::warn!("GPT entry {} lies outside the disk; skipped", i + 1);
            continue;
        }
        let mut description = name_of(&raw[56..128.min(raw.len())]);
        if description.is_empty() {
            description = type_name(&raw[..16]).to_string();
        }
        let mut sectors = last - first + 1;
        if last >= disk_sectors {
            sectors = disk_sectors - first;
            description.push_str(" [entry extends past end of disk; truncated]");
        }
        out.push(Candidate {
            start: first * ssz,
            len: sectors * ssz,
            number: Some(i as u32 + 1),
            description,
            origin,
        });
    }
    Ok(Some(out))
}

fn name_of(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn guid_is(raw: &[u8], d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> bool {
    raw[0..4] == d1.to_le_bytes()
        && raw[4..6] == d2.to_le_bytes()
        && raw[6..8] == d3.to_le_bytes()
        && raw[8..16] == d4
}

fn type_name(guid: &[u8]) -> &'static str {
    if guid_is(
        guid,
        0xC12A7328,
        0xF81F,
        0x11D2,
        [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B],
    ) {
        "EFI system partition"
    } else if guid_is(
        guid,
        0xEBD0A0A2,
        0xB9E5,
        0x4433,
        [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7],
    ) {
        "Basic data partition"
    } else if guid_is(
        guid,
        0xE3C9E316,
        0x0B5C,
        0x4DB8,
        [0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE],
    ) {
        "Microsoft reserved"
    } else if guid_is(
        guid,
        0xDE94BBA4,
        0x06D1,
        0x4D40,
        [0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC],
    ) {
        "Windows recovery"
    } else if guid_is(
        guid,
        0x0FC63DAF,
        0x8483,
        0x4772,
        [0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4],
    ) {
        "Linux filesystem"
    } else if guid_is(
        guid,
        0x7C3457EF,
        0x0000,
        0x11AA,
        [0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC],
    ) {
        "Apple APFS"
    } else if guid_is(
        guid,
        0x48465300,
        0x0000,
        0x11AA,
        [0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC],
    ) {
        "Apple HFS+"
    } else {
        "GPT partition"
    }
}
