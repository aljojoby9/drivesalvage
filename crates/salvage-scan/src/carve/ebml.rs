//! Matroska (.mkv, .mka) and WebM: an EBML header followed by one Segment.
//!
//! The Segment's size field gives the exact file length. Recorders that were cut off
//! leave it "unknown", in which case the Segment's children are walked instead.

use super::reader::Reader;
use super::Found;

const ID_EBML: u64 = 0x1A45_DFA3;
const ID_DOCTYPE: u64 = 0x4282;
const ID_SEGMENT: u64 = 0x1853_8067;
const ID_CLUSTER: u64 = 0x1F43_B675;
/// Elements that may appear directly inside a Segment.
const SEGMENT_CHILDREN: [u64; 10] = [
    0x114D_9B74, // SeekHead
    0x1549_A966, // Info
    0x1654_AE6B, // Tracks
    ID_CLUSTER,
    0x1C53_BB6B, // Cues
    0x1941_A469, // Attachments
    0x1043_A770, // Chapters
    0x1254_C367, // Tags
    0xEC,        // Void
    0xBF,        // CRC-32
];
/// Elements that may appear directly inside a Cluster.
const CLUSTER_CHILDREN: [u64; 7] = [
    0xE7,   // Timestamp
    0xA7,   // Position
    0xAB,   // PrevSize
    0xA3,   // SimpleBlock
    0xA0,   // BlockGroup
    0xAF,   // EncryptedBlock
    0x5854, // SilentTracks
];
const MAX_HEADER: u64 = 4096;
/// Bounds the walk; an hour of 60 fps video with audio is well under a million blocks.
const MAX_ELEMENTS: usize = 1 << 22;

/// An element ID: 1-4 bytes, length marker bits kept as part of the value.
fn read_id(r: &mut Reader, at: u64) -> Option<(u64, u64)> {
    let first = r.u8(at)?;
    let len = u64::from(first.leading_zeros()) + 1;
    if len > 4 {
        return None;
    }
    let mut id = u64::from(first);
    for i in 1..len {
        id = id << 8 | u64::from(r.u8(at + i)?);
    }
    Some((id, len))
}

/// A size field: 1-8 bytes. `None` in the value means "unknown size".
fn read_size(r: &mut Reader, at: u64) -> Option<(Option<u64>, u64)> {
    let first = r.u8(at)?;
    if first == 0 {
        return None;
    }
    let len = u64::from(first.leading_zeros()) + 1;
    let mut value = u64::from(first) & (0xFF >> len);
    let mut all_ones = value == 0xFF >> len;
    for i in 1..len {
        let b = r.u8(at + i)?;
        all_ones &= b == 0xFF;
        value = value << 8 | u64::from(b);
    }
    Some((if all_ones { None } else { Some(value) }, len))
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let (id, id_len) = read_id(r, off)?;
    if id != ID_EBML {
        return None;
    }
    let (header_size, size_len) = read_size(r, off + id_len)?;
    let header_size = header_size.filter(|&s| s <= MAX_HEADER)?;
    let body = id_len + size_len;
    let ext = doc_type_extension(r, off + body, header_size)?;

    let seg_at = body + header_size;
    let (seg_id, seg_id_len) = read_id(r, off + seg_at)?;
    if seg_id != ID_SEGMENT {
        return None;
    }
    let (seg_size, seg_size_len) = read_size(r, off + seg_at + seg_id_len)?;
    let content_at = seg_at + seg_id_len + seg_size_len;
    match seg_size {
        Some(size) => {
            let len = content_at.checked_add(size)?;
            Some(Found {
                len: len.min(limit),
                exact: len <= limit,
                ext,
            })
        }
        None => Some(Found {
            len: walk_children(r, off, content_at, limit),
            exact: false,
            ext,
        }),
    }
}

/// Reads DocType from the EBML header; only Matroska and WebM are accepted.
fn doc_type_extension(r: &mut Reader, start: u64, size: u64) -> Option<&'static str> {
    let mut at = start;
    let end = start + size;
    while at < end {
        let (id, id_len) = read_id(r, at)?;
        let (len, len_len) = read_size(r, at + id_len)?;
        let len = len?;
        let data = at + id_len + len_len;
        if id == ID_DOCTYPE {
            let raw = r.bytes(data, len.min(16) as usize)?;
            let end = raw.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
            return match &raw[..end] {
                b"matroska" => Some("mkv"),
                b"webm" => Some("webm"),
                _ => None,
            };
        }
        at = data.checked_add(len)?;
    }
    None
}

/// End of the last recognisable Segment child, for Segments of unknown size.
///
/// Live recorders (browsers' MediaRecorder, streaming muxers) also leave each
/// Cluster's size unknown; such a Cluster is followed into its blocks, and ends where
/// the next Segment-level element starts.
fn walk_children(r: &mut Reader, off: u64, mut at: u64, limit: u64) -> u64 {
    let mut in_open_cluster = false;
    for _ in 0..MAX_ELEMENTS {
        let Some((id, id_len)) = read_id(r, off + at) else {
            break;
        };
        let segment_level = SEGMENT_CHILDREN.contains(&id);
        if !segment_level && !(in_open_cluster && CLUSTER_CHILDREN.contains(&id)) {
            break;
        }
        let Some((size, size_len)) = read_size(r, off + at + id_len) else {
            break;
        };
        let content = at + id_len + size_len;
        let next = match size {
            Some(len) => match content.checked_add(len) {
                Some(next) => next,
                None => break,
            },
            None if id == ID_CLUSTER => content,
            None => break,
        };
        if next > limit {
            break;
        }
        if segment_level {
            in_open_cluster = id == ID_CLUSTER && size.is_none();
        }
        at = next;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::super::carve;
    use salvage_io::model::CarveOptions;
    use salvage_io::{CancelToken, MemorySource};

    const UNKNOWN: Option<usize> = None;

    fn element(id: u32, body: &[u8]) -> Vec<u8> {
        sized(id, Some(body.len()), body)
    }

    /// An element with an 8-byte size field; `None` writes the "unknown size" marker.
    fn sized(id: u32, size: Option<usize>, body: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .iter()
            .copied()
            .skip_while(|&b| b == 0)
            .collect();
        out.push(0x01);
        match size {
            Some(n) => out.extend_from_slice(&(n as u64).to_be_bytes()[1..]),
            None => out.extend_from_slice(&[0xFF; 7]),
        }
        out.extend_from_slice(body);
        out
    }

    fn header(doc_type: &str) -> Vec<u8> {
        let mut body = element(0x4286, &[1]); // EBMLVersion
        body.extend(element(0x4282, doc_type.as_bytes()));
        element(0x1A45_DFA3, &body)
    }

    fn block(n: u8) -> Vec<u8> {
        element(0xA3, &[0x81, 0, n, 0x80, 0xAA, 0xBB, 0xCC])
    }

    fn cluster(size: Option<usize>, blocks: u8) -> Vec<u8> {
        let mut body = element(0xE7, &[blocks]);
        for n in 0..blocks {
            body.extend(block(n));
        }
        sized(0x1F43_B675, size.map(|_| body.len()), &body)
    }

    fn segment(size: Option<usize>, children: &[Vec<u8>]) -> Vec<u8> {
        let body = children.concat();
        sized(0x1853_8067, size.map(|_| body.len()), &body)
    }

    /// Carves `file` placed before a run of zeros; returns (extension, length, exact).
    fn carve_one(file: &[u8]) -> Option<(String, u64, bool)> {
        let mut disk = file.to_vec();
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
        let first = found.into_iter().find(|f| f.offset == 0)?;
        Some((first.extension, first.len, first.exact_length))
    }

    fn info() -> Vec<u8> {
        element(0x1549_A966, &element(0x2AD7B1, &[0x0F, 0x42, 0x40]))
    }

    #[test]
    fn known_size_segment_is_exact() {
        let mut file = header("webm");
        file.extend(segment(Some(0), &[info(), cluster(Some(0), 3)]));
        let (ext, len, exact) = carve_one(&file).expect("webm found");
        assert_eq!(
            (ext.as_str(), len, exact),
            ("webm", file.len() as u64, true)
        );
    }

    #[test]
    fn unknown_size_segment_ends_after_last_cluster() {
        let mut file = header("matroska");
        file.extend(segment(
            UNKNOWN,
            &[info(), cluster(Some(0), 2), cluster(Some(0), 4)],
        ));
        let (ext, len, exact) = carve_one(&file).expect("mkv found");
        assert_eq!(
            (ext.as_str(), len, exact),
            ("mkv", file.len() as u64, false)
        );
    }

    #[test]
    fn live_recording_with_open_clusters_is_followed() {
        let mut file = header("webm\0\0");
        file.extend(segment(
            UNKNOWN,
            &[info(), cluster(UNKNOWN, 3), cluster(UNKNOWN, 5)],
        ));
        let (ext, len, _) = carve_one(&file).expect("webm found");
        assert_eq!((ext.as_str(), len), ("webm", file.len() as u64));
    }

    #[test]
    fn other_ebml_documents_are_ignored() {
        let mut file = header("notmatroska");
        file.extend(segment(Some(0), &[info()]));
        assert_eq!(carve_one(&file), None);
    }
}
