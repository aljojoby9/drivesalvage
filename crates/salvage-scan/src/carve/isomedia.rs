use super::reader::Reader;
use super::Found;

const MAX_BOXES: u32 = 100_000;

/// Top-level box types that occur in real files. Walking stops at anything else, which
/// is how the end of the file is found without trusting random bytes after it.
const KNOWN: [&[u8; 4]; 19] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"meta", b"moof", b"mfra",
    b"sidx", b"styp", b"ssix", b"prft", b"pdin", b"junk", b"pnot", b"udta", b"emsg",
];

fn extension(brand: &[u8; 4]) -> &'static str {
    match brand {
        b"qt  " => "mov",
        b"crx " => "cr3",
        b"M4A " => "m4a",
        b"M4V " | b"M4VH" | b"M4VP" => "m4v",
        b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" => "heic",
        b"avif" | b"avis" => "avif",
        _ if brand.starts_with(b"3g") => "3gp",
        _ => "mp4",
    }
}

pub(super) fn validate(r: &mut Reader, off: u64, limit: u64) -> Option<Found> {
    let end = off + limit;
    let ftyp_size = r.u32be(off)? as u64;
    let brand: [u8; 4] = r.bytes(off + 8, 4)?.try_into().ok()?;
    if !(16..=1024).contains(&ftyp_size) || !brand.iter().all(|b| (0x20..0x7F).contains(b)) {
        return None;
    }

    let mut pos = off;
    let mut has_payload = false;
    let mut exact = true;
    for _ in 0..MAX_BOXES {
        if pos + 8 > end {
            break;
        }
        let size = r.u32be(pos)? as u64;
        let ty: [u8; 4] = r.bytes(pos + 4, 4)?.try_into().ok()?;
        if !KNOWN.contains(&&ty) {
            break;
        }
        let (header, len) = match size {
            0 => (8, end - pos),
            1 => (16, r.u64be(pos + 8)?),
            n => (8, n),
        };
        if len < header {
            break;
        }
        if matches!(&ty, b"moov" | b"mdat" | b"meta" | b"moof") {
            has_payload = true;
        }
        if size == 0 || pos.checked_add(len)? > end {
            // Runs to the end of the source (or past it): the real end is unknown.
            if has_payload {
                pos = end;
                exact = false;
            }
            break;
        }
        pos += len;
    }
    (has_payload && pos > off).then_some(Found {
        len: pos - off,
        exact,
        ext: extension(&brand),
    })
}
