//! A file found by content is only "intact" when its length was proven.

use salvage_core::{CancelToken, Doubt, FileRef, FileStatus, ScanOptions, Session};

fn photo(size: usize) -> Vec<u8> {
    let mut f = b"\xFF\xD8\xFF\xC0\0\x0B\x08\0\x10\0\x10\x01\x01\x11\0".to_vec();
    f.extend_from_slice(b"\xFF\xDA\0\x08\x01\x01\0\0\x3F\0");
    f.resize(size - 2, 0x55);
    f.extend_from_slice(&[0xFF, 0xD9]);
    f
}

#[test]
fn video_overwritten_by_a_photo_is_not_called_intact() {
    let mut disk = b"\0\0\0\x10ftypisom\0\0\0\0\0\x40\0\0mdat".to_vec();
    disk.resize(6 << 20, 0x77);
    let photo = photo(500_000);
    disk[1 << 20..(1 << 20) + photo.len()].copy_from_slice(&photo);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("disk.img");
    std::fs::write(&image, &disk).unwrap();

    let mut session = Session::open_image(&image, None).unwrap();
    let cancel = CancelToken::new();
    let opts = ScanOptions {
        carve: true,
        ..Default::default()
    };
    session.scan(&opts, &mut |_| {}, &cancel).unwrap();
    let all = [0, 1].map(|index| FileRef::Carved { index });
    let dest = tempfile::tempdir().unwrap();
    let report = session
        .recover(&all, dest.path(), &Default::default(), &mut |_| {}, &cancel)
        .unwrap();
    let got: Vec<_> = report.files.iter().map(|f| &f.status).collect();
    // Only the recovered files are written; the report stays in memory.
    assert_eq!(std::fs::read_dir(&report.dest_dir).unwrap().count(), 1);
    assert_eq!(
        got,
        [&FileStatus::Unconfirmed(Doubt::Length), &FileStatus::Intact]
    );
}
