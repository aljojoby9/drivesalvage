//! When a photo or video was taken, read from its own metadata. Files found by deep scan
//! have lost their names, so the date is the best way left to tell them apart.

use super::reader::Reader;
use salvage_io::model::{CarvedFile, CarvedKind};

const MAX_TAGS: u64 = 512;
const MAX_SEGMENTS: u32 = 32;
const MAX_BOXES: u32 = 64;
/// Seconds from the QuickTime epoch (1904) to the Unix epoch (1970).
const QUICKTIME_EPOCH: i64 = 2_082_844_800;
const YEARS: std::ops::RangeInclusive<i64> = 1985..=2100;

const DATE_TIME: u64 = 0x0132;
const EXIF_IFD: u64 = 0x8769;
const DATE_TIME_ORIGINAL: u64 = 0x9003;

pub(super) fn taken(r: &mut Reader, f: &CarvedFile) -> Option<i64> {
    match f.kind {
        CarvedKind::Jpeg => jpeg(r, f.offset),
        CarvedKind::Tiff => tiff(r, f.offset),
        CarvedKind::IsoMedia => movie(r, f.offset, f.len),
        _ => None,
    }
}

fn jpeg(r: &mut Reader, off: u64) -> Option<i64> {
    let mut pos = off + 2;
    for _ in 0..MAX_SEGMENTS {
        let marker = r.u16be(pos)?;
        let size = u64::from(r.u16be(pos + 2)?);
        if marker == 0xFFE1 && r.bytes(pos + 4, 6)? == b"Exif\0\0" {
            return tiff(r, pos + 10);
        }
        if !(0xFFE0..=0xFFEF).contains(&marker) && marker != 0xFFFE {
            return None;
        }
        pos += 2 + size;
    }
    None
}

fn tiff(r: &mut Reader, base: u64) -> Option<i64> {
    let big = r.bytes(base, 2)? == b"MM";
    let u16_at = |r: &mut Reader, o| if big { r.u16be(o) } else { r.u16le(o) }.map(u64::from);
    let u32_at = |r: &mut Reader, o| if big { r.u32be(o) } else { r.u32le(o) }.map(u64::from);
    let find = |r: &mut Reader, ifd: u64, tag: u64| -> Option<u64> {
        let count = u16_at(r, base + ifd)?.min(MAX_TAGS);
        for i in 0..count {
            let entry = base + ifd + 2 + i * 12;
            if u16_at(r, entry)? == tag {
                return u32_at(r, entry + 8);
            }
        }
        None
    };
    let first = u32_at(r, base + 4)?;
    let original = find(r, first, EXIF_IFD).and_then(|ifd| find(r, ifd, DATE_TIME_ORIGINAL));
    let at = original.or_else(|| find(r, first, DATE_TIME))?;
    parse_exif_date(r.bytes(base + at, 19)?)
}

/// `YYYY:MM:DD HH:MM:SS`, in the camera's local time, which is what people expect to see.
fn parse_exif_date(s: &[u8]) -> Option<i64> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        s[range].iter().try_fold(0i64, |n, b| {
            b.is_ascii_digit().then(|| n * 10 + i64::from(b - b'0'))
        })
    };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, min, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !YEARS.contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 60
    {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if month <= 2 { year - 1 } else { year };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Creation time from the movie header (`moov/mvhd`).
fn movie(r: &mut Reader, off: u64, len: u64) -> Option<i64> {
    let mut pos = off;
    for _ in 0..MAX_BOXES {
        if pos + 16 > off + len {
            return None;
        }
        let (mut size, mut header) = (u64::from(r.u32be(pos)?), 8);
        if size == 1 {
            (size, header) = (r.u64be(pos + 8)?, 16);
        }
        if r.bytes(pos + 4, 4)? == b"moov" {
            let mvhd = pos + header;
            if r.bytes(mvhd + 4, 4)? != b"mvhd" {
                return None;
            }
            let created = if r.u8(mvhd + 8)? == 1 {
                r.u64be(mvhd + 12)?
            } else {
                u64::from(r.u32be(mvhd + 12)?)
            };
            let unix = i64::try_from(created).ok()?.checked_sub(QUICKTIME_EPOCH)?;
            // Cameras without a clock write zero, or the epoch of their own firmware.
            return (unix > 480_000_000 && unix < 4_102_444_800).then_some(unix);
        }
        if size < header {
            return None;
        }
        pos = pos.checked_add(size)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_dates() {
        assert_eq!(parse_exif_date(b"2024:05:01 12:30:11"), Some(1_714_566_611));
        assert_eq!(parse_exif_date(b"1970:01:01 00:00:00"), None);
        assert_eq!(parse_exif_date(b"0000:00:00 00:00:00"), None);
        assert_eq!(parse_exif_date(b"2024:13:01 12:30:11"), None);
        assert_eq!(parse_exif_date(b"    :  :     :  :  "), None);
    }
}
