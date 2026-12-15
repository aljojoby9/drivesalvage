use super::reader::Reader;
use super::Found;

const FREE: u32 = 0xFFFF_FFFF;
const MAX_FAT_SECTORS: usize = 4096;
const MAX_DIFAT_SECTORS: u32 = 256;
const MAX_DIR_SECTORS: u32 = 64;

/// Estimates the compound file size from the highest sector the FAT marks as used,
/// and guesses the Office application from stream names in the directory.
pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let h: Vec<u8> = r.bytes(off, 512)?.to_vec();
    let u16at = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]);
    let u32at = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
    let major = u16at(26);
    let shift = u16at(30);
    if !matches!((major, shift), (3, 9) | (4, 12)) || u16at(28) != 0xFFFE || u16at(32) != 6 {
        return None;
    }
    if h[34..40].iter().any(|&b| b != 0) {
        return None;
    }
    let sector = 1u64 << shift;
    let fat_count = u32at(44) as usize;
    let first_dir = u32at(48);
    if fat_count == 0 || fat_count > MAX_FAT_SECTORS {
        return None;
    }
    let at = |id: u32| off + (id as u64 + 1) * sector;
    let in_range = |id: u32| at(id) + sector <= off + limit;

    let mut fat_ids: Vec<u32> = (0..109.min(fat_count)).map(|i| u32at(76 + i * 4)).collect();
    let mut difat = u32at(68);
    let mut difat_left = u32at(72).min(MAX_DIFAT_SECTORS);
    while fat_ids.len() < fat_count && difat_left > 0 && difat != FREE && in_range(difat) {
        let raw = r.bytes(at(difat), sector as usize)?;
        let entries = (sector as usize / 4) - 1;
        for i in 0..entries.min(fat_count - fat_ids.len()) {
            fat_ids.push(u32::from_le_bytes([
                raw[i * 4],
                raw[i * 4 + 1],
                raw[i * 4 + 2],
                raw[i * 4 + 3],
            ]));
        }
        difat = u32::from_le_bytes([
            raw[entries * 4],
            raw[entries * 4 + 1],
            raw[entries * 4 + 2],
            raw[entries * 4 + 3],
        ]);
        difat_left -= 1;
    }
    if fat_ids.len() != fat_count || fat_ids.iter().any(|&id| id >= 0xFFFF_FFFA || !in_range(id)) {
        return None;
    }

    let per_sector = sector / 4;
    let mut highest: Option<u64> = None;
    for (k, &id) in fat_ids.iter().enumerate() {
        let raw = r.bytes(at(id), sector as usize)?;
        let last_used = raw
            .as_chunks::<4>()
            .0
            .iter()
            .rposition(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) != FREE);
        if let Some(i) = last_used {
            highest = Some(k as u64 * per_sector + i as u64);
        }
    }
    let len = (highest? + 2) * sector;

    let ext = directory_extension(r, off, &fat_ids, sector, first_dir, limit).unwrap_or("ole");
    Some(Found {
        len,
        exact: false,
        ext,
    })
}

fn directory_extension(
    r: &mut Reader,
    off: u64,
    fat_ids: &[u32],
    sector: u64,
    first_dir: u32,
    limit: u64,
) -> Option<&'static str> {
    let per_sector = (sector / 4) as u32;
    let mut id = first_dir;
    let mut verdict = None;
    for _ in 0..MAX_DIR_SECTORS {
        if id >= 0xFFFF_FFFA {
            break;
        }
        let pos = off + (id as u64 + 1) * sector;
        if pos + sector > off + limit {
            break;
        }
        let raw = r.bytes(pos, sector as usize)?;
        for entry in raw.as_chunks::<128>().0 {
            let name_len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
            if !(2..=64).contains(&name_len) {
                continue;
            }
            let units: Vec<u16> = entry[..name_len - 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let name = String::from_utf16_lossy(&units);
            let guess = match name.as_str() {
                "WordDocument" => Some("doc"),
                "Workbook" | "Book" => Some("xls"),
                "PowerPoint Document" => Some("ppt"),
                n if n.starts_with("__substg1.0_") || n == "__properties_version1.0" => Some("msg"),
                _ => None,
            };
            if guess.is_some() {
                verdict = guess;
            }
        }
        if verdict.is_some() {
            break;
        }
        let fat_sector = *fat_ids.get((id / per_sector) as usize)?;
        let entry_at = off + (fat_sector as u64 + 1) * sector + (id % per_sector) as u64 * 4;
        id = r.u32le(entry_at)?;
    }
    verdict
}
