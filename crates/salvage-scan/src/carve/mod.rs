//! Signature-based file carving.

mod bmp;
mod ebml;
mod flac;
mod gif;
mod isomedia;
mod jpeg;
mod mp3;
mod ogg;
mod ole;
mod pdf;
mod png;
mod psd;
mod raf;
mod rar;
mod reader;
mod riff;
mod sevenzip;
mod sqlite;
mod taken;
mod tiff;
mod zip;

use crate::progress::Throttle;
use crate::read_ahead::{with_read_ahead, ReadAhead, BLOCK};
use reader::Reader;
use salvage_io::model::{CarveOptions, CarvedFile, CarvedKind, ScanProgress};
use salvage_io::{BlockSource, ByteRange, CancelToken, Result, SalvageError};

/// Bytes past a candidate that the quick signature checks may look at.
const LOOKAHEAD: usize = 64;

/// A validated file: its length, whether the length came from the format's own
/// structure, and its extension.
pub(crate) struct Found {
    pub len: u64,
    pub exact: bool,
    pub ext: &'static str,
}

/// Longest claimed file that is trusted without looking inside it.
const TRUSTED_CLAIM: u64 = 1 << 20;
/// Smallest file accepted inside a claimed one. Video frames stored as JPEG and cover
/// pictures are smaller; photos that overwrote part of an old video are larger.
const MIN_NESTED: u64 = 256 << 10;
const NESTED_ALIGN: u64 = 4096;

/// These formats state their length up front. If the file was partly overwritten the
/// header still promises the full length, so newer files may be hiding inside.
fn length_is_a_claim(kind: CarvedKind) -> bool {
    matches!(
        kind,
        CarvedKind::IsoMedia
            | CarvedKind::Riff
            | CarvedKind::Matroska
            | CarvedKind::Sqlite
            | CarvedKind::OleCompound
            | CarvedKind::Raf
            | CarvedKind::Psd
    )
}

#[derive(Default)]
pub(crate) struct Memo {
    zip_ends: zip::EndIndex,
}

const KINDS: [CarvedKind; 19] = [
    CarvedKind::Jpeg,
    CarvedKind::Png,
    CarvedKind::Gif,
    CarvedKind::Bmp,
    CarvedKind::Tiff,
    CarvedKind::Pdf,
    CarvedKind::Zip,
    CarvedKind::IsoMedia,
    CarvedKind::Riff,
    CarvedKind::Mp3,
    CarvedKind::SevenZip,
    CarvedKind::Rar,
    CarvedKind::Sqlite,
    CarvedKind::OleCompound,
    CarvedKind::Matroska,
    CarvedKind::Flac,
    CarvedKind::Ogg,
    CarvedKind::Psd,
    CarvedKind::Raf,
];

/// The first byte of each format's signature, used to avoid running checks on every
/// sector. ISO media has no fixed first byte; its box size starts with zero bytes.
fn first_bytes(kind: CarvedKind) -> &'static [u8] {
    match kind {
        CarvedKind::Jpeg => &[0xFF],
        CarvedKind::Png => &[0x89],
        CarvedKind::Gif => b"G",
        CarvedKind::Bmp => b"B",
        CarvedKind::Tiff => b"IM",
        CarvedKind::Pdf => b"%",
        CarvedKind::Zip => b"P",
        CarvedKind::IsoMedia => &[0x00],
        CarvedKind::Riff => b"R",
        CarvedKind::Mp3 => b"I",
        CarvedKind::SevenZip => b"7",
        CarvedKind::Rar => b"R",
        CarvedKind::Sqlite => b"S",
        CarvedKind::OleCompound => &[0xD0],
        CarvedKind::Matroska => &[0x1A],
        CarvedKind::Flac => b"f",
        CarvedKind::Ogg => b"O",
        CarvedKind::Psd => b"8",
        CarvedKind::Raf => b"F",
    }
}

/// Cheap header test on bytes already in the scan buffer.
fn quick_match(kind: CarvedKind, w: &[u8]) -> bool {
    match kind {
        CarvedKind::Jpeg => w.starts_with(&[0xFF, 0xD8, 0xFF]),
        CarvedKind::Png => w.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        CarvedKind::Gif => w.starts_with(b"GIF87a") || w.starts_with(b"GIF89a"),
        CarvedKind::Bmp => w.len() >= 14 && w.starts_with(b"BM") && w[6..10] == [0, 0, 0, 0],
        CarvedKind::Tiff => [b"II*\0", b"MM\0*", b"IIRO", b"IIRS", b"MMOR", b"MMSR"]
            .iter()
            .any(|m| w.starts_with(*m)),
        CarvedKind::Pdf => w.starts_with(b"%PDF-"),
        CarvedKind::Zip => w.starts_with(b"PK\x03\x04"),
        CarvedKind::IsoMedia => w.len() >= 12 && w[0..2] == [0, 0] && &w[4..8] == b"ftyp",
        CarvedKind::Riff => {
            w.len() >= 12
                && w.starts_with(b"RIFF")
                && matches!(&w[8..12], b"WAVE" | b"AVI " | b"WEBP")
        }
        CarvedKind::Mp3 => w.len() >= 10 && w.starts_with(b"ID3") && (2..=4).contains(&w[3]),
        CarvedKind::SevenZip => w.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]),
        CarvedKind::Rar => w.starts_with(b"Rar!\x1A\x07"),
        CarvedKind::Sqlite => w.starts_with(b"SQLite format 3\0"),
        CarvedKind::OleCompound => w.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]),
        CarvedKind::Matroska => w.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        CarvedKind::Flac => w.starts_with(b"fLaC"),
        CarvedKind::Ogg => w.starts_with(b"OggS\0\x02"),
        CarvedKind::Psd => w.starts_with(b"8BPS"),
        CarvedKind::Raf => w.starts_with(b"FUJIFILMCCD-RAW "),
    }
}

fn validate(
    kind: CarvedKind,
    r: &mut Reader,
    memo: &mut Memo,
    off: u64,
    limit: u64,
) -> Option<Found> {
    match kind {
        CarvedKind::Jpeg => jpeg::validate(r, off, limit),
        CarvedKind::Png => png::validate(r, off, limit),
        CarvedKind::Gif => gif::validate(r, off, limit),
        CarvedKind::Bmp => bmp::validate(r, off, limit),
        CarvedKind::Tiff => tiff::validate(r, off, limit),
        CarvedKind::Pdf => pdf::validate(r, off, limit),
        CarvedKind::Zip => zip::validate(r, memo, off, limit),
        CarvedKind::IsoMedia => isomedia::validate(r, off, limit),
        CarvedKind::Riff => riff::validate(r, off, limit),
        CarvedKind::Mp3 => mp3::validate(r, off, limit),
        CarvedKind::SevenZip => sevenzip::validate(r, off, limit),
        CarvedKind::Rar => rar::validate(r, off, limit),
        CarvedKind::Sqlite => sqlite::validate(r, off, limit),
        CarvedKind::OleCompound => ole::validate(r, off, limit),
        CarvedKind::Matroska => ebml::validate(r, off, limit),
        CarvedKind::Flac => flac::validate(r, off, limit),
        CarvedKind::Ogg => ogg::validate(r, off, limit),
        CarvedKind::Psd => psd::validate(r, off, limit),
        CarvedKind::Raf => raf::validate(r, off, limit),
    }
}

/// Where to go on if `pos` lies in one of the areas to skip.
fn skip_from(skip: &[ByteRange], pos: u64) -> Option<u64> {
    let i = skip.partition_point(|r| r.end() <= pos);
    skip.get(i).filter(|r| r.start <= pos).map(|r| r.end())
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a).saturating_mul(a)
}

/// Finds files by their content. `on_data` sees every stretch of the source the scan reads,
/// so other whole-surface searches can share the same pass over a slow drive. `results` keeps
/// what was found before an error; earlier entries can still change while the scan runs.
pub(crate) fn carve_with(
    src: &dyn BlockSource,
    opts: &CarveOptions,
    on_data: &mut dyn FnMut(u64, &[u8]),
    progress: &mut dyn FnMut(&ScanProgress),
    results: &mut Vec<CarvedFile>,
    cancel: &CancelToken,
) -> Result<()> {
    with_read_ahead(src, &opts.skip, |src| {
        carve_blocks(src, opts, on_data, progress, results, cancel)
    })
}

fn carve_blocks(
    src: &ReadAhead,
    opts: &CarveOptions,
    on_data: &mut dyn FnMut(u64, &[u8]),
    progress: &mut dyn FnMut(&ScanProgress),
    results: &mut Vec<CarvedFile>,
    cancel: &CancelToken,
) -> Result<()> {
    let total = src.len();
    let align = match opts.alignment {
        0 => 512,
        a => u64::from(a).min(BLOCK),
    };
    let max_len = if opts.max_file_len == 0 {
        u64::MAX
    } else {
        opts.max_file_len
    };

    // Per first byte, a bitmask of the enabled kinds that can start with it.
    let mut table = [0u32; 256];
    for (idx, &kind) in KINDS.iter().enumerate() {
        if opts.kinds.is_empty() || opts.kinds.contains(&kind) {
            for &b in first_bytes(kind) {
                table[b as usize] |= 1 << idx;
            }
        }
    }

    let mut reader = Reader::new(src, cancel);
    let mut memo = Memo::default();
    let mut throttle = Throttle::new();
    let mut pos = 0u64;
    // The claimed file being looked through: its index in `results` and where it ends.
    let mut claimed: Option<(usize, u64)> = None;

    // Progress counts only what is searched, or the time estimate would jump.
    let to_search = total.saturating_sub(opts.skip.iter().map(|r| r.len).sum());
    let mut skipped = 0u64;

    progress(&ScanProgress {
        position: 0,
        total: to_search,
        found: 0,
    });
    while pos < total {
        if cancel.is_cancelled() {
            return Err(SalvageError::Cancelled);
        }
        if let Some(end) = skip_from(&opts.skip, pos) {
            let next = align_up(end, align);
            skipped += next - pos;
            pos = next;
            continue;
        }
        let block = src
            .scan_block(pos / BLOCK)
            .map_err(|source| SalvageError::IoAt {
                offset: pos,
                source,
            })?;
        let block_start = pos - pos % BLOCK;
        let block_end = block_start + block.len() as u64;
        on_data(pos, &block[(pos - block_start) as usize..]);

        let next_skip = opts.skip.partition_point(|r| r.end() <= pos);
        let stop = opts
            .skip
            .get(next_skip)
            .map_or(block_end, |r| r.start.min(block_end));
        let mut q = pos;
        while q < stop {
            let i = (q - block_start) as usize;
            let mask = table[block[i] as usize];
            if mask != 0 {
                let mut window = &block[i..];
                let mut head = [0u8; LOOKAHEAD];
                if window.len() < LOOKAHEAD && block_end < total {
                    let n = (total - q).min(LOOKAHEAD as u64) as usize;
                    if let Some(bytes) = reader.bytes(q, n) {
                        head[..n].copy_from_slice(bytes);
                        window = &head[..n];
                    }
                }
                let limit = (total - q).min(max_len);
                let hit = KINDS
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| mask >> idx & 1 == 1)
                    .filter(|(_, &kind)| quick_match(kind, window))
                    .find_map(|(_, &kind)| {
                        validate(kind, &mut reader, &mut memo, q, limit).map(|f| (kind, f))
                    });
                if let Some(e) = reader.error.take() {
                    return Err(SalvageError::Io(e));
                }
                if cancel.is_cancelled() {
                    return Err(SalvageError::Cancelled);
                }
                if let Some((kind, f)) = hit {
                    let len = f.len.clamp(1, limit);
                    let exact = f.exact && len == f.len;
                    if let Some((outer, end)) = claimed.filter(|&(_, end)| q < end) {
                        let independent = exact
                            && len >= MIN_NESTED
                            && (q - results[outer].offset).is_multiple_of(NESTED_ALIGN)
                            && q + len <= end;
                        if !independent {
                            q += align;
                            continue;
                        }
                        // Something newer lives here, so the outer file is not whole.
                        results[outer].exact_length = false;
                    }
                    let mut file = CarvedFile {
                        offset: q,
                        len,
                        kind,
                        extension: f.ext.to_string(),
                        exact_length: exact,
                        taken: None,
                    };
                    file.taken = taken::taken(&mut reader, &file);
                    results.push(file);
                    if exact && len > TRUSTED_CLAIM && length_is_a_claim(kind) {
                        if claimed.is_none_or(|(_, end)| q + len > end) {
                            claimed = Some((results.len() - 1, q + len));
                        }
                        q += align;
                        continue;
                    }
                    // Skipping past a confirmed file keeps embedded thumbnails and zip
                    // members out of the results; estimates may be wrong, so rescan inside.
                    q = if exact {
                        align_up(q + len, align)
                    } else {
                        q + align
                    };
                    continue;
                }
            }
            q += align;
        }
        pos = q;
        if throttle.due() {
            progress(&ScanProgress {
                position: pos.saturating_sub(skipped).min(to_search),
                total: to_search,
                found: results.len() as u64,
            });
        }
    }
    progress(&ScanProgress {
        position: to_search,
        total: to_search,
        found: results.len() as u64,
    });
    Ok(())
}

pub fn carve(
    src: &dyn BlockSource,
    opts: &CarveOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    cancel: &CancelToken,
) -> Result<Vec<CarvedFile>> {
    let mut results = Vec::new();
    carve_with(src, opts, &mut |_, _| {}, progress, &mut results, cancel)?;
    Ok(results)
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use salvage_io::MemorySource;

    pub(crate) fn carve_disk(disk: Vec<u8>) -> Vec<CarvedFile> {
        carve(
            &MemorySource::new(disk, "test"),
            &CarveOptions::default(),
            &mut |_| {},
            &CancelToken::new(),
        )
        .unwrap()
    }

    /// Carves `file` placed before a run of zeros; returns (extension, length, exact).
    pub(crate) fn carve_one(file: &[u8]) -> Option<(String, u64, bool)> {
        let mut disk = file.to_vec();
        disk.resize(file.len().next_multiple_of(512) + (256 << 10), 0);
        let first = carve_disk(disk).into_iter().find(|f| f.offset == 0)?;
        Some((first.extension, first.len, first.exact_length))
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::{carve_disk, carve_one};
    use super::*;
    use salvage_io::MemorySource;

    /// A one-entry stored ZIP; `whole` = false drops its directory, like a cut-off download.
    fn zip(whole: bool) -> Vec<u8> {
        let mut local =
            b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0\x05\0\0\0\x05\0\0\0\x01\0\0\0a".to_vec();
        local.extend_from_slice(b"hello");
        if !whole {
            return local;
        }
        let cd_at = local.len() as u32;
        let mut cd = vec![0u8; 46];
        cd[..4].copy_from_slice(b"PK\x01\x02");
        cd[28] = 1;
        cd.push(b'a');
        let mut end = b"PK\x05\x06\0\0\0\0\x01\0\x01\0".to_vec();
        end.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        end.extend_from_slice(&cd_at.to_le_bytes());
        end.extend_from_slice(&[0, 0]);
        [local, cd, end].concat()
    }

    #[test]
    fn a_cut_off_zip_does_not_hide_the_next_one() {
        let mut disk = vec![0u8; 64 << 10];
        for (at, whole) in [(0, false), (4096, false), (8192, true), (16384, true)] {
            let z = zip(whole);
            disk[at..at + z.len()].copy_from_slice(&z);
        }
        let found: Vec<u64> = carve_disk(disk).iter().map(|f| f.offset).collect();
        assert_eq!(found, [8192, 16384]);
    }

    fn jpeg(size: usize) -> Vec<u8> {
        let mut f = b"\xFF\xD8\xFF\xC0\0\x0B\x08\0\x10\0\x10\x01\x01\x11\0".to_vec();
        f.extend_from_slice(b"\xFF\xDA\0\x08\x01\x01\0\0\x3F\0");
        f.resize(size - 2, 0x55);
        f.extend_from_slice(&[0xFF, 0xD9]);
        f
    }

    #[test]
    fn photo_that_overwrote_part_of_an_old_video_is_found() {
        let mut disk = b"\0\0\0\x10ftypisom\0\0\0\0\0\x40\0\0mdat".to_vec();
        disk.resize(6 << 20, 0x77);
        let photo = jpeg(500_000);
        disk[1 << 20..(1 << 20) + photo.len()].copy_from_slice(&photo);
        // A video frame stored as JPEG: small, so it belongs to the video.
        let frame = jpeg(20_000);
        disk[2 << 20..(2 << 20) + frame.len()].copy_from_slice(&frame);

        let found = carve_disk(disk);
        let got: Vec<_> = found
            .iter()
            .map(|f| (f.offset, f.extension.as_str(), f.exact_length))
            .collect();
        assert_eq!(got, [(0, "mp4", false), (1 << 20, "jpg", true)]);
    }

    #[test]
    fn files_are_found_around_skipped_areas_but_not_in_them() {
        let mut disk = vec![0u8; 12 << 20];
        let photo = jpeg(300_000);
        for at in [0, 3 << 20, 8 << 20, 11 << 20] {
            disk[at..at + photo.len()].copy_from_slice(&photo);
        }
        let opts = CarveOptions {
            skip: vec![ByteRange {
                start: (3 << 20) - 1000,
                len: (6 << 20) + 1007,
            }],
            ..Default::default()
        };
        let src = MemorySource::new(disk, "test");
        let mut last = None;
        let found = carve(&src, &opts, &mut |p| last = Some(*p), &CancelToken::new()).unwrap();
        let at: Vec<u64> = found.iter().map(|f| f.offset).collect();
        assert_eq!(at, [0, 11 << 20]);
        let last = last.unwrap();
        assert_eq!(last.total, (6 << 20) - 1007);
        assert_eq!(last.position, last.total);
    }

    fn mp3(frames: usize) -> Vec<u8> {
        let mut f = b"ID3\x03\0\0\0\0\0\x0A".to_vec();
        f.resize(20, 0);
        for _ in 0..frames {
            f.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            f.resize(f.len() + 413, 0x55);
        }
        f
    }

    #[test]
    fn song_is_complete_only_when_it_stops_where_a_file_ends() {
        let song = mp3(20);
        assert_eq!(
            carve_one(&song),
            Some(("mp3".into(), song.len() as u64, true))
        );

        let mut continued_elsewhere = song.clone();
        continued_elsewhere.resize(song.len() + 2000, 0xAB);
        let (_, len, exact) = carve_one(&continued_elsewhere).unwrap();
        assert_eq!((len, exact), (song.len() as u64, false));
    }
}
