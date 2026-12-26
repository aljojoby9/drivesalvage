//! Scans and recoveries that are stopped, lose their drive or meet bad sectors.

use salvage_core::{
    CancelToken, FileRef, FileStatus, RecoveryReport, SalvageError, ScanOptions, ScanPhase,
    ScanUpdate, Session,
};
use salvage_io::BlockSource;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;

const PHOTO: usize = 3_000_000;
const SPACING: usize = 4 << 20;
const PHOTOS: usize = 12;

struct Drive {
    data: Vec<u8>,
    bad_sector: Option<u64>,
    /// Reading at or behind this fails as if the drive was unplugged.
    unplugged_from: AtomicU64,
    /// Reading at or behind this presses Stop.
    stop_from: AtomicU64,
    stop: CancelToken,
}

impl Drive {
    fn new() -> Self {
        let mut data = vec![0u8; PHOTOS * SPACING];
        for (i, slot) in data.chunks_mut(SPACING).enumerate() {
            slot[..PHOTO].fill(0x55 + i as u8);
            slot[..25].copy_from_slice(
                b"\xFF\xD8\xFF\xC0\0\x0B\x08\0\x10\0\x10\x01\x01\x11\0\xFF\xDA\0\x08\x01\x01\0\0\x3F\0",
            );
            slot[PHOTO - 2..PHOTO].copy_from_slice(&[0xFF, 0xD9]);
        }
        Self {
            data,
            bad_sector: None,
            unplugged_from: AtomicU64::new(u64::MAX),
            stop_from: AtomicU64::new(u64::MAX),
            stop: CancelToken::new(),
        }
    }
}

impl BlockSource for Drive {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let end = offset + buf.len() as u64;
        if end > self.unplugged_from.load(SeqCst) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if end > self.stop_from.load(SeqCst) {
            self.stop.cancel();
        }
        if self
            .bad_sector
            .is_some_and(|s| offset < (s + 1) * 512 && end > s * 512)
        {
            return Err(io::Error::other("unreadable"));
        }
        buf.copy_from_slice(&self.data[offset as usize..end as usize]);
        Ok(buf.len())
    }
    fn describe(&self) -> String {
        "test drive".into()
    }
}

/// `arm` runs when the deep scan starts; finding partitions reads the end of the drive too.
fn scan(session: &mut Session, arm: impl Fn(), cancel: &CancelToken) -> Result<(), SalvageError> {
    let opts = ScanOptions {
        carve: true,
        ..Default::default()
    };
    let mut on_update = |u: &ScanUpdate| {
        if u.phase == ScanPhase::DeepScan && u.progress.is_none() {
            arm();
        }
    };
    session.scan(&opts, &mut on_update, cancel)
}

fn scanned(drive: Drive) -> (Session, Arc<Drive>) {
    let drive = Arc::new(drive);
    let mut session = Session::open_source(drive.clone());
    scan(&mut session, || {}, &CancelToken::new()).unwrap();
    assert_eq!(session.carved().len(), PHOTOS);
    (session, drive)
}

fn recover_all(session: &Session, dest: &Path, cancel: &CancelToken) -> RecoveryReport {
    let all: Vec<FileRef> = (0..session.carved().len())
        .map(|index| FileRef::Carved { index })
        .collect();
    session
        .recover(&all, dest, &Default::default(), &mut |_| {}, cancel)
        .unwrap()
}

/// Every file on the destination, with its content.
fn saved(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(saved(&path));
        } else {
            out.push(std::fs::read(&path).unwrap());
        }
    }
    out
}

/// Only whole photos may be left behind, exactly those the report calls recovered.
fn assert_only_whole_photos(report: &RecoveryReport, drive: &Drive) {
    let files = saved(&report.dest_dir);
    assert_eq!(files.len() as u64, report.intact);
    assert!(files.iter().all(|f| drive
        .data
        .chunks(SPACING)
        .any(|slot| slot[..PHOTO] == f[..])));
}

#[test]
fn unplugging_during_a_deep_scan_keeps_what_was_found() {
    let drive = Arc::new(Drive::new());
    let mut session = Session::open_source(drive.clone());
    let unplug = || drive.unplugged_from.store(6 * SPACING as u64, SeqCst);
    let result = scan(&mut session, unplug, &CancelToken::new());
    assert!(matches!(result, Err(SalvageError::Disconnected)));
    assert_eq!(session.carved().len(), 6);
    assert!(session.bad_map().is_empty(), "gone is not the same as bad");
}

#[test]
fn stopping_a_deep_scan_keeps_what_was_found() {
    let drive = Arc::new(Drive::new());
    let mut session = Session::open_source(drive.clone());
    let arm = || drive.stop_from.store(9 * SPACING as u64, SeqCst);
    let result = scan(&mut session, arm, &drive.stop);
    assert!(matches!(result, Err(SalvageError::Cancelled)));
    // Stop is pressed while reading ahead, at most a few blocks before the scan gets there.
    let found = session.carved().len();
    assert!((5..=9).contains(&found), "{found}");
}

#[test]
fn unplugging_during_recovery_leaves_no_partial_files() {
    let (session, drive) = scanned(Drive::new());
    drive
        .unplugged_from
        .store(4 * SPACING as u64 + 1_500_000, SeqCst);
    let dest = tempfile::tempdir().unwrap();
    let report = recover_all(&session, dest.path(), &CancelToken::new());
    assert!(!report.completed);
    assert_eq!(
        report.aborted_reason,
        Some(SalvageError::Disconnected.to_string())
    );
    assert_eq!((report.intact, report.failed), (4, 1));
    assert_only_whole_photos(&report, &drive);
}

#[test]
fn stopping_a_recovery_leaves_no_partial_files() {
    let drive = Drive::new();
    let stop = drive.stop.clone();
    let (session, drive) = scanned(drive);
    drive
        .stop_from
        .store(4 * SPACING as u64 + 1_500_000, SeqCst);
    let dest = tempfile::tempdir().unwrap();
    let report = recover_all(&session, dest.path(), &stop);
    assert_eq!(report.aborted_reason.as_deref(), Some("Cancelled by user"));
    assert_eq!((report.intact, report.failed), (4, 0));
    assert_only_whole_photos(&report, &drive);
}

#[test]
fn a_bad_sector_damages_only_its_own_file() {
    let mut drive = Drive::new();
    let at = 2 * SPACING + 1_000_448;
    drive.bad_sector = Some(at as u64 / 512);
    let (session, drive) = scanned(drive);
    let dest = tempfile::tempdir().unwrap();
    let report = recover_all(&session, dest.path(), &CancelToken::new());
    assert!(report.completed);
    assert_eq!(report.intact, PHOTOS as u64 - 1);
    let damaged = &report.files[2];
    assert!(matches!(
        damaged.status,
        FileStatus::Damaged {
            unreadable: 512,
            overwritten: 0,
            missing: 0
        }
    ));
    let mut expected = drive.data[2 * SPACING..2 * SPACING + PHOTO].to_vec();
    expected[1_000_448..1_000_960].fill(0);
    let copy = std::fs::read(damaged.dest.as_ref().unwrap()).unwrap();
    assert!(copy == expected);
}
