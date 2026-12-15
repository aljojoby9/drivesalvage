use super::reader::Reader;
use super::Found;

fn eol_len(b: &[u8]) -> u64 {
    match b {
        [b'\r', b'\n', ..] => 2,
        [b'\n', ..] | [b'\r', ..] => 1,
        _ => 0,
    }
}

/// An incremental update appended after `%%EOF` starts with an object, an xref table
/// or a trailer. Anything else means the file ended.
fn looks_like_update(b: &[u8]) -> bool {
    let b = &b[b.iter().take_while(|c| c.is_ascii_whitespace()).count()..];
    if b.starts_with(b"xref") || b.starts_with(b"trailer") {
        return true;
    }
    let mut rest = b;
    for _ in 0..2 {
        let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        rest = &rest[digits..];
        let ws = rest.iter().take_while(|c| **c == b' ').count();
        if ws == 0 {
            return false;
        }
        rest = &rest[ws..];
    }
    rest.starts_with(b"obj")
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let v = r.bytes(off + 5, 3)?;
    if !matches!(v[0], b'1' | b'2') || v[1] != b'.' || !v[2].is_ascii_digit() {
        return None;
    }

    let mut pos = off + 5;
    let mut last_end: Option<u64> = None;
    while pos < end {
        let Some(tail) = r.tail(pos) else { break };
        let avail = tail.len().min((end - pos).min(usize::MAX as u64) as usize);
        let Some(k) = tail[..avail].iter().position(|&b| b == b'%') else {
            pos += avail as u64;
            continue;
        };
        pos += k as u64;
        let Some(word) = r.bytes(pos, 5.min((end - pos) as usize)) else {
            break;
        };
        if word == b"%%EOF" {
            let tail_bytes = r
                .bytes(pos + 5, 2.min((end - pos - 5) as usize))
                .unwrap_or(&[]);
            let eof_end = pos + 5 + eol_len(tail_bytes);
            last_end = Some(eof_end);
            let after = r
                .bytes(eof_end, 32.min(end.saturating_sub(eof_end) as usize))
                .unwrap_or(&[]);
            if !looks_like_update(after) {
                break;
            }
            pos = eof_end;
        } else if word == b"%PDF-" {
            // The next file starts here; whatever came before has no %%EOF of its own
            // unless one was already seen.
            break;
        } else {
            pos += 1;
        }
    }
    last_end.map(|e| Found {
        len: e - off,
        exact: true,
        ext: "pdf",
    })
}
