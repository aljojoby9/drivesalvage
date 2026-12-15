//! Turning names from a damaged filesystem into paths that are valid on Windows and macOS.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Longest component we emit, in bytes. NTFS/APFS allow 255 UTF-16 units / bytes;
/// staying well below leaves room for collision suffixes.
const MAX_COMPONENT_BYTES: usize = 200;

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Makes one path component safe on every supported destination filesystem.
pub(crate) fn sanitize_component(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    // Windows silently strips trailing dots and spaces, which would merge distinct names.
    let trimmed_len = out.trim_end_matches(['.', ' ']).len();
    if trimmed_len != out.len() {
        out.truncate(trimmed_len);
        out.push('_');
    }
    if out.is_empty() || out == "." || out == ".." {
        return "_".to_string();
    }

    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    truncate_utf8(&mut out, MAX_COMPONENT_BYTES);
    out
}

fn truncate_utf8(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
}

/// Hands out destination paths that never collide, treating names case-insensitively
/// because NTFS and APFS (default) are case-insensitive.
#[derive(Default)]
pub(crate) struct UniquePaths {
    used: HashSet<String>,
}

impl UniquePaths {
    pub(crate) fn claim(&mut self, path: PathBuf) -> PathBuf {
        if self.used.insert(key(&path)) {
            return path;
        }
        let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name.as_str(), ""),
        };
        for n in 2.. {
            let candidate = parent.join(format!("{stem} ({n}){ext}"));
            if self.used.insert(key(&candidate)) {
                return candidate;
            }
        }
        unreachable!("an unbounded counter always finds a free name")
    }
}

fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// `YYYY-MM-DD HH.MM.SS UTC` — dots because ':' is invalid in Windows file names.
pub(crate) fn utc_timestamp(unix_secs: u64) -> String {
    let (y, m, d, hh, mm, ss) = civil_from_unix(unix_secs as i64);
    format!("{y:04}-{m:02}-{d:02} {hh:02}.{mm:02}.{ss:02} UTC")
}

/// `YYYY-MM-DD HH:MM` for reports.
pub(crate) fn utc_datetime(unix_secs: i64) -> String {
    let (y, m, d, hh, mm, _) = civil_from_unix(unix_secs);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// Days-from-civil inverse (Howard Hinnant's algorithm), valid for the whole i64 range we use.
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_hostile_names() {
        assert_eq!(
            sanitize_component("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_component("CON"), "_CON");
        assert_eq!(sanitize_component("con.txt"), "_con.txt");
        assert_eq!(sanitize_component("console.txt"), "console.txt");
        assert_eq!(sanitize_component("name. "), "name_");
        assert_eq!(sanitize_component(""), "_");
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component("tab\there"), "tab_here");
        assert_eq!(
            sanitize_component("日本語のファイル.txt"),
            "日本語のファイル.txt"
        );
        let long = "é".repeat(300);
        let s = sanitize_component(&long);
        assert!(s.len() <= MAX_COMPONENT_BYTES && s.chars().all(|c| c == 'é'));
    }

    #[test]
    fn unique_paths_are_case_insensitive_and_keep_extensions() {
        let mut u = UniquePaths::default();
        assert_eq!(u.claim("v/a.txt".into()), PathBuf::from("v/a.txt"));
        assert_eq!(
            u.claim("v/A.TXT".into()),
            PathBuf::from("v").join("A (2).TXT")
        );
        assert_eq!(
            u.claim("v/a.txt".into()),
            PathBuf::from("v").join("a (3).txt")
        );
        assert_eq!(u.claim("v/.hidden".into()), PathBuf::from("v/.hidden"));
        assert_eq!(
            u.claim("v/.hidden".into()),
            PathBuf::from("v").join(".hidden (2)")
        );
    }

    #[test]
    fn formats_utc_dates() {
        assert_eq!(utc_timestamp(0), "1970-01-01 00.00.00 UTC");
        assert_eq!(utc_timestamp(1_709_164_800), "2024-02-29 00.00.00 UTC");
        assert_eq!(utc_datetime(1_798_761_599), "2026-12-31 23:59");
        assert_eq!(utc_datetime(-86_400), "1969-12-31 00:00");
    }
}
