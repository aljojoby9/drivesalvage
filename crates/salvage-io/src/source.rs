use crate::badmap::{BadSectorMap, ByteRange};
use crate::SharedSource;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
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

/// Wraps a source so that unreadable sectors never abort a scan or a recovery.
///
/// On a read error the range is retried sector by sector; sectors that still fail are
/// returned as zeros and recorded in the shared [`BadSectorMap`]. Sectors already
/// known to be bad are not re-read, which limits stress on failing hardware.
pub struct TolerantSource {
    inner: SharedSource,
    bad: Arc<BadSectorMap>,
    sector: u64,
}

impl TolerantSource {
    pub fn new(inner: SharedSource, bad: Arc<BadSectorMap>) -> Self {
        let sector = u64::from(inner.sector_size().max(512));
        Self { inner, bad, sector }
    }

    pub fn bad_map(&self) -> &Arc<BadSectorMap> {
        &self.bad
    }

    fn read_sectorwise(&self, offset: u64, buf: &mut [u8]) {
        let end = offset + buf.len() as u64;
        let mut pos = offset;
        while pos < end {
            let sector_end = ((pos / self.sector) + 1) * self.sector;
            let chunk_end = sector_end.min(end);
            let dst = &mut buf[(pos - offset) as usize..(chunk_end - offset) as usize];
            let sector_start = pos - pos % self.sector;
            if self.bad.overlaps(sector_start, self.sector) {
                dst.fill(0);
            } else if self.inner.read_exact_at(pos, dst).is_err() {
                log::warn!(
                    "unreadable sector at byte {sector_start} on {}",
                    self.inner.describe()
                );
                self.bad.insert(ByteRange {
                    start: sector_start,
                    len: self.sector,
                });
                dst.fill(0);
            }
            pos = chunk_end;
        }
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
        let buf = &mut buf[..n];
        if !self.bad.overlaps(offset, n as u64) && self.inner.read_exact_at(offset, buf).is_ok() {
            return Ok(n);
        }
        self.read_sectorwise(offset, buf);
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
