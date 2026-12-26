//! Speed and memory measurements on synthetic drives.
//!
//! `cargo run --release -p salvage-core --example bench [scan|unlisted|photos|large|scattered|copy|volume]`
//!
//! Simulated drives take as long per request as real ones would, because on real hardware
//! waiting for the drive, not the CPU, decides how long most work takes. `BENCH_DEST` puts
//! the output files on another disk.

use salvage_core::{
    CancelToken, CarveOptions, FileRef, ImagingOptions, RecoveryReport, ScanOptions, Session,
};
use salvage_io::{BlockSource, MemorySource};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Counting;

static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(used, Relaxed);
        System.alloc(layout)
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(used, Relaxed);
        System.alloc_zeroed(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Relaxed);
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f`; returns its result, the seconds it took and the MB it needed at most.
fn measure<T>(f: impl FnOnce() -> T) -> (T, f64, f64) {
    let before = USED.load(Relaxed);
    PEAK.store(before, Relaxed);
    let started = Instant::now();
    let out = f();
    let secs = started.elapsed().as_secs_f64();
    let peak = PEAK.load(Relaxed).saturating_sub(before);
    (out, secs, peak as f64 / 1e6)
}

/// A drive that answers one request at a time, at a given speed.
struct SimDrive {
    data: Vec<u8>,
    /// The drive reads as zeros behind `data`.
    len: u64,
    bytes_per_sec: f64,
    per_request: Duration,
    bytes: AtomicU64,
    requests: AtomicU64,
    /// Where the last request ended, and how far the head has moved in total.
    head: Mutex<(u64, u64)>,
}

impl SimDrive {
    fn new(data: Vec<u8>, mb_per_sec: f64, per_request: Duration) -> Self {
        Self {
            len: data.len() as u64,
            data,
            bytes_per_sec: mb_per_sec * 1e6,
            per_request,
            bytes: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            head: Mutex::new((0, 0)),
        }
    }

    fn reset(&self) {
        self.bytes.store(0, Relaxed);
        self.requests.store(0, Relaxed);
        *self.head.lock().unwrap() = (0, 0);
    }
}

impl BlockSource for SimDrive {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut head = self.head.lock().unwrap();
        let started = Instant::now();
        let n = (self.len.saturating_sub(offset)).min(buf.len() as u64) as usize;
        let known = self.data.get(offset as usize..).unwrap_or(&[]);
        let k = known.len().min(n);
        buf[..k].copy_from_slice(&known[..k]);
        buf[k..n].fill(0);
        head.1 += head.0.abs_diff(offset);
        head.0 = offset + n as u64;
        self.bytes.fetch_add(n as u64, Relaxed);
        self.requests.fetch_add(1, Relaxed);
        let due = self.per_request + Duration::from_secs_f64(n as f64 / self.bytes_per_sec);
        // Sleeping overshoots by up to a millisecond, which is as long as a whole request.
        if let Some(most) = due.checked_sub(started.elapsed() + Duration::from_millis(1)) {
            std::thread::sleep(most);
        }
        while started.elapsed() < due {
            std::hint::spin_loop();
        }
        Ok(n)
    }
    fn describe(&self) -> String {
        "bench".into()
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn fill(&mut self, buf: &mut [u8]) {
        for c in buf.chunks_mut(8) {
            let v = self.next().to_le_bytes();
            c.copy_from_slice(&v[..c.len()]);
        }
    }
}

fn jpeg(rng: &mut Rng, size: usize) -> Vec<u8> {
    let mut f = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
    f.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    f.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8, 0x10, 0, 0x10, 0, 1, 1, 0x11, 0]);
    f.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0]);
    let start = f.len();
    f.resize(start + size, 0);
    rng.fill(&mut f[start..]);
    for b in &mut f[start..] {
        if *b == 0xFF {
            *b = 0xFE;
        }
    }
    f.extend_from_slice(&[0xFF, 0xD9]);
    f
}

fn mp4(rng: &mut Rng, size: usize) -> Vec<u8> {
    let mut f = vec![0, 0, 0, 16];
    f.extend_from_slice(b"ftypisom\0\0\0\0");
    f.extend_from_slice(&(size as u32 + 8).to_be_bytes());
    f.extend_from_slice(b"mdat");
    let start = f.len();
    f.resize(start + size, 0);
    rng.fill(&mut f[start..]);
    f.extend_from_slice(&[0, 0, 0, 8]);
    f.extend_from_slice(b"moov");
    f
}

fn main() {
    let only = std::env::args().nth(1);
    let benches: [(&str, fn()); 7] = [
        ("scan", bench_scan),
        ("unlisted", bench_unlisted),
        ("photos", bench_photos),
        ("large", bench_large),
        ("scattered", bench_scattered),
        ("copy", bench_copy),
        ("volume", bench_volume),
    ];
    for (name, run) in benches {
        if only.as_deref().is_none_or(|o| o == name) {
            run();
        }
    }
}

fn output_dir() -> tempfile::TempDir {
    match std::env::var_os("BENCH_DEST") {
        Some(dir) => tempfile::tempdir_in(PathBuf::from(dir)),
        None => tempfile::tempdir(),
    }
    .expect("output folder")
}

/// A drive full of photos, videos and free space.
fn bench_scan() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut disk = Vec::new();
    let mut files = 0;
    for round in 0..8 {
        for _ in 0..30 {
            let size = 2_000_000 + (rng.next() % 3_000_000) as usize;
            disk.extend(jpeg(&mut rng, size));
            disk.resize(disk.len().next_multiple_of(4096), 0);
            files += 1;
        }
        disk.extend(mp4(&mut rng, 40_000_000));
        disk.resize(disk.len().next_multiple_of(4096), 0);
        files += 1;
        // Free space: leftovers of older data on even rounds, never-used on odd ones.
        let at = disk.len();
        disk.resize(at + (32 << 20), 0);
        if round % 2 == 0 {
            rng.fill(&mut disk[at..]);
        }
    }
    let mut src = SimDrive::new(disk, f64::INFINITY, Duration::ZERO);
    let mb = src.len() as f64 / 1e6;
    let (found, cpu, peak) = measure(|| deep_scan(&src));
    let read = src.bytes.load(Relaxed) as f64 / 1e6;
    let requests = src.requests.load(Relaxed);
    println!("deep scan of {mb:.0} MB: found {found} of {files} files");
    println!("  read {:.3}x the drive in {requests} requests", read / mb);
    println!("  instant drive: {cpu:.2} s, peak {peak:.0} MB");
    src.bytes_per_sec = 400e6;
    src.per_request = Duration::from_micros(300);
    let (_, secs, _) = measure(|| deep_scan(&src));
    println!(
        "  400 MB/s drive: {secs:.2} s; the drive alone needs {:.2} s",
        mb / 400.0
    );
}

fn deep_scan(src: &SimDrive) -> usize {
    let mut found = Vec::new();
    salvage_scan::deep_scan(
        src,
        &[],
        &CarveOptions::default(),
        &mut |_| {},
        &mut found,
        &CancelToken::new(),
    )
    .1
    .expect("deep scan");
    found.len()
}

fn recover(session: &Session, files: &[FileRef]) -> (RecoveryReport, f64, f64) {
    let dir = output_dir();
    measure(|| {
        session
            .recover(
                files,
                dir.path(),
                &Default::default(),
                &mut |_| {},
                &CancelToken::new(),
            )
            .expect("recover")
    })
}

fn all_carved(session: &mut Session) -> Vec<FileRef> {
    let opts = ScanOptions {
        carve: true,
        ..Default::default()
    };
    session
        .scan(&opts, &mut |_| {}, &CancelToken::new())
        .expect("scan");
    (0..session.carved().len())
        .map(|index| FileRef::Carved { index })
        .collect()
}

/// Thousands of small photos, where per-file overhead matters more than throughput.
fn bench_photos() {
    const FILES: usize = 2000;
    let mut rng = Rng(99);
    let mut disk = Vec::new();
    for _ in 0..FILES {
        disk.extend(jpeg(&mut rng, 100_000));
        disk.resize(disk.len().next_multiple_of(4096), 0);
    }
    let mut session = Session::open_source(Arc::new(MemorySource::new(disk, "bench")));
    let files = all_carved(&mut session);
    let (report, secs, peak) = recover(&session, &files);
    println!(
        "recovery of {FILES} small photos: {} intact in {secs:.2} s, peak {peak:.0} MB",
        report.intact
    );
}

/// A few long videos, where throughput is everything.
fn bench_large() {
    let mut rng = Rng(7);
    let mut disk = Vec::new();
    for _ in 0..3 {
        disk.extend(mp4(&mut rng, 400_000_000));
        disk.resize(disk.len().next_multiple_of(4096), 0);
    }
    for (name, speed) in [("instant", f64::INFINITY), ("400 MB/s", 400.0)] {
        let drive = SimDrive::new(std::mem::take(&mut disk), speed, Duration::ZERO);
        let mb = drive.len() as f64 / 1e6;
        let drive = Arc::new(drive);
        let mut session = Session::open_source(drive.clone());
        let files = all_carved(&mut session);
        let (report, secs, peak) = recover(&session, &files);
        println!(
            "recovery of 3 long videos ({mb:.0} MB), {name} drive: {} intact in {secs:.2} s ({:.0} MB/s), peak {peak:.0} MB",
            report.intact,
            mb / secs
        );
        drop(session);
        disk = Arc::into_inner(drive).expect("drive is free again").data;
    }
}

/// A FAT32 volume of `files` files in folders of 500, their contents in shuffled order.
/// Every tenth file is deleted and lies where a live file is now.
fn fat_volume(files: u32, clusters_per_file: u32) -> (Vec<u8>, u64) {
    const PER_DIR: u32 = 500;
    const CLUSTER: u32 = 512;
    const RESERVED: u32 = 32;
    let dirs = files.div_ceil(PER_DIR);
    let dir_clusters = (PER_DIR * 32).div_ceil(CLUSTER);
    let root_clusters = (dirs * 32).div_ceil(CLUSTER);
    let first_file = 2 + root_clusters + dirs * dir_clusters;
    let clusters = (first_file + files * clusters_per_file).max(70_000);
    let fat_sectors = (clusters * 4).div_ceil(CLUSTER);
    let data_at = ((RESERVED + fat_sectors) * CLUSTER) as usize;
    let total_sectors = RESERVED + fat_sectors + clusters - 2;
    let at = |cluster: u32| data_at + ((cluster - 2) * CLUSTER) as usize;

    let mut disk = vec![0u8; at(first_file)];
    let boot = &mut disk[..512];
    boot[..11].copy_from_slice(b"\xEB\x58\x90MSDOS5.0");
    boot[11..13].copy_from_slice(&(CLUSTER as u16).to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    boot[16] = 1;
    boot[21] = 0xF8;
    boot[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    boot[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    boot[44..48].copy_from_slice(&2u32.to_le_bytes());
    boot[66] = 0x29;
    boot[71..90].copy_from_slice(b"BENCH      FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);

    let chain = |disk: &mut Vec<u8>, first: u32, count: u32| {
        for c in first..first + count {
            let next = if c + 1 == first + count {
                0x0FFF_FFFF
            } else {
                c + 1
            };
            let i = (RESERVED * CLUSTER + c * 4) as usize;
            disk[i..i + 4].copy_from_slice(&next.to_le_bytes());
        }
    };
    let entry = |name: &str, attr: u8, cluster: u32, size: u32| {
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(name.as_bytes());
        e[11] = attr;
        e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e
    };
    chain(&mut disk, 2, root_clusters);
    let mut slots: Vec<u32> = (0..files).collect();
    let mut rng = Rng(5);
    for i in (1..slots.len()).rev() {
        slots.swap(i, (rng.next() % (i as u64 + 1)) as usize);
    }
    for d in 0..dirs {
        let first = 2 + root_clusters + d * dir_clusters;
        chain(&mut disk, first, dir_clusters);
        let i = at(2) + (d * 32) as usize;
        disk[i..i + 32].copy_from_slice(&entry(&format!("DIR{d:05}   "), 0x10, first, 0));
        for f in d * PER_DIR..((d + 1) * PER_DIR).min(files) {
            let deleted = f % 10 == 9;
            let slot = slots[(f - u32::from(deleted)) as usize];
            let cluster = first_file + slot * clusters_per_file;
            let mut e = entry(
                &format!("F{f:07}JPG"),
                0x20,
                cluster,
                clusters_per_file * CLUSTER,
            );
            if deleted {
                e[0] = 0xE5;
            } else {
                chain(&mut disk, cluster, clusters_per_file);
            }
            let i = at(first) + ((f % PER_DIR) * 32) as usize;
            disk[i..i + 32].copy_from_slice(&e);
        }
    }
    (disk, u64::from(total_sectors) * u64::from(CLUSTER))
}

/// A pen drive that is three quarters full of files that are still listed.
fn bench_unlisted() {
    let (disk, used) = fat_volume(120, 8192);
    let mut drive = SimDrive::new(disk, 100.0, Duration::from_micros(300));
    // One file in ten is deleted, which leaves its space free.
    drive.len = used * 9 / 10 * 4 / 3;
    let mb = drive.len as f64 / 1e6;
    let drive = Arc::new(drive);
    for (name, carve_only_unlisted) in [("everything", false), ("unlisted space only", true)] {
        drive.reset();
        let mut session = Session::open_source(drive.clone());
        let opts = ScanOptions {
            carve: true,
            carve_only_unlisted,
            ..Default::default()
        };
        let (_, secs, _) = measure(|| {
            session
                .scan(&opts, &mut |_| {}, &CancelToken::new())
                .expect("scan")
        });
        println!(
            "deep scan of a {mb:.0} MB pen drive, {name}: {secs:.2} s, read {:.0} MB",
            drive.bytes.load(Relaxed) as f64 / 1e6
        );
    }
}

/// Files whose names say nothing about where they are, as on any drive used for a while.
fn bench_scattered() {
    let (disk, len) = fat_volume(3000, 64);
    let mut drive = SimDrive::new(disk, 100.0, Duration::from_micros(100));
    drive.len = len;
    let drive = Arc::new(drive);
    let mut session = Session::open_source(drive.clone());
    session
        .scan(&ScanOptions::default(), &mut |_| {}, &CancelToken::new())
        .expect("scan");
    let volume = &session.volumes()[0];
    let roots: Vec<FileRef> = volume
        .children(None)
        .iter()
        .map(|&i| FileRef::Entry {
            volume: 0,
            id: volume.entries()[i].id,
        })
        .collect();
    drive.reset();
    let (report, secs, peak) = recover(&session, &roots);
    println!(
        "recovery of {} scattered files ({:.0} MB): {secs:.2} s, the head moved {:.2} GB in {} requests, peak {peak:.0} MB",
        report.files.len(),
        drive.bytes.load(Relaxed) as f64 / 1e6,
        drive.head.lock().unwrap().1 as f64 / 1e9,
        drive.requests.load(Relaxed)
    );
}

fn bench_copy() {
    let mut data = vec![0u8; 2_000_000_000];
    Rng(3).fill(&mut data);
    let mb = data.len() as f64 / 1e6;
    for speed in [f64::INFINITY, 400.0] {
        let drive = SimDrive::new(std::mem::take(&mut data), speed, Duration::ZERO);
        let dir = output_dir();
        let image = dir.path().join("copy.img");
        let opts = ImagingOptions {
            map_save_interval_secs: 1,
            ..Default::default()
        };
        let (report, secs, peak) = measure(|| {
            salvage_device::create_image(&drive, &image, &opts, &mut |_| {}, &CancelToken::new())
                .expect("copy")
        });
        assert!(report.complete);
        let name = if speed.is_finite() {
            format!("{speed:.0} MB/s")
        } else {
            "instant".into()
        };
        println!(
            "safety copy of {mb:.0} MB, {name} drive: {secs:.2} s ({:.0} MB/s), peak {peak:.0} MB",
            mb / secs
        );
        data = drive.data;
    }
}

fn bench_volume() {
    const FILES: u32 = 300_000;
    let (disk, len) = fat_volume(FILES, 1);
    let mut drive = SimDrive::new(disk, f64::INFINITY, Duration::ZERO);
    drive.len = len;
    let mut session = Session::open_source(Arc::new(drive));
    let before = USED.load(Relaxed);
    let (_, secs, peak) = measure(|| {
        session
            .scan(&ScanOptions::default(), &mut |_| {}, &CancelToken::new())
            .expect("scan")
    });
    let volume = &session.volumes()[0];
    let overwritten = volume
        .entries()
        .iter()
        .filter(|e| volume.overwritten_bytes(e.id) > 0)
        .count();
    println!(
        "opening a volume of {} entries ({overwritten} overwritten): {secs:.2} s, peak {peak:.0} MB, keeps {:.0} MB",
        volume.entries().len(),
        USED.load(Relaxed).saturating_sub(before) as f64 / 1e6
    );
}
