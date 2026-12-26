use crate::read_ahead::{Block, ReadAhead, BLOCK};
use salvage_io::CancelToken;
use std::io;

const CAP: usize = 128 << 10;

/// Buffered random-access reader used by format validators.
///
/// Every accessor returns `None` instead of failing loudly: a validator that cannot
/// read what it needs (end of source, I/O error, cancellation) simply rejects the
/// candidate. The first I/O error is kept so the caller can surface it.
pub(super) struct Reader<'a> {
    src: &'a ReadAhead<'a>,
    cancel: &'a CancelToken,
    /// Where `buf` starts in the source.
    start: u64,
    buf: Block,
    pub(super) error: Option<io::Error>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(src: &'a ReadAhead<'a>, cancel: &'a CancelToken) -> Self {
        Self {
            src,
            cancel,
            start: 0,
            buf: Block::default(),
            error: None,
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Makes `[off, off+n)` resident. `n` may not exceed the buffer capacity.
    fn ensure(&mut self, off: u64, n: usize) -> bool {
        let Some(end) = off
            .checked_add(n as u64)
            .filter(|&e| e <= self.src.len() && n <= CAP)
        else {
            return false;
        };
        if off >= self.start && end <= self.start + self.buf.len() as u64 {
            return true;
        }
        if self.cancel.is_cancelled() {
            return false;
        }
        match self.load(off, end) {
            Ok((start, buf)) => {
                (self.start, self.buf) = (start, buf);
                true
            }
            Err(e) => {
                self.buf = Block::default();
                self.error.get_or_insert(e);
                false
            }
        }
    }

    /// The block holding `[off, end)`, or a copy of just those bytes if they span two.
    fn load(&self, off: u64, end: u64) -> io::Result<(u64, Block)> {
        let id = off / BLOCK;
        let block = self.src.block(id)?;
        if end <= (id + 1) * BLOCK {
            return Ok((id * BLOCK, block));
        }
        let mut joined = block[(off % BLOCK) as usize..].to_vec();
        let next = self.src.block(id + 1)?;
        joined.extend_from_slice(&next[..(end - (id + 1) * BLOCK) as usize]);
        Ok((off, Block::new(joined)))
    }

    pub(super) fn bytes(&mut self, off: u64, n: usize) -> Option<&[u8]> {
        if !self.ensure(off, n) {
            return None;
        }
        let i = (off - self.start) as usize;
        Some(&self.buf[i..i + n])
    }

    /// Everything currently buffered from `off` onwards (at least one byte).
    pub(super) fn tail(&mut self, off: u64) -> Option<&[u8]> {
        if !self.ensure(off, 1) {
            return None;
        }
        let i = (off - self.start) as usize;
        Some(&self.buf[i..])
    }

    pub(super) fn u8(&mut self, off: u64) -> Option<u8> {
        self.bytes(off, 1).map(|b| b[0])
    }

    pub(super) fn u16le(&mut self, off: u64) -> Option<u16> {
        self.bytes(off, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub(super) fn u16be(&mut self, off: u64) -> Option<u16> {
        self.bytes(off, 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    pub(super) fn u32le(&mut self, off: u64) -> Option<u32> {
        self.bytes(off, 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(super) fn u32be(&mut self, off: u64) -> Option<u32> {
        self.bytes(off, 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(super) fn u64le(&mut self, off: u64) -> Option<u64> {
        self.bytes(off, 8).map(|b| {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            u64::from_le_bytes(a)
        })
    }

    pub(super) fn u64be(&mut self, off: u64) -> Option<u64> {
        self.bytes(off, 8).map(|b| {
            let mut a = [0u8; 8];
            a.copy_from_slice(b);
            u64::from_be_bytes(a)
        })
    }

    /// First occurrence of `needle` that starts in `[from, to)` and ends at or before `to`.
    pub(super) fn find(&mut self, from: u64, to: u64, needle: &[u8]) -> Option<u64> {
        let n = needle.len();
        let mut off = from;
        while off.checked_add(n as u64)? <= to {
            if !self.ensure(off, n) {
                return None;
            }
            let i = (off - self.start) as usize;
            let avail = (self.buf.len() - i).min((to - off).min(usize::MAX as u64) as usize);
            let hay = &self.buf[i..i + avail];
            if let Some(p) = memchr::memmem::find(hay, needle) {
                return Some(off + p as u64);
            }
            off += (hay.len() - n + 1) as u64;
        }
        None
    }
}
