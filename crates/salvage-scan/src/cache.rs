//! A small read cache shared by the surface scan and the format validators.
//!
//! Both look at the same bytes: the scan spots a photo's header, then the validator reads
//! the photo to find its end, then the scan continues behind it. Without a cache a drive
//! full of photos is read twice, which on a pen drive doubles the scan time.

use salvage_io::BlockSource;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Mutex, MutexGuard};

const BLOCK: u64 = 128 << 10;
const MAX_BLOCKS: usize = 512;

#[derive(Default)]
struct Blocks {
    data: HashMap<u64, Box<[u8]>>,
    /// Oldest first. The scan moves forward, so the oldest block is the least useful.
    order: VecDeque<u64>,
}

pub(crate) struct CachedSource<'a> {
    inner: &'a dyn BlockSource,
    blocks: Mutex<Blocks>,
}

impl<'a> CachedSource<'a> {
    pub(crate) fn new(inner: &'a dyn BlockSource) -> Self {
        Self {
            inner,
            blocks: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Blocks> {
        self.blocks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads blocks `[first, last]` in one request and stores them.
    fn load(&self, blocks: &mut Blocks, first: u64, last: u64) -> io::Result<()> {
        let start = first * BLOCK;
        let len = ((last + 1) * BLOCK).min(self.inner.len()) - start;
        let mut buf = vec![0u8; len as usize];
        self.inner.read_exact_at(start, &mut buf)?;
        for (i, data) in buf.chunks(BLOCK as usize).enumerate() {
            let id = first + i as u64;
            if blocks.data.insert(id, data.into()).is_none() {
                blocks.order.push_back(id);
            }
        }
        Ok(())
    }
}

impl BlockSource for CachedSource<'_> {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.len().saturating_sub(offset));
        if n == 0 {
            return Ok(0);
        }
        let (first, last) = (offset / BLOCK, (offset + n - 1) / BLOCK);
        let mut blocks = self.lock();
        let mut id = first;
        while id <= last {
            if blocks.data.contains_key(&id) {
                id += 1;
                continue;
            }
            let from = id;
            while id < last && !blocks.data.contains_key(&(id + 1)) {
                id += 1;
            }
            self.load(&mut blocks, from, id)?;
            id += 1;
        }
        for id in first..=last {
            let Some(data) = blocks.data.get(&id) else {
                return Err(io::Error::other("cache block missing after load"));
            };
            let start = id * BLOCK;
            let lo = offset.max(start);
            let hi = (offset + n).min(start + data.len() as u64);
            buf[(lo - offset) as usize..(hi - offset) as usize]
                .copy_from_slice(&data[(lo - start) as usize..(hi - start) as usize]);
        }
        while blocks.order.len() > MAX_BLOCKS {
            if let Some(old) = blocks.order.pop_front() {
                blocks.data.remove(&old);
            }
        }
        Ok(n as usize)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salvage_io::MemorySource;

    #[test]
    fn returns_the_same_bytes_as_the_source() {
        let data: Vec<u8> = (0..(BLOCK as usize * 5 + 777))
            .map(|i| (i % 253) as u8)
            .collect();
        let src = MemorySource::new(data.clone(), "mem");
        let cached = CachedSource::new(&src);
        for (off, len) in [
            (0, 10),
            (130_000, 300_000),
            (1, 700_000),
            (BLOCK as usize * 5, 9999),
        ] {
            let mut buf = vec![0u8; len];
            let n = cached.read_at(off as u64, &mut buf).unwrap();
            assert_eq!(n, len.min(data.len() - off));
            assert_eq!(buf[..n], data[off..off + n]);
        }
        assert_eq!(cached.read_at(data.len() as u64, &mut [0; 4]).unwrap(), 0);
    }
}
