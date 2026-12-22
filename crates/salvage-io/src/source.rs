use crate::badmap::{BadSectorMap, ByteRange};
use crate::SharedSource;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A read-only, random-access byte source: a raw device, a disk image, or a view of one.
///
/// Contract for implementors:
/// - `read_at` MUST accept any offset and length (implementations hide sector alignment).
/// - `read_at` returns `Ok(0)` only when `offset >= len()`.
/// - There is deliberately no write method. Sources are never modified.
pub trait BlockSource: Send + Sync {
    fn len(&self) -> u64;

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Human-readable identity for logs and reports, e.g. `\\.\PhysicalDrive2` or an image path.
    fn describe(&self) -> String;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(offset, buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("read past end of {} at offset {offset}", self.describe()),
                    ))
                }
                Ok(n) => {
                    offset += n as u64;
                    buf = &mut buf[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

fn clamp_len(offset: u64, want: usize, total: u64) -> usize {
    if offset >= total {
        0
    } else {
        want.min((total - offset).min(usize::MAX as u64) as usize)
    }
}

/// A disk image file opened read-only.
pub struct FileSource {
    file: File,
    len: u64,
    label: String,
}

impl FileSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::options().read(true).open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            len,
            label: path.display().to_string(),
        })
    }
}

impl BlockSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = clamp_len(offset, buf.len(), self.len);
        if n == 0 {
            return Ok(0);
        }
        positional_read(&self.file, offset, &mut buf[..n])
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

#[cfg(unix)]
fn positional_read(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn positional_read(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

/// In-memory source, used by tests and for small patched structures.
pub struct MemorySource {
    data: Vec<u8>,
    label: String,
}

impl MemorySource {
    pub fn new(data: Vec<u8>, label: impl Into<String>) -> Self {
        Self {
            data,
            label: label.into(),
        }
    }
}

impl BlockSource for MemorySource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = clamp_len(offset, buf.len(), self.len());
        let start = offset as usize;
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

/// A window `[start, start+len)` of another source, e.g. one partition of a disk.
pub struct SubSource {
    inner: SharedSource,
    start: u64,
    len: u64,
}

impl SubSource {
    /// The window is clamped to the inner source so a damaged partition table that
    /// claims a partition past the end of the disk cannot produce out-of-range reads.
    pub fn new(inner: SharedSource, start: u64, len: u64) -> Self {
        let total = inner.len();
        let start = start.min(total);
        let len = len.min(total - start);
        Self { inner, start, len }
    }

    pub fn start(&self) -> u64 {
        self.start
    }
}

impl BlockSource for SubSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = clamp_len(offset, buf.len(), self.len);
        if n == 0 {
            return Ok(0);
        }
        self.inner.read_at(self.start + offset, &mut buf[..n])
    }

    fn describe(&self) -> String {
        format!("{} @ {}+{}", self.inner.describe(), self.start, self.len)
    }
}

/// Overlays replacement bytes on top of a source without touching it.
///
/// Used to substitute a damaged primary boot sector with its on-disk backup so that
/// standard parsers can mount the volume. The patch lives only in memory.
pub struct PatchedSource {
    inner: SharedSource,
    patches: Vec<(u64, Vec<u8>)>,
}

impl PatchedSource {
    pub fn new(inner: SharedSource) -> Self {
        Self {
            inner,
            patches: Vec::new(),
        }
    }

    pub fn with_patch(mut self, offset: u64, bytes: Vec<u8>) -> Self {
        self.patches.push((offset, bytes));
        self
    }
}

impl BlockSource for PatchedSource {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read_at(offset, buf)?;
        let read_end = offset + n as u64;
        for (p_off, bytes) in &self.patches {
            let p_end = p_off + bytes.len() as u64;
            let lo = offset.max(*p_off);
            let hi = read_end.min(p_end);
            if lo < hi {
                let dst = (lo - offset) as usize..(hi - offset) as usize;
                let src = (lo - p_off) as usize..(hi - p_off) as usize;
                buf[dst].copy_from_slice(&bytes[src]);
            }
        }
        Ok(n)
    }

    fn describe(&self) -> String {
        format!("{} (patched)", self.inner.describe())
    }
}

/// True for errors that mean the device itself is gone (unplugged, powered off), as
/// opposed to a sector that cannot be read.
///
/// The two must never be confused: treating a missing drive as "all sectors bad" would
/// let an unfinished rescue look finished.
pub fn is_device_lost(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::NotConnected {
        return true;
    }
    #[cfg(windows)]
    // INVALID_HANDLE, NOT_READY, DEV_NOT_EXIST, NO_SUCH_DEVICE, NO_MEDIA_IN_DRIVE,
    // DEVICE_NOT_CONNECTED, DEVICE_REMOVED
    const CODES: [i32; 7] = [6, 21, 55, 433, 1112, 1167, 1617];
    #[cfg(unix)]
    const CODES: [i32; 2] = [libc_codes::ENXIO, libc_codes::ENODEV];
    e.raw_os_error().is_some_and(|c| CODES.contains(&c))
}

/// Same values on Linux and macOS.
#[cfg(unix)]
mod libc_codes {
    pub const ENXIO: i32 = 6;
    pub const ENODEV: i32 = 19;
}

fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "the drive was disconnected or stopped responding",
    )
}

/// Wraps a source so that unreadable sectors never abort a scan or a recovery.
///
/// On a read error the range is narrowed down step by step; sectors that still fail are
/// returned as zeros and recorded in the shared [`BadSectorMap`]. Sectors already
/// known to be bad are not re-read, which limits stress on failing hardware.
///
/// Losing the whole device is different: it is reported as an error, and stays one.
pub struct TolerantSource {
    inner: SharedSource,
    bad: Arc<BadSectorMap>,
    sector: u64,
    lost: AtomicBool,
}

/// Size tried between a full request and single sectors, so that one bad sector costs
/// a few dozen extra reads instead of one per sector of a multi-megabyte request.
const RETRY_PIECE: u64 = 64 << 10;

impl TolerantSource {
    pub fn new(inner: SharedSource, bad: Arc<BadSectorMap>) -> Self {
        let sector = u64::from(inner.sector_size().max(512));
        Self {
            inner,
            bad,
            sector,
            lost: AtomicBool::new(false),
        }
    }

    pub fn bad_map(&self) -> &Arc<BadSectorMap> {
        &self.bad
    }

    /// True once the device has disappeared; every later read fails.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// `Ok(true)` when read, `Ok(false)` when the range holds an unreadable sector.
    fn try_read(&self, offset: u64, buf: &mut [u8]) -> io::Result<bool> {
        match self.inner.read_exact_at(offset, buf) {
            Ok(()) => Ok(true),
            Err(e) if is_device_lost(&e) => {
                log::error!("lost {}: {e}", self.inner.describe());
                self.lost.store(true, Ordering::Relaxed);
                Err(disconnected())
            }
            Err(_) => Ok(false),
        }
    }

    fn read_in_steps(&self, offset: u64, buf: &mut [u8], step: u64) -> io::Result<()> {
        let end = offset + buf.len() as u64;
        let mut pos = offset;
        while pos < end {
            let start = pos - pos % step;
            let piece_end = (start + step).min(end);
            let dst = &mut buf[(pos - offset) as usize..(piece_end - offset) as usize];
            let known_bad = self.bad.overlaps(start, step);
            if known_bad || !self.try_read(pos, dst)? {
                if step > self.sector {
                    self.read_in_steps(pos, dst, self.sector)?;
                } else {
                    if !known_bad {
                        log::warn!(
                            "unreadable sector at byte {start} on {}",
                            self.inner.describe()
                        );
                        self.bad.insert(ByteRange { start, len: step });
                    }
                    dst.fill(0);
                }
            }
            pos = piece_end;
        }
        Ok(())
    }
}

impl BlockSource for TolerantSource {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = clamp_len(offset, buf.len(), self.len());
        if n == 0 {
            return Ok(0);
        }
        if self.is_lost() {
            return Err(disconnected());
        }
        let buf = &mut buf[..n];
        if self.bad.overlaps(offset, n as u64) || !self.try_read(offset, buf)? {
            self.read_in_steps(offset, buf, RETRY_PIECE.max(self.sector))?;
        }
        Ok(n)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

/// `Read + Seek` adapter so third-party parsers (e.g. the `ntfs` crate) can consume a source.
pub struct SourceReader {
    inner: SharedSource,
    pos: u64,
}

impl SourceReader {
    pub fn new(inner: SharedSource) -> Self {
        Self { inner, pos: 0 }
    }
}

impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read_at(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SourceReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let len = self.inner.len() as i128;
        let target = match pos {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => len + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlakySource {
        data: Vec<u8>,
        bad_sector: u64,
    }

    impl BlockSource for FlakySource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let n = clamp_len(offset, buf.len(), self.len());
            let bad = self.bad_sector * 512..(self.bad_sector + 1) * 512;
            if offset < bad.end && offset + n as u64 > bad.start {
                return Err(io::Error::other("CRC error"));
            }
            buf[..n].copy_from_slice(&self.data[offset as usize..offset as usize + n]);
            Ok(n)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    #[test]
    fn tolerant_source_zero_fills_only_the_bad_sector() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8 + 1).collect();
        let flaky: SharedSource = Arc::new(FlakySource {
            data: data.clone(),
            bad_sector: 3,
        });
        let bad = Arc::new(BadSectorMap::new());
        let src = TolerantSource::new(flaky, bad.clone());

        let mut buf = vec![0u8; 4096];
        assert_eq!(src.read_at(0, &mut buf).unwrap(), 4096);
        assert_eq!(&buf[..1536], &data[..1536]);
        assert!(buf[1536..2048].iter().all(|&b| b == 0));
        assert_eq!(&buf[2048..], &data[2048..]);
        assert_eq!(
            bad.ranges(),
            vec![ByteRange {
                start: 1536,
                len: 512
            }]
        );
    }

    #[test]
    fn one_bad_sector_costs_few_reads() {
        struct Counting(FlakySource, std::sync::atomic::AtomicUsize);
        impl BlockSource for Counting {
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
                self.1.fetch_add(1, Ordering::Relaxed);
                self.0.read_at(offset, buf)
            }
            fn describe(&self) -> String {
                "counting".into()
            }
        }
        let flaky = Arc::new(Counting(
            FlakySource {
                data: vec![1; 4 << 20],
                bad_sector: 5000,
            },
            Default::default(),
        ));
        let bad = Arc::new(BadSectorMap::new());
        let src = TolerantSource::new(flaky.clone(), bad.clone());
        let mut buf = vec![0u8; 4 << 20];
        src.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(bad.total_bad_bytes(), 512);
        assert_eq!(buf.iter().filter(|&&b| b == 0).count(), 512);
        let reads = flaky.1.load(Ordering::Relaxed);
        assert!(reads < 300, "{reads} reads for one bad sector in 4 MiB");
    }

    #[test]
    fn unplugged_device_is_an_error_not_bad_sectors() {
        struct Unplugged;
        impl BlockSource for Unplugged {
            fn len(&self) -> u64 {
                1 << 40
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(if cfg!(windows) {
                    1167
                } else {
                    libc_enxio()
                }))
            }
            fn describe(&self) -> String {
                "unplugged".into()
            }
        }
        fn libc_enxio() -> i32 {
            6
        }
        let bad = Arc::new(BadSectorMap::new());
        let src = TolerantSource::new(Arc::new(Unplugged), bad.clone());
        let mut buf = vec![0u8; 1 << 20];
        let err = src.read_at(0, &mut buf).unwrap_err();
        assert!(is_device_lost(&err));
        assert!(src.is_lost());
        assert!(
            bad.is_empty(),
            "a missing drive must not be recorded as bad"
        );
    }

    #[test]
    fn patched_source_overlays_partial_reads() {
        let mem: SharedSource = Arc::new(MemorySource::new(vec![1u8; 1024], "mem"));
        let p = PatchedSource::new(mem).with_patch(500, vec![9u8; 24]);
        let mut buf = vec![0u8; 20];
        p.read_at(510, &mut buf).unwrap();
        assert_eq!(&buf[..14], &[9u8; 14]);
        assert_eq!(&buf[14..], &[1u8; 6]);
    }

    #[test]
    fn sub_source_clamps_to_parent() {
        let mem: SharedSource = Arc::new(MemorySource::new(vec![7u8; 1000], "mem"));
        let sub = SubSource::new(mem, 900, 5000);
        assert_eq!(sub.len(), 100);
        let mut buf = vec![0u8; 200];
        assert_eq!(sub.read_at(50, &mut buf).unwrap(), 50);
    }
}
