use super::reader::Reader;
use super::Found;

pub(super) fn validate(r: &mut Reader, off: u64, _limit: u64) -> Option<Found> {
    let size = r.u32le(off + 4)? as u64;
    let form: [u8; 4] = r.bytes(off + 8, 4)?.try_into().ok()?;
    let first: [u8; 4] = r.bytes(off + 12, 4)?.try_into().ok()?;
    if size < 12 {
        return None;
    }
    let (ok, ext) = match &form {
        b"WAVE" => {
            let fmt_size = r.u32le(off + 16)?;
            let tag = r.u16le(off + 20)?;
            (&first == b"fmt " && fmt_size >= 16 && tag != 0, "wav")
        }
        b"AVI " => (&first == b"LIST", "avi"),
        b"WEBP" => (matches!(&first, b"VP8 " | b"VP8L" | b"VP8X"), "webp"),
        _ => (false, ""),
    };
    // A size of 0xFFFFFFFF means "streamed, unknown"; the caller caps it.
    ok.then_some(Found {
        len: size + 8,
        exact: true,
        ext,
    })
}
