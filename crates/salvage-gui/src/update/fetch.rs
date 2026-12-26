//! Finds the newest release on the download page and fetches its installer.
//!
//! Uses the `curl` that comes with Windows and macOS, which trusts the same certificates as
//! the rest of the computer and gets its security fixes from the system's own updates.

use salvage_core::{CancelToken, SalvageError};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

type Result<T> = std::result::Result<T, SalvageError>;

/// Fixed when the app is built. The app runs as administrator, so nothing a user or another
/// program can set later may decide where updates come from.
const PROJECT: &str = match option_env!("DRIVESALVAGE_UPDATE_SOURCE") {
    Some(test_server) => test_server,
    None => "https://github.com/aljojoby9/drivesalvage",
};
const MAX_INSTALLER: u64 = 500 << 20;
const FILE_NAME: (&str, &str) = if cfg!(windows) {
    ("DriveSalvage-Setup-", "-x64.exe")
} else {
    ("DriveSalvage-", "-macOS-universal.dmg")
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|p| {
            let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| p.parse().ok()).flatten()
        });
        let version = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self(version))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub size: Option<u64>,
    sha256: String,
}

impl Release {
    fn file_name(&self) -> String {
        format!("{}{}{}", FILE_NAME.0, self.version, FILE_NAME.1)
    }

    fn url(&self) -> String {
        format!(
            "{PROJECT}/releases/download/v{}/{}",
            self.version,
            self.file_name()
        )
    }
}

pub fn download_page() -> String {
    format!("{PROJECT}/releases/latest")
}

/// The newest release, if it is newer than this app.
pub fn newer_release(cancel: &CancelToken) -> Result<Option<Release>> {
    let sums = format!("{PROJECT}/releases/latest/download/SHA256SUMS.txt");
    let list = run(curl().arg(sums), cancel, || {})?;
    let mut newest = find_release(&String::from_utf8_lossy(&list)).ok_or_else(|| {
        SalvageError::Other("The download page lists no version for this computer.".into())
    })?;
    let own = Version::parse(env!("CARGO_PKG_VERSION"));
    if own.is_some_and(|own| newest.version <= own) {
        return Ok(None);
    }
    // Only for the progress bar, so an answer without a size is fine.
    newest.size = run(curl().arg("--head").arg(newest.url()), cancel, || {})
        .ok()
        .and_then(|headers| content_length(&String::from_utf8_lossy(&headers)));
    Ok(Some(newest))
}

/// Saves the installer in `dir` and returns its path once its fingerprint is confirmed.
pub fn download(
    release: &Release,
    dir: &Path,
    cancel: &CancelToken,
    on_progress: impl Fn(u64),
) -> Result<PathBuf> {
    let file = dir.join(release.file_name());
    let mut cmd = curl();
    cmd.arg("--max-filesize").arg(MAX_INSTALLER.to_string());
    cmd.arg("--output").arg(&file).arg(release.url());
    run(&mut cmd, cancel, || {
        on_progress(std::fs::metadata(&file).map_or(0, |m| m.len()));
    })?;
    if sha256(&file)? != release.sha256 {
        let _ = std::fs::remove_file(&file);
        return Err(SalvageError::Other(
            "The downloaded file is not the one that was published, so it was deleted. \
             Try again later, or on a different network."
                .into(),
        ));
    }
    Ok(file)
}

fn find_release(sums: &str) -> Option<Release> {
    sums.lines()
        .filter_map(|line| {
            let (hash, name) = line.split_once(char::is_whitespace)?;
            let name = name.trim().trim_start_matches('*');
            let version = name.strip_prefix(FILE_NAME.0)?.strip_suffix(FILE_NAME.1)?;
            let valid = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
            Some(Release {
                version: Version::parse(version)?,
                size: None,
                sha256: valid.then(|| hash.to_ascii_lowercase())?,
            })
        })
        .max_by_key(|r| r.version)
}

/// The last one counts: the first answers only point to where the file is.
fn content_length(headers: &str) -> Option<u64> {
    headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .filter_map(|(_, value)| value.trim().parse().ok())
        .next_back()
}

fn sha256(file: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(hex::encode(hash.finalize()))
}

fn curl() -> Command {
    let exe = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Path::new(&root).join(r"System32\curl.exe")
    } else {
        PathBuf::from("/usr/bin/curl")
    };
    let protocol = if PROJECT.starts_with("http://127.0.0.1:") {
        "=http"
    } else {
        "=https"
    };
    let mut cmd = Command::new(exe);
    // Must come first: ignores a personal curl settings file, which could turn checks off.
    cmd.arg("-q");
    cmd.args(["--fail", "--silent", "--show-error", "--location"]);
    cmd.args(["--proto", protocol, "--proto-redir", protocol]);
    cmd.args(["--connect-timeout", "15"]);
    cmd.args(["--speed-limit", "500", "--speed-time", "30"]);
    for name in [
        "CURL_CA_BUNDLE",
        "CURL_SSL_BACKEND",
        "SSL_CERT_DIR",
        "SSL_CERT_FILE",
        "SSLKEYLOGFILE",
    ] {
        cmd.env_remove(name);
    }
    crate::platform::hide_console(&mut cmd);
    cmd
}

/// Runs curl to its end and returns what it printed. `tick` is called several times a second.
fn run(cmd: &mut Command, cancel: &CancelToken, mut tick: impl FnMut()) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            log::error!("cannot start curl: {e}");
            SalvageError::Other("This computer has no tool to download updates with.".into())
        })?;
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(SalvageError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        tick();
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut out = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut out)?;
    }
    if status.success() {
        return Ok(out);
    }
    let mut said = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut said);
    }
    log::error!("download failed ({status}): {}", said.trim());
    Err(SalvageError::Other(explain(status.code()).into()))
}

/// Meanings of curl's exit codes, from its manual.
fn explain(code: Option<i32>) -> &'static str {
    match code {
        Some(5..=7 | 28) => {
            "The download page could not be reached. Check that this computer is connected to \
             the internet, then try again."
        }
        Some(22) => "The download page did not have the file. Try again later.",
        Some(35 | 51 | 58 | 60) => {
            "A secure connection to the download page could not be made. A company network may \
             be blocking it; ask your IT team."
        }
        Some(23) => "The update could not be saved. Check that this computer has free space.",
        _ => "The connection was interrupted. Try again.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "A58FC0806A0FEBE68E78FC0ED9BA3683310B0986C879713D540615FF1BD17CC8";

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version("0.10.0") > version("0.9.12"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert_eq!(version("0.3.0").to_string(), "0.3.0");
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.+3",
            "1.2.3-beta",
            "../1.2.3",
            "1..2",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn finds_the_file_for_this_system() {
        let sums = format!(
            "{HASH}  DriveSalvage-1.4.0-macOS-universal.dmg\n\
             {HASH} *DriveSalvage-Setup-1.4.0-x64.exe\r\n"
        );
        let release = find_release(&sums).unwrap();
        assert_eq!(release.version, version("1.4.0"));
        assert_eq!(release.sha256, HASH.to_ascii_lowercase());
        assert!(release.url().starts_with("https://github.com/"));
        assert!(release.url().contains("/releases/download/v1.4.0/"));
    }

    #[test]
    fn ignores_lists_that_make_no_sense() {
        let name = format!("{}1.4.0{}", FILE_NAME.0, FILE_NAME.1);
        let odd = format!("{}1.4/../0{}", FILE_NAME.0, FILE_NAME.1);
        for bad in [
            String::new(),
            "<html>not found</html>".into(),
            format!("1234  {name}"),
            format!("{}  {name}", "z".repeat(64)),
            format!("{HASH}  {odd}"),
        ] {
            assert_eq!(find_release(&bad), None, "{bad}");
        }
    }

    #[test]
    fn size_comes_from_the_last_answer() {
        let headers = "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n\
                       HTTP/1.1 200 OK\r\ncontent-length: 8457719\r\n\r\n";
        assert_eq!(content_length(headers), Some(8_457_719));
        assert_eq!(content_length("HTTP/1.1 200 OK\r\n"), None);
    }
}
