//! Human-readable sizes, durations and dates.

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// Base-1024 size with one decimal, e.g. `1.5 GB`.
pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    // Rounding can push 1023.96 up to "1024.0"; promote it instead.
    if format!("{value:.1}") == "1024.0" && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn speed(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "-".to_owned();
    }
    format!("{}/s", size(bytes_per_sec as u64))
}

/// `45 s`, `3 min 20 s`, `2 h 05 min`.
pub fn duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {:02} min", secs / 3600, (secs % 3600) / 60),
    }
}

/// Remaining time estimate, or `None` while the rate is unknown.
pub fn eta(remaining_bytes: u64, bytes_per_sec: f64) -> Option<String> {
    if !bytes_per_sec.is_finite() || bytes_per_sec < 1.0 {
        return None;
    }
    let secs = (remaining_bytes as f64 / bytes_per_sec).ceil();
    // Beyond a week the estimate is noise.
    if secs > 7.0 * 86_400.0 {
        return Some("more than a week".to_owned());
    }
    Some(duration(secs as u64))
}

pub fn percent(part: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (part as f64 / total as f64).clamp(0.0, 1.0) as f32
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `2024-03-09 14:05` (UTC, as stored in the filesystem structures).
pub fn date_time(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Compact timestamp for file names: `20240309-140512`.
pub fn file_stamp(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Shortens the middle of long paths so the file name stays visible.
pub fn shorten_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return text.to_owned();
    }
    let keep = max_chars - 3;
    let tail = keep * 2 / 3;
    let head = keep - tail;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}...{end}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024), "1.0 KB");
        assert_eq!(size(1536 * 1024 * 1024), "1.5 GB");
        assert_eq!(size(5 * 1024u64.pow(4)), "5.0 TB");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(size(u64::MAX), "16777216.0 TB");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(5), "5 s");
        assert_eq!(duration(200), "3 min 20 s");
        assert_eq!(duration(7500), "2 h 05 min");
    }

    #[test]
    fn eta_needs_rate() {
        assert_eq!(eta(100, 0.0), None);
        assert_eq!(eta(1000, 10.0).as_deref(), Some("1 min 40 s"));
        assert_eq!(eta(u64::MAX, 1.0).as_deref(), Some("more than a week"));
    }

    #[test]
    fn dates() {
        assert_eq!(date_time(0), "1970-01-01 00:00");
        assert_eq!(date_time(1_709_993_100), "2024-03-09 14:05");
        assert_eq!(date_time(-86_400), "1969-12-31 00:00");
        assert_eq!(file_stamp(1_709_993_112), "20240309-140512");
    }

    #[test]
    fn counts_and_paths() {
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(12), "12");
        assert_eq!(shorten_middle("short", 20), "short");
        let s = shorten_middle("C:/very/long/path/to/some/deep/file.jpg", 20);
        assert_eq!(s.chars().count(), 20);
        assert!(s.ends_with("file.jpg"));
    }
}
