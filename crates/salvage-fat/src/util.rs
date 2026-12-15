//! Small helpers shared by the FAT and exFAT parsers.

use salvage_io::{BlockSource, Result, SalvageError};

/// Largest single read issued while streaming file data.
pub(crate) const STREAM_CHUNK: usize = 1 << 20;

/// Fills `buf` from `offset`, padding with zeros past the end of the source.
///
/// Truncated images are common in recovery work; a short read is not an error here.
pub(crate) fn read_zero_fill(src: &dyn BlockSource, offset: u64, buf: &mut [u8]) -> Result<()> {
    let mut done = 0usize;
    while done < buf.len() {
        let at = offset.saturating_add(done as u64);
        match src.read_at(at, &mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(source) => return Err(SalvageError::IoAt { offset: at, source }),
        }
    }
    buf[done..].fill(0);
    Ok(())
}

pub(crate) fn read_vec(src: &dyn BlockSource, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    read_zero_fill(src, offset, &mut v)?;
    Ok(v)
}

pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub(crate) fn le64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

pub(crate) fn utf16_to_string(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// Rejects names a healthy volume could not contain, which is how garbage in a
/// damaged directory cluster usually shows up.
pub(crate) fn name_is_sane(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().all(|c| c == ' ' || c == '.')
        && !name
            .chars()
            .any(|c| (c as u32) < 0x20 || c == '\u{7f}' || "\"*/:<>?\\|".contains(c))
}

// FAT stores local wall-clock time with no zone information, so there is nothing
// better to do than label it UTC. Displaying it back as UTC reproduces exactly what
// Windows shows for the same volume.
pub(crate) fn civil_to_unix(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> i64 {
    // Howard Hinnant's days_from_civil.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour * 3600 + min * 60 + sec
}

pub(crate) fn fat_time(date: u16, time: u16, tenths: u8) -> Option<i64> {
    if date == 0 {
        return None;
    }
    let day = i64::from(date & 0x1F);
    let month = i64::from((date >> 5) & 0xF);
    let year = 1980 + i64::from(date >> 9);
    let sec = i64::from(time & 0x1F) * 2;
    let min = i64::from((time >> 5) & 0x3F);
    let hour = i64::from(time >> 11);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some(civil_to_unix(year, month, day, hour, min, sec) + i64::from(tenths) / 100)
}

pub(crate) fn exfat_time(stamp: u32, increment_10ms: u8, utc_offset: u8) -> Option<i64> {
    if stamp == 0 {
        return None;
    }
    let sec = i64::from(stamp & 0x1F) * 2;
    let min = i64::from((stamp >> 5) & 0x3F);
    let hour = i64::from((stamp >> 11) & 0x1F);
    let day = i64::from((stamp >> 16) & 0x1F);
    let month = i64::from((stamp >> 21) & 0xF);
    let year = 1980 + i64::from(stamp >> 25);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let local = civil_to_unix(year, month, day, hour, min, sec) + i64::from(increment_10ms) / 100;
    if utc_offset & 0x80 != 0 {
        // Bits 0-6: signed count of 15-minute steps east of UTC.
        let steps = i64::from(((utc_offset & 0x7F) << 1) as i8 >> 1);
        Some(local - steps * 900)
    } else {
        Some(local)
    }
}

/// Collects diagnostics. Repetitive findings (one per damaged file) are folded into a
/// single line with a count so a badly damaged volume does not produce 100k notes.
#[derive(Default)]
pub(crate) struct Notes {
    plain: Vec<String>,
    counted: Vec<(&'static str, u64, String)>,
}

const MAX_PLAIN_NOTES: usize = 200;

impl Notes {
    pub fn add(&mut self, msg: impl Into<String>) {
        if self.plain.len() < MAX_PLAIN_NOTES {
            self.plain.push(msg.into());
        }
    }

    pub fn count(&mut self, kind: &'static str, example: impl FnOnce() -> String) {
        match self.counted.iter_mut().find(|(k, _, _)| *k == kind) {
            Some(slot) => slot.1 += 1,
            None => self.counted.push((kind, 1, example())),
        }
    }

    pub fn finish(self) -> Vec<String> {
        let mut out = self.plain;
        for (kind, n, example) in self.counted {
            out.push(format!("{kind}: {n} occurrence(s), first at {example}"));
        }
        out
    }
}

/// IBM code page 437 for bytes 0x80..=0xFF, the usual OEM code page of 8.3 names.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕',
    '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐',
    '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±',
    '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

pub(crate) fn cp437(b: u8) -> char {
    if b < 0x80 {
        b as char
    } else {
        CP437_HIGH[usize::from(b - 0x80)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_epoch_and_known_date() {
        assert_eq!(civil_to_unix(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(civil_to_unix(2000, 3, 1, 0, 0, 0), 951_868_800);
    }

    #[test]
    fn exfat_offset_is_applied() {
        // 2020-01-01 00:00:00 local, UTC+1 (4 steps of 15 min) => 23:00 previous day UTC.
        let stamp = (40u32 << 25) | (1 << 21) | (1 << 16);
        let utc = exfat_time(stamp, 0, 0x80 | 4).unwrap();
        assert_eq!(utc, 1_577_836_800 - 3600);
        // Negative offset: -5h = -20 steps = 0x6C in 7-bit two's complement.
        let utc = exfat_time(stamp, 0, 0x80 | 0x6C).unwrap();
        assert_eq!(utc, 1_577_836_800 + 5 * 3600);
        assert_eq!(exfat_time(stamp, 0, 0).unwrap(), 1_577_836_800);
    }

    #[test]
    fn fat_time_rejects_nonsense() {
        assert_eq!(fat_time(0, 0, 0), None);
        assert_eq!(fat_time((13 << 5) | 1, 0, 0), None);
    }
}
