//! Ogg audio and video: a chain of self-sized pages, each stream closed by an
//! end-of-stream page, so the file length is exact.

use super::reader::Reader;
use super::Found;

const CONTINUED: u8 = 1;
const FIRST: u8 = 2;
const LAST: u8 = 4;
const MAX_STREAMS: usize = 16;

fn extension(packet: &[u8]) -> &'static str {
    if packet.starts_with(b"OpusHead") {
        "opus"
    } else if packet.starts_with(b"\x80theora") {
        "ogv"
    } else {
        "ogg"
    }
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let mut pos = off;
    let mut open: Vec<u32> = Vec::new();
    let mut pages = 0u64;
    let mut ext = "ogg";
    while pos + 27 <= off + limit {
        let Some(h) = r.bytes(pos, 27) else { break };
        if !h.starts_with(b"OggS\0") || h[5] > (CONTINUED | FIRST | LAST) {
            break;
        }
        let flags = h[5];
        let serial = u32::from_le_bytes([h[14], h[15], h[16], h[17]]);
        let segments = usize::from(h[26]);
        let body: u64 = r
            .bytes(pos + 27, segments)?
            .iter()
            .map(|&b| u64::from(b))
            .sum();
        let data = pos + 27 + segments as u64;
        if flags & FIRST != 0 {
            if open.len() >= MAX_STREAMS {
                return None;
            }
            open.push(serial);
            let id = extension(r.bytes(data, body.min(8) as usize)?);
            if id != "ogg" && ext != "ogv" {
                ext = id;
            }
        } else if !open.contains(&serial) {
            break;
        }
        if data + body > off + limit {
            break;
        }
        pos = data + body;
        pages += 1;
        if flags & LAST != 0 {
            open.retain(|&s| s != serial);
            if open.is_empty() {
                return (pages > 1).then_some(Found {
                    len: pos - off,
                    exact: true,
                    ext,
                });
            }
        }
    }
    // Recordings cut off before their last page.
    (pages > 2).then_some(Found {
        len: pos - off,
        exact: false,
        ext,
    })
}
