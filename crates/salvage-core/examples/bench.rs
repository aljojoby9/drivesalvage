//! Speed measurements on a synthetic drive full of photos, videos and documents.
//!
//! `cargo run --release -p salvage-core --example bench`
//!
//! "USB time" models a pen drive at 100 MB/s with 0.3 ms per request, because on real
//! hardware the number of bytes read, not the CPU, decides how long a scan takes.

use salvage_core::{CancelToken, CarveOptions, FileRef, ScanOptions, Session};
use salvage_io::{BlockSource, MemorySource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

struct Metered {
    inner: MemorySource,
    bytes: AtomicU64,
    requests: AtomicU64,
}

impl BlockSource for Metered {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read_at(offset, buf)?;
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        self.requests.fetch_add(1, Ordering::Relaxed);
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
    bench_recovery();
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
    let src = Metered {
        inner: MemorySource::new(disk, "bench"),
        bytes: AtomicU64::new(0),
        requests: AtomicU64::new(0),
    };
    let mb = src.len() as f64 / 1e6;
    let started = Instant::now();
    let found = scan(&src);
    let cpu = started.elapsed().as_secs_f64();
    let (bytes, requests) = (
        src.bytes.load(Ordering::Relaxed) as f64,
        src.requests.load(Ordering::Relaxed) as f64,
    );
    println!("deep scan of {mb:.0} MB: found {found} of {files} files");
    println!(
        "  read {:.0} MB ({:.2}x the drive) in {requests} requests",
        bytes / 1e6,
        bytes / 1e6 / mb
    );
    println!(
        "  CPU {cpu:.2} s, USB time {:.1} s",
        bytes / 100e6 + requests * 0.0003
    );
}

/// Thousands of small photos, where per-file overhead matters more than throughput.
fn bench_recovery() {
    const FILES: usize = 2000;
    let mut rng = Rng(99);
    let mut disk = Vec::new();
    for _ in 0..FILES {
        disk.extend(jpeg(&mut rng, 100_000));
        disk.resize(disk.len().next_multiple_of(4096), 0);
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let image = dir.path().join("photos.img");
    std::fs::write(&image, &disk).expect("write image");
    let mut session = Session::open_image(&image, None).expect("open");
    let cancel = CancelToken::new();
    let opts = ScanOptions {
        carve: true,
        ..Default::default()
    };
    session.scan(&opts, &mut |_| {}, &cancel).expect("scan");
    let all: Vec<FileRef> = (0..session.carved().len())
        .map(|index| FileRef::Carved { index })
        .collect();
    let started = Instant::now();
    let report = session
        .recover(&all, dir.path(), &Default::default(), &mut |_| {}, &cancel)
        .expect("recover");
    println!(
        "recovery of {FILES} small photos: {} intact in {:.1} s",
        report.intact,
        started.elapsed().as_secs_f64()
    );
}

fn scan(src: &Metered) -> usize {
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
