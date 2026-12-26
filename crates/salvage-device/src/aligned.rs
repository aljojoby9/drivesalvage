//! Turns a sector-aligned-only raw device into a [`BlockSource`] that accepts any
//! offset and length, using an aligned bounce buffer.

use salvage_io::BlockSource;
use std::io;
use std::sync::Mutex;

/// Raw devices reject reads whose offset, length or buffer address are not sector
/// aligned. Implementors only ever see aligned requests.
pub(crate) trait RawRead: Send + Sync {
    /// `offset` and `buf.len()` are multiples of the sector size and `buf` is
    /// `BUFFER_ALIGN`-aligned. May return fewer bytes than requested.
    fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

/// Page size is the strictest buffer alignment any supported OS asks of raw I/O.
const BUFFER_ALIGN: usize = 4096;
/// Largest single raw read; keeps the bounce buffer small and avoids driver transfer limits.
const MAX_RAW_READ: usize = 1 << 20;

pub(crate) struct AlignedReader<D: RawRead> {
    dev: D,
    len: u64,
    sector: u64,
    label: String,
    /// The last bounce buffer; getting megabytes of fresh memory for every read is slow.
    spare: Mutex<Vec<u8>>,
}

impl<D: RawRead> AlignedReader<D> {
    pub fn new(dev: D, len: u64, sector_size: u32, label: String) -> Self {
        Self {
            dev,
            len,
            sector: u64::from(sector_size.max(1)),
            label,
            spare: Mutex::default(),
        }
    }
}

impl<D: RawRead> BlockSource for AlignedReader<D> {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        self.sector as u32
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.len - offset) as usize;
        // Filesystem parsers issue many small reads, so size the bounce buffer to this
        // request instead of always using the maximum span.
        let first_span = (offset % self.sector + want as u64).div_ceil(self.sector) * self.sector;
        let max_span = ((MAX_RAW_READ as u64 / self.sector).max(1) * self.sector).min(first_span);
        let mut spare = self.spare.lock().unwrap_or_else(|e| e.into_inner());
        let mut backing = std::mem::take(&mut *spare);
        drop(spare);
        if backing.len() < max_span as usize + BUFFER_ALIGN {
            backing = vec![0u8; max_span as usize + BUFFER_ALIGN];
        }
        let skew = backing.as_ptr().align_offset(BUFFER_ALIGN);
        if skew > BUFFER_ALIGN {
            return Err(io::Error::other("cannot align bounce buffer"));
        }
        let bounce = &mut backing[skew..skew + max_span as usize];

        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let aligned_start = pos - pos % self.sector;
            let lead = (pos - aligned_start) as usize;
            let needed = lead as u64 + (want - done) as u64;
            let span = needed
                .div_ceil(self.sector)
                .saturating_mul(self.sector)
                .min(max_span);
            let result = self
                .dev
                .read_aligned(aligned_start, &mut bounce[..span as usize]);
            let got = match result {
                Ok(n) => n,
                // Report bytes already copied rather than discarding them.
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            };
            if got <= lead {
                break;
            }
            let usable = (got - lead).min(want - done);
            buf[done..done + usable].copy_from_slice(&bounce[lead..lead + usable]);
            done += usable;
        }
        *self.spare.lock().unwrap_or_else(|e| e.into_inner()) = backing;
        Ok(done)
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Strict {
        data: Vec<u8>,
        sector: usize,
        calls: AtomicUsize,
        fail_from: Option<u64>,
    }

    impl RawRead for Strict {
        fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(offset % self.sector as u64, 0, "unaligned offset");
            assert_eq!(buf.len() % self.sector, 0, "unaligned length");
            assert_eq!(buf.as_ptr() as usize % BUFFER_ALIGN, 0, "unaligned buffer");
            if self
                .fail_from
                .is_some_and(|f| offset + buf.len() as u64 > f)
            {
                return Err(io::Error::other("injected"));
            }
            let start = (offset as usize).min(self.data.len());
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    fn reader(
        len: usize,
        sector: usize,
        fail_from: Option<u64>,
    ) -> (AlignedReader<Strict>, Vec<u8>) {
        let data: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
        let dev = Strict {
            data: data.clone(),
            sector,
            calls: AtomicUsize::new(0),
            fail_from,
        };
        (
            AlignedReader::new(dev, len as u64, sector as u32, "test".into()),
            data,
        )
    }

    #[test]
    fn unaligned_reads_match_data() {
        let (r, data) = reader(5 * 1024 * 1024 + 4096, 4096, None);
        for (off, len) in [
            (0, 1),
            (1, 4095),
            (4095, 2),
            (100, 3 << 20),
            (5 << 20, 1 << 20),
            (7, 0),
        ] {
            let mut buf = vec![0u8; len];
            let want = len.min(data.len().saturating_sub(off));
            assert_eq!(
                r.read_at(off as u64, &mut buf).unwrap(),
                want,
                "off {off} len {len}"
            );
            assert_eq!(&buf[..want], &data[off..off + want]);
        }
    }

    #[test]
    fn eof_and_partial_errors() {
        let (r, data) = reader(10_000, 512, None);
        let mut buf = [0u8; 10];
        assert_eq!(r.read_at(10_000, &mut buf).unwrap(), 0);
        assert_eq!(r.read_at(9_995, &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], &data[9_995..]);

        let (r, data) = reader(4 << 20, 512, Some(2 << 20));
        let mut buf = vec![0u8; 3 << 20];
        let got = r.read_at(0, &mut buf).unwrap();
        assert!(got > 0 && got < buf.len());
        assert_eq!(&buf[..got], &data[..got]);
        assert!(r.read_at(3 << 20, &mut buf).is_err());
    }
}
