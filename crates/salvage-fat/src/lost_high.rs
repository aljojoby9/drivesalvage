//! Finds where deleted FAT32 files really start.
//!
//! When Windows deletes a file on FAT32 it zeroes the upper half of the stored start
//! cluster. The lower half survives, so the file starts at one of a few places 65536
//! clusters apart. Reading from the literal value would return somebody else's data for
//! every file past the first 65536 clusters (1-2 GB on a typical pen drive).

use crate::dir::RawEntry;
use crate::table::{Geometry, Table};
use crate::util::read_vec;
use salvage_io::BlockSource;

const STEP: u32 = 1 << 16;

pub(crate) enum Start {
    /// The stored cluster can be trusted, or its content was recognised.
    At(u32),
    /// Several places are possible and the content does not settle it; this is the likeliest.
    Guess(u32),
}

/// True when the content at the start of a file fits its extension; `None` when the
/// extension has no recognisable content.
fn content_matches(ext: &str, head: &[u8]) -> Option<bool> {
    let any = |sigs: &[&[u8]]| Some(sigs.iter().any(|s| head.starts_with(s)));
    match ext {
        "jpg" | "jpeg" | "jpe" => any(&[&[0xFF, 0xD8, 0xFF]]),
        "png" => any(&[b"\x89PNG"]),
        "gif" => any(&[b"GIF8"]),
        "bmp" => any(&[b"BM"]),
        "tif" | "tiff" | "nef" | "cr2" | "arw" | "dng" | "pef" | "srw" => {
            any(&[b"II*\0", b"MM\0*"])
        }
        "raf" => any(&[b"FUJIFILM"]),
        "psd" | "psb" => any(&[b"8BPS"]),
        "pdf" => any(&[b"%PDF"]),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub" | "jar" | "apk" => {
            any(&[b"PK\x03\x04", b"PK\x05\x06"])
        }
        "doc" | "xls" | "ppt" | "msg" | "msi" => any(&[&[0xD0, 0xCF, 0x11, 0xE0]]),
        "7z" => any(&[b"7z\xBC\xAF"]),
        "rar" => any(&[b"Rar!"]),
        "gz" | "tgz" => any(&[&[0x1F, 0x8B]]),
        "exe" | "dll" | "sys" => any(&[b"MZ"]),
        "wav" | "avi" | "webp" => any(&[b"RIFF"]),
        "mkv" | "webm" => any(&[&[0x1A, 0x45, 0xDF, 0xA3]]),
        "flac" => any(&[b"fLaC"]),
        "ogg" | "opus" | "ogv" => any(&[b"OggS"]),
        "sqlite" | "db" | "sqlite3" => any(&[b"SQLite format 3"]),
        "mp3" => Some(
            head.starts_with(b"ID3")
                || (head.len() > 1 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0),
        ),
        "mp4" | "mov" | "m4a" | "m4v" | "3gp" | "heic" | "heif" | "avif" | "cr3" => {
            Some(head.get(4..8).is_some_and(|t| {
                [b"ftyp", b"moov", b"mdat", b"wide", b"free"]
                    .iter()
                    .any(|b| t == *b)
            }))
        }
        "txt" | "csv" | "log" | "htm" | "html" | "xml" | "json" | "ini" | "md" | "py" | "js"
        | "css" | "sql" | "srt" => Some(
            !head.is_empty()
                && head
                    .iter()
                    .all(|&b| b >= 0x20 || matches!(b, b'\t' | b'\r' | b'\n')),
        ),
        _ => None,
    }
}

/// `.` of a deleted folder still holds the folder's own full cluster number.
fn folder_at(head: &[u8], cluster: u32) -> bool {
    head.len() >= 32
        && head[0] == b'.'
        && head[1..11].iter().all(|&b| b == b' ')
        && head[11] & 0x10 != 0
        && u32::from(u16::from_le_bytes([head[20], head[21]])) << 16
            | u32::from(u16::from_le_bytes([head[26], head[27]]))
            == cluster
}

pub(crate) struct Locator {
    /// Upper half that worked last time. Neighbouring files usually share it, so trying it
    /// first saves reads and settles ties the likely way.
    last_high: u32,
}

impl Locator {
    pub fn new() -> Self {
        Self { last_high: 0 }
    }

    pub fn find(
        &mut self,
        src: &dyn BlockSource,
        geom: &Geometry,
        table: Option<&Table>,
        entry: &RawEntry,
    ) -> Start {
        let low = entry.first_cluster;
        if low >= STEP {
            self.last_high = low & !(STEP - 1);
            return Start::At(low);
        }
        if low == 0 || geom.max_cluster < STEP || (!entry.is_dir && entry.size == 0) {
            return Start::At(low);
        }
        let ext = entry
            .name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        let checkable = entry.is_dir || content_matches(&ext, &[]).is_some();
        let free = |c: u32| table.is_none_or(|t| t.is_free(c));
        let highs = std::iter::once(self.last_high).chain(
            (0..=geom.max_cluster / STEP)
                .map(|k| k * STEP)
                .filter(|&h| h != self.last_high),
        );
        let mut options = highs
            .map(|h| h | low)
            .filter(|&c| (2..=geom.max_cluster).contains(&c) && free(c));

        if !checkable {
            return match (options.next(), options.next()) {
                (Some(only), None) => Start::At(only),
                (Some(likely), Some(_)) => Start::Guess(likely),
                (None, _) => Start::Guess(low),
            };
        }
        let head_len = if entry.is_dir {
            64
        } else {
            (entry.size as usize).min(64)
        };
        let mut hits = options.filter(|&c| {
            let Ok(head) = read_vec(src, geom.cluster_offset(c), head_len) else {
                return false;
            };
            if entry.is_dir {
                folder_at(&head, c)
            } else {
                content_matches(&ext, &head) == Some(true)
            }
        });
        // Another deleted file of the same type can sit at one of the other places.
        match (hits.next(), hits.next()) {
            (Some(c), None) => {
                self.last_high = c & !(STEP - 1);
                Start::At(c)
            }
            (Some(likely), Some(_)) => Start::Guess(likely),
            // Overwritten everywhere, or not what its extension says.
            (None, _) => Start::Guess(low),
        }
    }
}
