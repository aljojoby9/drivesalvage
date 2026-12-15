//! TIFF and the camera RAW formats built on it (CR2, NEF, ARW, DNG, PEF, SRW, ORF...).
//!
//! RAW files are TIFF containers, so they are told apart by what they contain: a
//! maker-specific header, the DNG version tag, or raw sensor data plus the camera make.
//! Naming a NEF ".tif" would make photo software open only its small preview.

use super::reader::Reader;
use super::Found;

const MAX_IFDS: usize = 64;
const MAX_ENTRIES: u64 = 4096;
const MAX_ARRAY: u64 = 65_536;
const MAX_MAKE: u64 = 64;

const TAG_COMPRESSION: u64 = 0x0103;
const TAG_PHOTOMETRIC: u64 = 0x0106;
const TAG_MAKE: u64 = 0x010F;
const TAG_STRIP_OFFSETS: u64 = 0x0111;
const TAG_STRIP_BYTES: u64 = 0x0117;
const TAG_TILE_OFFSETS: u64 = 0x0144;
const TAG_TILE_BYTES: u64 = 0x0145;
const TAG_SUB_IFDS: u64 = 0x014A;
const TAG_JPEG_OFFSET: u64 = 0x0201;
const TAG_JPEG_LENGTH: u64 = 0x0202;
const TAG_EXIF_IFD: u64 = 0x8769;
const TAG_GPS_IFD: u64 = 0x8825;
const TAG_INTEROP_IFD: u64 = 0xA005;
const TAG_DNG_VERSION: u64 = 0xC612;

/// PhotometricInterpretation values used only for undemosaiced sensor data.
const PHOTOMETRIC_CFA: u64 = 32803;
const PHOTOMETRIC_LINEAR_RAW: u64 = 34892;
/// Vendor compression schemes that only appear in RAW files.
const RAW_COMPRESSIONS: [u64; 5] = [32767, 32769, 32770, 34713, 65535];

const MAGIC_TIFF: u64 = 42;
/// Olympus ORF uses its own magic numbers in place of 42.
const MAGIC_ORF: [u64; 2] = [0x4F52, 0x5352];

fn type_size(t: u16) -> Option<u64> {
    match t {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 | 13 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

struct Endian(bool);

impl Endian {
    fn u16(&self, r: &mut Reader, o: u64) -> Option<u64> {
        if self.0 { r.u16be(o) } else { r.u16le(o) }.map(u64::from)
    }

    fn u32(&self, r: &mut Reader, o: u64) -> Option<u64> {
        if self.0 { r.u32be(o) } else { r.u32le(o) }.map(u64::from)
    }

    fn value(&self, r: &mut Reader, at: u64, ty: u16) -> Option<u64> {
        match ty {
            3 => self.u16(r, at),
            4 => self.u32(r, at),
            _ => None,
        }
    }

    /// Reads up to `MAX_ARRAY` SHORT/LONG values.
    fn values(&self, r: &mut Reader, at: u64, ty: u16, count: u64) -> Vec<u64> {
        let unit = if ty == 3 { 2 } else { 4 };
        (0..count.min(MAX_ARRAY))
            .map_while(|i| self.value(r, at + i * unit, ty))
            .collect()
    }
}

/// What the IFDs reveal about which kind of TIFF this is.
#[derive(Default)]
struct Traits {
    make: Option<String>,
    dng: bool,
    raw_sensor_data: bool,
}

/// Estimates the file size as the highest byte referenced by any IFD, value block,
/// image strip/tile or embedded JPEG. TIFF has no end marker, so it is never exact.
pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let e = Endian(r.bytes(off, 2)? == b"MM");
    let magic = e.u16(r, off + 2)?;
    if magic != MAGIC_TIFF && !MAGIC_ORF.contains(&magic) {
        return None;
    }
    let first = e.u32(r, off + 4)?;
    if first < 8 || first >= limit {
        return None;
    }
    let canon_cr2 = magic == MAGIC_TIFF && r.bytes(off + 8, 2)? == b"CR";

    let mut traits = Traits::default();
    let mut max_end = 8u64;
    let mut queue = vec![first];
    let mut visited: Vec<u64> = Vec::new();
    while let Some(ifd) = queue.pop() {
        if visited.contains(&ifd) || visited.len() >= MAX_IFDS {
            continue;
        }
        visited.push(ifd);
        let is_first = visited.len() == 1;
        match walk_ifd(r, &e, off, ifd, limit, &mut queue, &mut traits) {
            Some(end) => max_end = max_end.max(end),
            None if is_first => return None,
            None => {}
        }
    }

    let ext = if canon_cr2 {
        "cr2"
    } else if MAGIC_ORF.contains(&magic) {
        "orf"
    } else if traits.dng {
        "dng"
    } else if traits.raw_sensor_data {
        traits.make.as_deref().map_or("tif", raw_extension_for_make)
    } else {
        "tif"
    };
    Some(Found {
        len: max_end,
        exact: false,
        ext,
    })
}

/// RAW extension by camera maker; "tif" for makers whose RAW format is not TIFF-based
/// or not recognised, so the file still opens in general-purpose software.
fn raw_extension_for_make(make: &str) -> &'static str {
    let make = make.trim().to_ascii_uppercase();
    let table: [(&str, &str); 11] = [
        ("NIKON", "nef"),
        ("SONY", "arw"),
        ("PENTAX", "pef"),
        ("RICOH", "pef"),
        ("SAMSUNG", "srw"),
        ("OLYMPUS", "orf"),
        ("OM DIGITAL", "orf"),
        ("CANON", "cr2"),
        ("KODAK", "dcr"),
        ("HASSELBLAD", "3fr"),
        ("PHASE ONE", "iiq"),
    ];
    table
        .iter()
        .find(|(prefix, _)| make.starts_with(prefix))
        .map_or("tif", |(_, ext)| ext)
}

fn read_ascii(r: &mut Reader, at: u64, len: u64) -> Option<String> {
    let raw = r.bytes(at, len.min(MAX_MAKE) as usize)?;
    let text: String = raw
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    Some(text).filter(|t| !t.trim().is_empty())
}

fn walk_ifd(
    r: &mut Reader,
    e: &Endian,
    off: u64,
    ifd: u64,
    limit: u64,
    queue: &mut Vec<u64>,
    traits: &mut Traits,
) -> Option<u64> {
    let count = e.u16(r, off + ifd)?;
    if count == 0 || count > MAX_ENTRIES {
        return None;
    }
    let table_end = ifd + 2 + count * 12 + 4;
    if table_end > limit {
        return None;
    }
    let mut max_end = table_end;
    let mut prev_tag = None;
    let (mut offsets, mut sizes): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
    let (mut jpeg_at, mut jpeg_len) = (None, None);

    for i in 0..count {
        let at = off + ifd + 2 + i * 12;
        let tag = e.u16(r, at)?;
        let ty = e.u16(r, at + 2)? as u16;
        let n = e.u32(r, at + 4)?;
        let unit = type_size(ty)?;
        if prev_tag.is_some_and(|p| tag <= p) {
            return None;
        }
        prev_tag = Some(tag);
        let bytes = unit * n;
        let data_at = if bytes > 4 {
            let rel = e.u32(r, at + 8)?;
            if rel.checked_add(bytes)? > limit {
                return None;
            }
            max_end = max_end.max(rel + bytes);
            off + rel
        } else {
            at + 8
        };
        match tag {
            TAG_STRIP_OFFSETS | TAG_TILE_OFFSETS => offsets = e.values(r, data_at, ty, n),
            TAG_STRIP_BYTES | TAG_TILE_BYTES => sizes = e.values(r, data_at, ty, n),
            TAG_SUB_IFDS | TAG_EXIF_IFD | TAG_GPS_IFD | TAG_INTEROP_IFD => {
                queue.extend(
                    e.values(r, data_at, 4, n)
                        .into_iter()
                        .filter(|&o| o >= 8 && o < limit),
                );
            }
            TAG_JPEG_OFFSET => jpeg_at = e.value(r, data_at, ty),
            TAG_JPEG_LENGTH => jpeg_len = e.value(r, data_at, ty),
            TAG_COMPRESSION => {
                if e.value(r, data_at, ty)
                    .is_some_and(|c| RAW_COMPRESSIONS.contains(&c))
                {
                    traits.raw_sensor_data = true;
                }
            }
            TAG_PHOTOMETRIC => {
                if e.value(r, data_at, ty)
                    .is_some_and(|p| p == PHOTOMETRIC_CFA || p == PHOTOMETRIC_LINEAR_RAW)
                {
                    traits.raw_sensor_data = true;
                }
            }
            TAG_MAKE if ty == 2 && traits.make.is_none() => {
                traits.make = read_ascii(r, data_at, bytes);
            }
            TAG_DNG_VERSION => traits.dng = true,
            _ => {}
        }
    }
    for (o, s) in offsets.iter().zip(&sizes) {
        if o.saturating_add(*s) <= limit {
            max_end = max_end.max(o + s);
        }
    }
    if let (Some(at), Some(len)) = (jpeg_at, jpeg_len) {
        if at.saturating_add(len) <= limit {
            max_end = max_end.max(at + len);
        }
    }
    let next = e.u32(r, off + ifd + 2 + count * 12)?;
    if next != 0 && next >= 8 && next < limit {
        queue.push(next);
    }
    Some(max_end)
}

#[cfg(test)]
mod tests {
    use super::super::carve;
    use salvage_io::model::CarveOptions;
    use salvage_io::{CancelToken, MemorySource};

    enum Value {
        Short(u16),
        Ascii(&'static str),
    }

    const STRIP_LEN: u32 = 3000;

    /// Little-endian TIFF with one IFD and one image strip at the end of the file.
    fn build(magic: &[u8; 4], cr2_marker: bool, tags: &[(u16, Value)]) -> Vec<u8> {
        let ifd_at: u32 = if cr2_marker { 16 } else { 8 };
        let n = tags.len() as u32 + 2;
        let blobs_at = ifd_at + 2 + 12 * n + 4;
        let mut blobs: Vec<u8> = Vec::new();
        let mut entries: Vec<(u16, u16, u32, [u8; 4])> = Vec::new();
        for (tag, v) in tags {
            match v {
                Value::Short(s) => {
                    let mut inline = [0u8; 4];
                    inline[..2].copy_from_slice(&s.to_le_bytes());
                    entries.push((*tag, 3, 1, inline));
                }
                Value::Ascii(text) => {
                    let mut bytes = text.as_bytes().to_vec();
                    bytes.push(0);
                    let at = blobs_at + blobs.len() as u32;
                    entries.push((*tag, 2, bytes.len() as u32, at.to_le_bytes()));
                    blobs.extend_from_slice(&bytes);
                }
            }
        }
        let strip_at = blobs_at + blobs.len() as u32;
        entries.push((0x0111, 4, 1, strip_at.to_le_bytes()));
        entries.push((0x0117, 4, 1, STRIP_LEN.to_le_bytes()));
        entries.sort_by_key(|e| e.0);

        let mut f = Vec::new();
        f.extend_from_slice(magic);
        f.extend_from_slice(&ifd_at.to_le_bytes());
        if cr2_marker {
            f.extend_from_slice(b"CR\x02\0\0\0\0\0");
        }
        f.extend_from_slice(&(n as u16).to_le_bytes());
        for (tag, ty, count, value) in entries {
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&ty.to_le_bytes());
            f.extend_from_slice(&count.to_le_bytes());
            f.extend_from_slice(&value);
        }
        f.extend_from_slice(&0u32.to_le_bytes());
        f.extend_from_slice(&blobs);
        f.resize(f.len() + STRIP_LEN as usize, 0xAB);
        f
    }

    /// Carves `file` placed on an otherwise empty disk; returns (extension, length).
    fn carve_one(file: Vec<u8>) -> (String, u64) {
        let len = file.len();
        let mut disk = file;
        disk.resize(256 * 1024, 0);
        let src = MemorySource::new(disk, "test");
        let found = carve(
            &src,
            &CarveOptions::default(),
            &mut |_| {},
            &mut |_| {},
            &CancelToken::new(),
        )
        .unwrap();
        let first = found.first().expect("file found");
        assert_eq!(first.offset, 0);
        assert!(
            first.len >= len as u64,
            "estimate must cover the image data"
        );
        (first.extension.clone(), first.len)
    }

    #[test]
    fn plain_tiff_stays_tif() {
        let file = build(
            b"II*\0",
            false,
            &[
                (0x0106, Value::Short(2)),
                (0x010F, Value::Ascii("NIKON CORPORATION")),
            ],
        );
        assert_eq!(
            carve_one(file).0,
            "tif",
            "an RGB TIFF from a Nikon scanner is not a NEF"
        );
    }

    #[test]
    fn raw_files_get_their_camera_extension() {
        let cases = [
            ("NIKON CORPORATION", "nef"),
            ("SONY", "arw"),
            ("PENTAX Corporation", "pef"),
            ("SAMSUNG", "srw"),
            ("Some New Brand", "tif"),
        ];
        for (make, ext) in cases {
            let file = build(
                b"II*\0",
                false,
                &[(0x0106, Value::Short(32803)), (0x010F, Value::Ascii(make))],
            );
            assert_eq!(carve_one(file).0, ext, "make {make}");
        }
        let nikon_compressed = build(
            b"II*\0",
            false,
            &[
                (0x0103, Value::Short(34713)),
                (0x010F, Value::Ascii("NIKON")),
            ],
        );
        assert_eq!(carve_one(nikon_compressed).0, "nef");
    }

    #[test]
    fn marker_based_raw_formats() {
        let cr2 = build(b"II*\0", true, &[(0x010F, Value::Ascii("Canon"))]);
        assert_eq!(carve_one(cr2).0, "cr2");
        let dng = build(
            b"II*\0",
            false,
            &[(0x010F, Value::Ascii("Apple")), (0xC612, Value::Short(1))],
        );
        assert_eq!(carve_one(dng).0, "dng");
        let orf = build(b"IIRO", false, &[(0x010F, Value::Ascii("OLYMPUS"))]);
        assert_eq!(carve_one(orf).0, "orf");
    }
}
