//! End-to-end acceptance test: every image in the fixture corpus (real filesystems made by
//! real OS tools, plus deliberately corrupted variants) is scanned and fully recovered,
//! and each recovered file's SHA-256 must match the ground-truth manifest.
//!
//! Regenerate the corpus with `fixtures/make_fixtures.sh` (see fixtures/README.md).
//! Set DRIVESALVAGE_FIXTURES to use another directory.

use salvage_core::{
    CancelToken, FileRef, FileStatus, RecoverOptions, RecoveryReport, ScanOptions, Session,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Manifest {
    image: String,
    corruption: Option<String>,
    volumes: Vec<ManifestVolume>,
    #[serde(default)]
    files: Vec<ManifestFile>,
    #[serde(default)]
    carve: Vec<ManifestCarve>,
}

#[derive(Deserialize)]
struct ManifestVolume {
    index: usize,
    offset: u64,
}

#[derive(Deserialize)]
struct ManifestFile {
    volume: usize,
    path: String,
    size: u64,
    sha256: String,
    deleted: bool,
    expect: String,
}

#[derive(Deserialize)]
struct ManifestCarve {
    offset: u64,
    len: u64,
    ext: String,
    sha256: String,
}

fn fixture_dir() -> PathBuf {
    std::env::var_os("DRIVESALVAGE_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/out"))
}

fn manifests() -> Vec<(PathBuf, Manifest)> {
    let dir = fixture_dir();
    let entries = std::fs::read_dir(&dir).unwrap_or_else(|e| {
        panic!(
            "fixture corpus missing at {} ({e}); run fixtures/make_fixtures.sh",
            dir.display()
        )
    });
    let mut out: Vec<(PathBuf, Manifest)> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".manifest.json"))
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("manifest readable");
            let m: Manifest = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("bad manifest {}: {e}", p.display()));
            (dir.join(&m.image), m)
        })
        .collect();
    out.sort_by(|a, b| a.1.image.cmp(&b.1.image));
    assert!(!out.is_empty(), "no manifests in {}", dir.display());
    out
}

struct Outcome {
    image: String,
    exact_total: usize,
    exact_ok: usize,
    best_total: usize,
    best_ok: usize,
    failures: Vec<String>,
}

fn recover_everything(session: &Session) -> (RecoveryReport, tempfile::TempDir) {
    let mut selection = Vec::new();
    for v in session.volumes() {
        for &i in v.children(None) {
            selection.push(FileRef::Entry {
                volume: v.index,
                id: v.entries()[i].id,
            });
        }
    }
    selection.extend((0..session.carved().len()).map(|index| FileRef::Carved { index }));
    let dest = tempfile::tempdir().expect("tempdir");
    let report = session
        .recover(
            &selection,
            dest.path(),
            &RecoverOptions::default(),
            &mut |_| {},
            &CancelToken::new(),
        )
        .expect("recovery runs");
    (report, dest)
}

fn check_image(image_path: &Path, m: &Manifest) -> Outcome {
    let mut out = Outcome {
        image: m.image.clone(),
        exact_total: 0,
        exact_ok: 0,
        best_total: 0,
        best_ok: 0,
        failures: Vec::new(),
    };
    let mut session = Session::open_image(image_path, None).expect("image opens");
    let opts = ScanOptions {
        carve: !m.carve.is_empty(),
        ..Default::default()
    };
    session
        .scan(&opts, &mut |_| {}, &CancelToken::new())
        .expect("scan succeeds");

    // Map manifest volume index -> mounted volume by byte offset.
    let mut vol_names: HashMap<usize, String> = HashMap::new();
    for mv in &m.volumes {
        match session
            .volumes()
            .iter()
            .find(|v| v.detected.offset == mv.offset && v.is_mounted())
        {
            Some(v) => {
                vol_names.insert(mv.index, v.display_name());
            }
            None => out
                .failures
                .push(format!("volume at offset {} not mounted", mv.offset)),
        }
    }

    let (report, _dest) = recover_everything(&session);
    let by_source: HashMap<&str, (&str, &FileStatus)> = report
        .files
        .iter()
        .filter_map(|f| {
            f.sha256
                .as_deref()
                .map(|h| (f.source.as_str(), (h, &f.status)))
        })
        .collect();

    for f in &m.files {
        let Some(vname) = vol_names.get(&f.volume) else {
            continue;
        };
        let key = format!("{vname}/{}", f.path);
        let got = by_source.get(key.as_str()).copied().or_else(|| {
            f.deleted
                .then(|| deleted_match(&by_source, vname, &f.path))
                .flatten()
        });
        // A deleted file with no recognisable content can be right without the tool being
        // able to prove it; the bytes must match either way.
        let ok = got.is_some_and(|(h, status)| {
            h == f.sha256
                && (*status == FileStatus::Intact
                    || (f.deleted && matches!(status, FileStatus::Unconfirmed(_))))
        });
        match f.expect.as_str() {
            "exact" => {
                out.exact_total += 1;
                if ok {
                    out.exact_ok += 1;
                } else {
                    let what = match got {
                        None => "not recovered".to_string(),
                        Some((_, s)) if !matches!(s, FileStatus::Intact) => format!("status {s:?}"),
                        Some(_) => "content mismatch".to_string(),
                    };
                    out.failures.push(format!(
                        "{}{} ({} bytes): {what}",
                        f.path,
                        if f.deleted { " [deleted]" } else { "" },
                        f.size
                    ));
                }
            }
            "best_effort" => {
                out.best_total += 1;
                // Formatted-away files can only come back through carving, under a new name.
                if ok
                    || report
                        .files
                        .iter()
                        .any(|r| r.sha256.as_deref() == Some(&f.sha256))
                {
                    out.best_ok += 1;
                }
            }
            _ => {}
        }
    }

    for c in &m.carve {
        out.exact_total += 1;
        let found = session.carved().iter().position(|x| x.offset == c.offset);
        let hash = found.and_then(|i| {
            report.files.iter().find(|r| {
                r.source
                    .ends_with(&salvage_core::carved_name(&session.carved()[i]))
            })
        });
        match (found, hash) {
            (Some(i), Some(r))
                if session.carved()[i].len == c.len
                    && session.carved()[i].extension == c.ext
                    && r.sha256.as_deref() == Some(&c.sha256) =>
            {
                out.exact_ok += 1
            }
            (Some(i), _) => out.failures.push(format!(
                "carved {} at {}: got {} len {} (want {} len {})",
                c.ext,
                c.offset,
                session.carved()[i].extension,
                session.carved()[i].len,
                c.ext,
                c.len
            )),
            (None, _) => out
                .failures
                .push(format!("carved {} at {} not found", c.ext, c.offset)),
        }
    }
    if let Some(c) = &m.corruption {
        log_line(&format!("  corruption: {c}"));
    }
    out
}

/// FAT overwrites the first byte of a deleted 8.3 name, so a deleted `inner/photo.jpg`
/// can only come back as `_nner/_hoto.jpg`. Match components with that rule.
fn deleted_match<'a>(
    by_source: &HashMap<&'a str, (&'a str, &'a FileStatus)>,
    vname: &str,
    path: &str,
) -> Option<(&'a str, &'a FileStatus)> {
    let want: Vec<String> = path.split('/').map(str::to_lowercase).collect();
    let prefix = format!("{vname}/");
    by_source.iter().find_map(|(src, v)| {
        let rest = src.strip_prefix(&prefix)?;
        let got: Vec<String> = rest.split('/').map(str::to_lowercase).collect();
        let same = got.len() == want.len()
            && got.iter().zip(&want).all(|(g, w)| {
                g == w || (g.starts_with('_') && g.chars().skip(1).eq(w.chars().skip(1)))
            });
        same.then_some(*v)
    })
}

fn log_line(s: &str) {
    eprintln!("{s}");
}

#[test]
fn recovers_every_fixture_image() {
    let mut failed = Vec::new();
    for (path, m) in manifests() {
        let o = check_image(&path, &m);
        log_line(&format!(
            "{:<45} exact {:>3}/{:<3} best-effort {:>3}/{:<3}",
            o.image, o.exact_ok, o.exact_total, o.best_ok, o.best_total
        ));
        for f in &o.failures {
            log_line(&format!("    FAIL {f}"));
        }
        if !o.failures.is_empty() {
            failed.push(o.image);
        }
    }
    assert!(failed.is_empty(), "images with failures: {failed:?}");
}

/// Hostile-input soak: random sectors of real images are overwritten with garbage and the
/// whole pipeline must still finish (with whatever it can recover) without panicking.
/// One test per filesystem so that they run side by side.
#[test]
fn survives_random_corruption_fat32() {
    soak("fat32_mbr.img");
}

#[test]
fn survives_random_corruption_exfat() {
    soak("exfat_mbr.img");
}

#[test]
fn survives_random_corruption_ntfs() {
    soak("ntfs_mbr.img");
}

#[test]
fn survives_random_corruption_fat12() {
    soak("fat12_floppy.img");
}

fn soak(base: &str) {
    const ROUNDS: u64 = 40;
    let work = tempfile::tempdir().expect("tempdir");
    let clean = std::fs::read(fixture_dir().join(base)).expect("fixture image");
    for round in 0..ROUNDS {
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15 ^ ((round + 1) * 0x1000_0001));
        let mut img = clean.clone();
        // Most damage goes where the metadata lives: the first 4 MiB.
        let hot = img.len().min(4 << 20);
        for _ in 0..1 + rng.next() % 24 {
            let sector = (rng.next() as usize % (hot / 512)) * 512;
            let end = (sector + 512).min(img.len());
            for b in &mut img[sector..end] {
                *b = rng.next() as u8;
            }
        }
        if round % 10 == 9 {
            img.truncate(rng.next() as usize % img.len());
        }
        let path = work.path().join(format!("{base}.{round}"));
        std::fs::write(&path, &img).expect("write corrupted copy");

        let mut session = Session::open_image(&path, None).expect("open");
        let opts = ScanOptions {
            carve: round % 8 == 0,
            ..Default::default()
        };
        if session
            .scan(&opts, &mut |_| {}, &CancelToken::new())
            .is_ok()
        {
            let (report, _dest) = recover_everything(&session);
            assert!(
                report.completed,
                "{base} round {round}: recovery stopped early"
            );
        }
        std::fs::remove_file(&path).expect("cleanup");
    }
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}
