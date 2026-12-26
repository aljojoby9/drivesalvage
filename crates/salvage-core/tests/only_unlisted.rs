//! The faster deep scan passes over files that are already listed, but only where the folders
//! can be trusted.

use salvage_core::{CancelToken, ScanOptions, Session};
use salvage_io::BlockSource;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;

const SECTOR: usize = 512;
const CLUSTER: usize = 4096;
const RESERVED: usize = 32;
const CLUSTERS: usize = 66_000;
const FAT_SECTORS: usize = (CLUSTERS + 2) * 4 / SECTOR + 1;
const PHOTO: usize = 10 << 20;
const PHOTO_CLUSTERS: usize = PHOTO / CLUSTER;
/// A photo in free space, from a time before the volume was formatted.
const LOST: usize = 20_000;

fn at(cluster: usize) -> usize {
    (RESERVED + FAT_SECTORS) * SECTOR + (cluster - 2) * CLUSTER
}

fn put_photo(disk: &mut [u8], cluster: usize) {
    let slot = &mut disk[at(cluster)..at(cluster) + PHOTO];
    slot.fill(0x55);
    slot[..25].copy_from_slice(
        b"\xFF\xD8\xFF\xC0\0\x0B\x08\0\x10\0\x10\x01\x01\x11\0\xFF\xDA\0\x08\x01\x01\0\0\x3F\0",
    );
    slot[PHOTO - 2..].copy_from_slice(&[0xFF, 0xD9]);
}

/// A FAT32 volume with three listed photos and one lost one. Only the start is stored; the
/// rest reads as zeros.
fn volume() -> Vec<u8> {
    let mut disk = vec![0u8; at(LOST) + PHOTO];
    disk[..11].copy_from_slice(b"\xEB\x58\x90MSDOS5.0");
    disk[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    disk[13] = (CLUSTER / SECTOR) as u8;
    disk[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    disk[16] = 1;
    disk[21] = 0xF8;
    let sectors = (at(CLUSTERS + 2) / SECTOR) as u32;
    disk[32..36].copy_from_slice(&sectors.to_le_bytes());
    disk[36..40].copy_from_slice(&(FAT_SECTORS as u32).to_le_bytes());
    disk[44] = 2;
    disk[66] = 0x29;
    disk[71..90].copy_from_slice(b"TEST       FAT32   ");
    disk[510..512].copy_from_slice(&[0x55, 0xAA]);

    link(&mut disk, 2, 0x0FFF_FFFF);
    for i in 0..3 {
        let first = 10 + i * PHOTO_CLUSTERS;
        put_photo(&mut disk, first);
        for c in first..first + PHOTO_CLUSTERS - 1 {
            link(&mut disk, c, c as u32 + 1);
        }
        link(&mut disk, first + PHOTO_CLUSTERS - 1, 0x0FFF_FFFF);
        let entry = &mut disk[at(2) + i * 32..][..32];
        entry[..11].copy_from_slice(format!("PHOTO{i}  JPG").as_bytes());
        entry[11] = 0x20;
        entry[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&(PHOTO as u32).to_le_bytes());
    }
    put_photo(&mut disk, LOST);
    disk
}

fn link(disk: &mut [u8], cluster: usize, next: u32) {
    let i = RESERVED * SECTOR + cluster * 4;
    disk[i..i + 4].copy_from_slice(&next.to_le_bytes());
}

struct Drive {
    data: Vec<u8>,
    len: u64,
    read: AtomicU64,
}

impl BlockSource for Drive {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read.fetch_add(buf.len() as u64, SeqCst);
        let known = self.data.get(offset as usize..).unwrap_or(&[]);
        let n = known.len().min(buf.len());
        buf[..n].copy_from_slice(&known[..n]);
        buf[n..].fill(0);
        Ok(buf.len())
    }
    fn describe(&self) -> String {
        "test drive".into()
    }
}

const WHOLE: u64 = ((RESERVED + FAT_SECTORS) * SECTOR + CLUSTERS * CLUSTER) as u64;

struct Outcome {
    found: Vec<u64>,
    /// Finds left out because they are listed with their names, so they were looked at.
    duplicates: usize,
    read: u64,
}

fn deep_scan(data: Vec<u8>, len: u64, only_unlisted: bool) -> Outcome {
    let drive = Arc::new(Drive {
        data,
        len,
        read: AtomicU64::new(0),
    });
    let mut session = Session::open_source(drive.clone());
    let opts = ScanOptions {
        carve: true,
        carve_only_unlisted: only_unlisted,
        ..Default::default()
    };
    session
        .scan(&opts, &mut |_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(session.volumes()[0].totals().files, 3);
    Outcome {
        found: session.carved().iter().map(|c| c.offset).collect(),
        duplicates: session.duplicates_hidden(),
        read: drive.read.load(SeqCst),
    }
}

#[test]
fn listed_files_are_passed_over_and_lost_ones_still_found() {
    let full = deep_scan(volume(), WHOLE, false);
    assert_eq!((full.found, full.duplicates), (vec![at(LOST) as u64], 3));

    let fast = deep_scan(volume(), WHOLE, true);
    assert_eq!((fast.found, fast.duplicates), (vec![at(LOST) as u64], 0));
    let saved = full.read - fast.read;
    // The first and last block of the listed area are shared with something else.
    assert!(
        saved >= (3 * PHOTO - (2 << 20)) as u64,
        "saved only {saved} bytes"
    );
}

#[test]
fn nothing_is_passed_over_when_two_files_claim_the_same_space() {
    let mut disk = volume();
    // The second photo's entry now points into the middle of the first.
    disk[at(2) + 32 + 26..][..2].copy_from_slice(&20u16.to_le_bytes());
    disk[at(2) + 32 + 28..][..4].copy_from_slice(&((PHOTO - 10 * CLUSTER) as u32).to_le_bytes());
    let second = at(10 + PHOTO_CLUSTERS) as u64;
    let scan = deep_scan(disk, WHOLE, true);
    assert_eq!(scan.found, [second, at(LOST) as u64]);
    assert_eq!(scan.duplicates, 2);
}

#[test]
fn nothing_is_passed_over_on_a_volume_that_is_cut_short() {
    let disk = volume();
    let len = disk.len() as u64;
    let scan = deep_scan(disk, len, true);
    assert_eq!((scan.found, scan.duplicates), (vec![at(LOST) as u64], 3));
}
