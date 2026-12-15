//! Signature-based file carving.

mod bmp;
mod ebml;
mod gif;
mod isomedia;
mod jpeg;
mod mp3;
mod ole;
mod pdf;
mod png;
mod rar;
mod reader;
mod riff;
mod sevenzip;
mod sqlite;
mod tiff;
mod zip;

use crate::progress::Throttle;
use reader::Reader;
use salvage_io::model::{CarveOptions, CarvedFile, CarvedKind, ScanProgress};
use salvage_io::{BlockSource, CancelToken, Result, SalvageError};

const CHUNK: usize = 4 << 20;
/// Bytes past a candidate that the quick signature checks may look at.
const LOOKAHEAD: usize = 64;

/// A validated file: its length, whether the length came from the format's own
/// structure, and its extension.
pub(crate) struct Found {
    pub len: u64,
    pub exact: bool,
    pub ext: &'static str,
}

/// Remembers failed forward searches so a long run of lookalike headers cannot make
/// the scan quadratic. Offsets are exclusive ends of regions known to hold no
/// terminator.
#[derive(Default)]
pub(crate) struct Memo {
    zip_no_end_until: u64,
}

const KINDS: [CarvedKind; 15] = [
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
    }
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a).saturating_mul(a)
}

pub fn carve(
    src: &dyn BlockSource,
    opts: &CarveOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    on_found: &mut dyn FnMut(&CarvedFile),
    cancel: &CancelToken,
) -> Result<Vec<CarvedFile>> {
    let total = src.len();
    let align = match opts.alignment {
        0 => 512,
        a => (a as u64).min(CHUNK as u64),
    };
    let max_len = if opts.max_file_len == 0 {
        u64::MAX
    } else {
        opts.max_file_len
    };

    // Per first byte, a bitmask of the enabled kinds that can start with it.
    let mut table = [0u16; 256];
    for (idx, &kind) in KINDS.iter().enumerate() {
        if opts.kinds.is_empty() || opts.kinds.contains(&kind) {
            for &b in first_bytes(kind) {
                table[b as usize] |= 1 << idx;
            }
        }
    }

    let chunk = ((CHUNK as u64 / align).max(1) * align) as usize;
    let mut buf = vec![0u8; chunk + LOOKAHEAD];
    let mut reader = Reader::new(src, cancel);
    let mut memo = Memo::default();
    let mut results: Vec<CarvedFile> = Vec::new();
    let mut throttle = Throttle::new();
    let mut pos = 0u64;

    progress(&ScanProgress {
        position: 0,
        total,
        found: 0,
    });
    while pos < total {
        if cancel.is_cancelled() {
            return Err(SalvageError::Cancelled);
        }
        let want = (total - pos).min((chunk + LOOKAHEAD) as u64) as usize;
        src.read_exact_at(pos, &mut buf[..want])
            .map_err(|source| SalvageError::IoAt {
                offset: pos,
                source,
            })?;
        let window_end = pos + want.min(chunk) as u64;

        let mut q = pos;
        while q < window_end {
            let i = (q - pos) as usize;
            let mask = table[buf[i] as usize];
            if mask != 0 {
                let window = &buf[i..want];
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
                    let file = CarvedFile {
                        offset: q,
                        len,
                        kind,
                        extension: f.ext.to_string(),
                        exact_length: exact,
                    };
                    on_found(&file);
                    results.push(file);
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
                position: pos.min(total),
                total,
                found: results.len() as u64,
            });
        }
    }
    progress(&ScanProgress {
        position: total,
        total,
        found: results.len() as u64,
    });
    Ok(results)
}
