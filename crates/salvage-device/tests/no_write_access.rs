//! Source-level guard: device code must never request write access. Only `image.rs`
//! (the imaging output file) and `repair.rs` (temp scripts for OS tools) may open files for writing.

use std::fs;
use std::path::Path;

const ALLOWED: &[&str] = &["image.rs"];

fn forbidden() -> Vec<String> {
    // Assembled at runtime so this file does not trip its own scan.
    ["GENERIC", "_WRITE"]
        .concat()
        .split('\n')
        .map(String::from)
        .chain([
            ["O_RD", "WR"].concat(),
            ["O_WR", "ONLY"].concat(),
            [".write(", "true)"].concat(),
            ["GENERIC", "_ALL"].concat(),
            ["FILE_ALL", "_ACCESS"].concat(),
            ["FILE_WRITE", "_DATA"].concat(),
        ])
        .collect()
}

#[test]
fn device_code_never_requests_write_access() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let patterns = forbidden();
    let mut scanned = 0;
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.extension().is_none_or(|e| e != "rs") || ALLOWED.contains(&name.as_str()) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        scanned += 1;
        for p in &patterns {
            assert!(
                !text.contains(p.as_str()),
                "{name} contains forbidden write-access token `{p}`"
            );
        }
    }
    assert!(
        scanned >= 5,
        "scan found too few source files ({scanned}); guard is not working"
    );
}

#[test]
fn imaging_output_is_the_only_writer() {
    let image =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/image.rs")).unwrap();
    assert!(
        image.contains(&[".write(", "true)"].concat()),
        "allow-list entry no longer needed"
    );
}
