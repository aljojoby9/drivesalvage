use super::reader::Reader;
use super::Found;

const FREE: u32 = 0xFFFF_FFFF;
const MAX_FAT_SECTORS: usize = 4096;
const MAX_DIFAT_SECTORS: u32 = 256;
const MAX_DIR_SECTORS: usize = 1024;
/// Values from here up are marks, not sector numbers.
const FIRST_SPECIAL: u32 = 0xFFFF_FFFC;
const FAT_SECTOR: u32 = 0xFFFF_FFFD;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const UNUSED: u8 = 0;
const FOLDER: u8 = 1;
const STREAM: u8 = 2;
const ROOT: u8 = 5;
/// Drives hand out space in clusters of at least this much, so less than this after the last
/// recognisable part is still in the same place.
const MAX_TAIL: u64 = 4096;

/// Takes the compound file size from the highest sector the FAT marks as used, and the
/// Office application from stream names in the directory.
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

    let mut fat = Vec::with_capacity(fat_count * (sector as usize / 4));
    for &id in &fat_ids {
        let raw = r.bytes(at(id), sector as usize)?;
        fat.extend(
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c)),
        );
    }
    let last = fat.iter().rposition(|&next| next != FREE)?;
    let len = (last as u64 + 2) * sector;

    let mut chains = Chains::new(&fat);
    let directory = chains.follow(u32at(48));
    let mini_fat = chains.follow(u32at(60));
    let (entries, entries_sound) = read_entries(r, &directory.sectors, at, sector);
    let is_cache = is_thumbnail_cache(&entries);
    let ext = if is_cache {
        "db"
    } else {
        application(&entries).unwrap_or("ole")
    };

    // The parts that describe the file cannot be mistaken for anything else. When they fit
    // together, everything up to the last of them is in place.
    let described = entries_sound
        && directory.whole
        && mini_fat.whole
        && fat
            .iter()
            .all(|&next| (next as usize) < fat.len() || next >= FIRST_SPECIAL)
        && fat_ids
            .iter()
            .all(|&id| fat.get(id as usize) == Some(&FAT_SECTOR));
    let last_part = fat_ids
        .iter()
        .chain(&directory.sectors)
        .chain(&mini_fat.sectors)
        .max()
        .map_or(0, |&id| id as usize);
    let small = u64::from(u32at(56));
    let mut tail_proven = (last.saturating_sub(last_part) as u64) * sector < MAX_TAIL;
    let mut streams_whole = true;
    for e in &entries {
        // Smaller streams are kept inside the root entry's own.
        if e.size == 0 || (e.kind == STREAM && e.size < small) {
            continue;
        }
        let chain = chains.follow(e.start);
        streams_whole &= chain.whole && chain.sectors.len() as u64 * sector >= e.size;
        if is_cache && chain.sectors.last() == Some(&(last as u32)) {
            tail_proven |= ends_as_jpeg(r, at(last as u32), e.size, sector);
        }
    }
    Some(Found {
        len,
        exact: described && streams_whole && tail_proven,
        ext,
    })
}

struct Chain {
    sectors: Vec<u32>,
    /// It reached a proper end without running into a sector that is already taken.
    whole: bool,
}

/// Follows sector chains. In a sound file no two chains share a sector, so each is visited
/// once, which also bounds the work on a hostile file.
struct Chains<'a> {
    fat: &'a [u32],
    taken: Vec<bool>,
}

impl<'a> Chains<'a> {
    fn new(fat: &'a [u32]) -> Self {
        Self {
            fat,
            taken: vec![false; fat.len()],
        }
    }

    fn follow(&mut self, start: u32) -> Chain {
        let mut sectors = Vec::new();
        let mut id = start;
        while let Some(&next) = self.fat.get(id as usize) {
            if std::mem::replace(&mut self.taken[id as usize], true) {
                break;
            }
            sectors.push(id);
            id = next;
        }
        Chain {
            sectors,
            whole: id == END_OF_CHAIN,
        }
    }
}

struct Entry {
    name: String,
    kind: u8,
    start: u32,
    size: u64,
}

fn read_entries(
    r: &mut Reader,
    directory: &[u32],
    at: impl Fn(u32) -> u64,
    sector: u64,
) -> (Vec<Entry>, bool) {
    let mut entries = Vec::new();
    let mut sound = directory.len() <= MAX_DIR_SECTORS;
    for &id in directory.iter().take(MAX_DIR_SECTORS) {
        let Some(raw) = r.bytes(at(id), sector as usize) else {
            sound = false;
            break;
        };
        for e in raw.as_chunks::<128>().0 {
            sound &= matches!(e[66], UNUSED | FOLDER | STREAM | ROOT);
            let name_len = u16::from_le_bytes([e[64], e[65]]) as usize;
            if !(2..=64).contains(&name_len) || !matches!(e[66], STREAM | ROOT) {
                continue;
            }
            let units: Vec<u16> = e[..name_len - 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            entries.push(Entry {
                name: String::from_utf16_lossy(&units),
                kind: e[66],
                start: u32::from_le_bytes([e[116], e[117], e[118], e[119]]),
                size: u64::from(u32::from_le_bytes([e[120], e[121], e[122], e[123]])),
            });
        }
    }
    (entries, sound)
}

fn application(entries: &[Entry]) -> Option<&'static str> {
    entries.iter().find_map(|e| match e.name.as_str() {
        "WordDocument" => Some("doc"),
        "Workbook" | "Book" => Some("xls"),
        "PowerPoint Document" => Some("ppt"),
        n if n.starts_with("__substg1.0_") || n == "__properties_version1.0" => Some("msg"),
        _ => None,
    })
}

/// `Thumbs.db`, which Windows leaves in picture folders. Its streams are named `1`, `2`...
/// next to a `Catalog`, or `256_` and a hash since Windows Vista.
fn is_thumbnail_cache(entries: &[Entry]) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let hashed = |n: &str| {
        n.split_once('_').is_some_and(|(size, hash)| {
            digits(size) && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
    };
    let mut streams = entries.iter().filter(|e| e.kind == STREAM).peekable();
    let mut named = false;
    streams.peek().is_some()
        && streams.all(|e| {
            let known = e.name == "Catalog" || hashed(&e.name);
            named |= known;
            known || digits(&e.name)
        })
        && named
}

/// True when a stream of `size` bytes, whose last sector is at `off`, ends as a JPEG does.
fn ends_as_jpeg(r: &mut Reader, off: u64, size: u64, sector: u64) -> bool {
    let end = (size - 1) % sector + 1;
    end >= 2 && r.bytes(off + end - 2, 2) == Some(&[0xFF, 0xD9])
}

#[cfg(test)]
mod tests {
    use super::super::test_util::carve_one;

    const SECTOR: usize = 512;

    /// A compound file holding one stream, stored before or after the parts that describe it.
    fn compound(name: &str, stream: &[u8], stream_first: bool) -> Vec<u8> {
        let count = stream.len().div_ceil(SECTOR);
        let (data, fat_at) = if stream_first { (0, count) } else { (2, 0) };
        let mut fat = [super::FREE; 128];
        for i in 0..count {
            fat[data + i] = (data + i + 1) as u32;
        }
        fat[data + count - 1] = super::END_OF_CHAIN;
        fat[fat_at] = super::FAT_SECTOR;
        fat[fat_at + 1] = super::END_OF_CHAIN;

        let mut f = vec![0u8; (count + 3) * SECTOR];
        f[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        for (at, value) in [(26, 3u16), (28, 0xFFFE), (30, 9), (32, 6)] {
            f[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        let directory_at = fat_at as u32 + 1;
        for (at, value) in [
            (44, 1),
            (48, directory_at),
            (56, 4096),
            (60, super::END_OF_CHAIN),
            (68, super::END_OF_CHAIN),
            (76, fat_at as u32),
        ] {
            f[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        f[(data + 1) * SECTOR..][..stream.len()].copy_from_slice(stream);
        for (i, next) in fat.iter().enumerate() {
            f[(fat_at + 1) * SECTOR + i * 4..][..4].copy_from_slice(&next.to_le_bytes());
        }
        let entries = [
            ("Root Entry", super::ROOT, super::END_OF_CHAIN, 0),
            (name, super::STREAM, data as u32, stream.len() as u32),
        ];
        for (i, (name, kind, start, size)) in entries.into_iter().enumerate() {
            let e = &mut f[(fat_at + 2) * SECTOR + i * 128..][..128];
            for (j, unit) in name.encode_utf16().enumerate() {
                e[j * 2..j * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
            e[64] = (name.len() as u8 + 1) * 2;
            e[66] = kind;
            e[116..120].copy_from_slice(&start.to_le_bytes());
            e[120..124].copy_from_slice(&size.to_le_bytes());
        }
        f
    }

    fn verdict(file: &[u8]) -> (String, bool) {
        let (ext, len, exact) = carve_one(file).unwrap();
        assert_eq!(len, file.len() as u64);
        (ext, exact)
    }

    #[test]
    fn document_is_complete_when_its_parts_fit_together() {
        let mut doc = compound("WordDocument", &[0x41; 20_000], true);
        assert_eq!(verdict(&doc), ("doc".into(), true));
        // A broken chain: the first data sector points past the end of the table.
        let fat = 41 * SECTOR;
        doc[fat..fat + 4].copy_from_slice(&9999u32.to_le_bytes());
        assert_eq!(verdict(&doc), ("doc".into(), false));
    }

    #[test]
    fn document_with_a_long_unproven_end_is_not_called_complete() {
        let doc = compound("WordDocument", &[0x41; 20_000], false);
        assert_eq!(verdict(&doc), ("doc".into(), false));
    }

    #[test]
    fn thumbnail_cache_is_recognised_and_its_last_picture_proves_the_end() {
        let mut picture = vec![0x55; 20_000];
        let cut_off = compound("256_bf0ee99762f8f224", &picture, false);
        assert_eq!(verdict(&cut_off), ("db".into(), false));
        picture[19_998..].copy_from_slice(&[0xFF, 0xD9]);
        let whole = compound("256_bf0ee99762f8f224", &picture, false);
        assert_eq!(verdict(&whole), ("db".into(), true));
    }
}
