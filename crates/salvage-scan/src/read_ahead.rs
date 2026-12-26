//! Reads the source in blocks, a little ahead of whoever uses them, and keeps recent ones.
//!
//! Without reading ahead, the drive idles while a block is examined and the examination idles
//! while the drive reads. Blocks are kept because the scan and the format validators look at
//! the same bytes: the scan spots a photo's header, then the validator reads the photo to find
//! its end, then the scan continues behind it. A drive full of photos would be read twice.

use salvage_io::{BlockSource, ByteRange};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

pub(crate) const BLOCK: u64 = 1 << 20;
/// Blocks loaded before they are asked for.
const AHEAD: u64 = 8;
/// Blocks kept, including those loaded ahead. The rest lets the scan look again through a
/// file whose length turned out to be uncertain without reading it again.
const KEEP: usize = 24;
const SPARE: usize = 2;

pub(crate) type Block = Arc<Vec<u8>>;

enum Slot {
    Loading,
    Ready(Block),
    Failed(io::Error),
}

#[derive(Default)]
struct State {
    slots: HashMap<u64, Slot>,
    /// Ready blocks, oldest first. The scan moves forward, so the oldest is the least useful.
    order: VecDeque<u64>,
    /// Memory of dropped blocks; getting it fresh for every block is slow.
    spare: Vec<Vec<u8>>,
    /// The background thread loads `[next, until)`.
    next: u64,
    until: u64,
    /// Someone is waiting for a block nobody expected, which goes first.
    urgent: bool,
    stop: bool,
}

pub(crate) struct ReadAhead<'a> {
    inner: &'a dyn BlockSource,
    len: u64,
    /// Areas the scan will pass over; blocks entirely inside are not loaded ahead.
    skip: &'a [ByteRange],
    state: Mutex<State>,
    changed: Condvar,
    /// Held during a read: a struggling drive must not get two requests at once.
    drive: Mutex<()>,
}

/// Ends the background thread, also when the scan panics.
struct Stop<'a, 'b>(&'a ReadAhead<'b>);

impl Drop for Stop<'_, '_> {
    fn drop(&mut self) {
        self.0.lock().stop = true;
        self.0.changed.notify_all();
    }
}

/// Runs `f` with a source that is read ahead on another thread.
pub(crate) fn with_read_ahead<T>(
    inner: &dyn BlockSource,
    skip: &[ByteRange],
    f: impl FnOnce(&ReadAhead<'_>) -> T,
) -> T {
    let source = ReadAhead {
        inner,
        len: inner.len(),
        skip,
        state: Mutex::default(),
        changed: Condvar::new(),
        drive: Mutex::new(()),
    };
    std::thread::scope(|scope| {
        let _stop = Stop(&source);
        scope.spawn(|| source.load_ahead());
        f(&source)
    })
}

impl ReadAhead<'_> {
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// The block with this number, for the scan itself, which moves steadily forward.
    pub(crate) fn scan_block(&self, id: u64) -> io::Result<Block> {
        self.get(id, true)
    }

    /// Any block. Reading onwards from known blocks loads ahead; jumping elsewhere does not.
    pub(crate) fn block(&self, id: u64) -> io::Result<Block> {
        self.get(id, false)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'s>(&self, state: MutexGuard<'s, State>) -> MutexGuard<'s, State> {
        self.changed.wait(state).unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, id: u64, scanning: bool) -> io::Result<Block> {
        let mut state = self.lock();
        let ahead = (0..AHEAD).fold(id + 1, |next, _| self.wanted(next) + 1);
        let ahead = ahead.min(self.len.div_ceil(BLOCK));
        if scanning && (id > state.until || !state.slots.contains_key(&id)) {
            state.next = id + 1;
            state.until = ahead;
        } else if id <= state.until {
            state.until = state.until.max(ahead);
        }
        self.changed.notify_all();
        loop {
            match state.slots.get(&id) {
                Some(Slot::Ready(block)) => return Ok(block.clone()),
                Some(Slot::Loading) => state = self.wait(state),
                Some(Slot::Failed(_)) => {
                    if let Some(Slot::Failed(e)) = state.slots.remove(&id) {
                        return Err(e);
                    }
                }
                None => {
                    state.urgent = true;
                    state = self.load(state, id);
                    state.urgent = false;
                    self.changed.notify_all();
                }
            }
        }
    }

    /// The first block from `id` on that is not skipped entirely.
    fn wanted(&self, id: u64) -> u64 {
        let start = id * BLOCK;
        let i = self.skip.partition_point(|r| r.end() <= start);
        match self.skip.get(i) {
            Some(r) if r.start <= start => id.max(r.end() / BLOCK),
            _ => id,
        }
    }

    fn load_ahead(&self) {
        let mut state = self.lock();
        while !state.stop {
            if state.urgent || state.next >= state.until {
                state = self.wait(state);
                continue;
            }
            let id = self.wanted(state.next);
            state.next = id + 1;
            if id < state.until && !state.slots.contains_key(&id) {
                state = self.load(state, id);
                self.changed.notify_all();
            }
        }
    }

    /// Reads a block without holding up users of other blocks.
    fn load<'s>(&'s self, mut state: MutexGuard<'s, State>, id: u64) -> MutexGuard<'s, State> {
        state.slots.insert(id, Slot::Loading);
        let mut data = state.spare.pop().unwrap_or_default();
        drop(state);

        let start = id * BLOCK;
        data.resize(self.len.saturating_sub(start).min(BLOCK) as usize, 0);
        // Whoever waits for this block would wait forever if a panic left it unfinished.
        let read = catch_unwind(AssertUnwindSafe(|| {
            let _drive = self.drive.lock().unwrap_or_else(|e| e.into_inner());
            self.inner.read_exact_at(start, &mut data)
        }))
        .unwrap_or_else(|_| Err(io::Error::other("reading the source failed unexpectedly")));

        let mut state = self.lock();
        if let Err(e) = read {
            state.slots.insert(id, Slot::Failed(e));
            return state;
        }
        state.slots.insert(id, Slot::Ready(Arc::new(data)));
        state.order.push_back(id);
        while state.order.len() > KEEP {
            let Some(old) = state.order.pop_front() else {
                break;
            };
            if let Some(Slot::Ready(block)) = state.slots.remove(&old) {
                if let Some(data) = Arc::into_inner(block).filter(|_| state.spare.len() < SPARE) {
                    state.spare.push(data);
                }
            }
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salvage_io::MemorySource;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

    /// Counts requests, checks that they come one at a time, and fails from `fails_at` on.
    struct Drive {
        data: MemorySource,
        active: AtomicU32,
        bytes: AtomicU64,
        fails_at: u64,
    }

    impl Drive {
        fn new(blocks: u64) -> Self {
            let data = (0..blocks * BLOCK + 777).map(|i| (i % 253) as u8).collect();
            Self {
                data: MemorySource::new(data, "drive"),
                active: AtomicU32::new(0),
                bytes: AtomicU64::new(0),
                fails_at: u64::MAX,
            }
        }
    }

    impl BlockSource for Drive {
        fn len(&self) -> u64 {
            self.data.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            assert_eq!(self.active.fetch_add(1, SeqCst), 0, "two requests at once");
            let result = if offset >= self.fails_at {
                Err(io::ErrorKind::NotConnected.into())
            } else {
                self.bytes.fetch_add(buf.len() as u64, SeqCst);
                self.data.read_at(offset, buf)
            };
            self.active.fetch_sub(1, SeqCst);
            result
        }
        fn describe(&self) -> String {
            self.data.describe()
        }
    }

    fn check(drive: &Drive, id: u64, block: &Block) {
        let start = id * BLOCK;
        assert_eq!(block.len() as u64, (drive.len() - start).min(BLOCK));
        assert!(block
            .iter()
            .enumerate()
            .all(|(i, &b)| b == ((start + i as u64) % 253) as u8));
    }

    #[test]
    fn a_scan_reads_everything_once_and_in_order() {
        let drive = Drive::new(60);
        with_read_ahead(&drive, &[], |s| {
            for id in 0..=60 {
                check(&drive, id, &s.scan_block(id).unwrap());
                // A validator looking a few blocks further on, and one looking back.
                let onwards = (id + 5).min(60);
                check(&drive, onwards, &s.block(onwards).unwrap());
                let back = id.saturating_sub(6);
                check(&drive, back, &s.block(back).unwrap());
            }
        });
        assert_eq!(drive.bytes.load(SeqCst), drive.len());
    }

    #[test]
    fn a_far_jump_does_not_lead_the_reading_astray() {
        let drive = Drive::new(100);
        with_read_ahead(&drive, &[], |s| {
            check(&drive, 0, &s.scan_block(0).unwrap());
            check(&drive, 90, &s.block(90).unwrap());
            for id in 1..20 {
                check(&drive, id, &s.scan_block(id).unwrap());
            }
        });
        assert!(drive.bytes.load(SeqCst) <= (20 + AHEAD + 1) * BLOCK);
    }

    #[test]
    fn skipped_areas_are_not_read() {
        let drive = Drive::new(100);
        // From the middle of block 10 to the middle of block 80.
        let skip = [ByteRange {
            start: 10 * BLOCK + 500,
            len: 70 * BLOCK,
        }];
        with_read_ahead(&drive, &skip, |s| {
            for id in (0..=10).chain(80..=100) {
                check(&drive, id, &s.scan_block(id).unwrap());
            }
        });
        assert_eq!(drive.bytes.load(SeqCst), drive.len() - 69 * BLOCK);
    }

    #[test]
    fn an_error_is_reported_only_when_its_block_is_reached() {
        let mut drive = Drive::new(20);
        drive.fails_at = 6 * BLOCK;
        with_read_ahead(&drive, &[], |s| {
            for id in 0..6 {
                check(&drive, id, &s.scan_block(id).unwrap());
            }
            let e = s.scan_block(6).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        });
    }

    #[test]
    fn a_panicking_source_ends_the_scan_instead_of_hanging() {
        struct Broken;
        impl BlockSource for Broken {
            fn len(&self) -> u64 {
                10 * BLOCK
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
                assert!(offset < 3 * BLOCK, "bug");
                Ok(buf.len())
            }
            fn describe(&self) -> String {
                "broken".into()
            }
        }
        with_read_ahead(&Broken, &[], |s| {
            assert!((0..3).all(|id| s.scan_block(id).is_ok()));
            assert!(s.scan_block(3).is_err());
        });
    }
}
