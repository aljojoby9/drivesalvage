use serde::{Deserialize, Serialize};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: u64,
    pub len: u64,
}

impl ByteRange {
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.len)
    }
}

/// Thread-safe set of unreadable byte ranges, kept sorted and coalesced.
///
/// Filled either by the imaging engine (ranges it could not read from the device,
/// which are zero-filled in the image) or by [`crate::TolerantSource`] during
/// direct reads. Recovery uses it to label files that touch damaged areas.
#[derive(Debug, Default)]
pub struct BadSectorMap {
    ranges: Mutex<Vec<ByteRange>>,
}

impl BadSectorMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_ranges(ranges: impl IntoIterator<Item = ByteRange>) -> Self {
        let mut sorted: Vec<ByteRange> = ranges.into_iter().filter(|r| r.len > 0).collect();
        sorted.sort_unstable_by_key(|r| r.start);
        let mut merged: Vec<ByteRange> = Vec::new();
        for r in sorted {
            match merged.last_mut() {
                Some(last) if r.start <= last.end() => {
                    last.len = last.end().max(r.end()) - last.start;
                }
                _ => merged.push(ByteRange {
                    start: r.start,
                    len: r.end() - r.start,
                }),
            }
        }
        merged.shrink_to_fit();
        Self {
            ranges: Mutex::new(merged),
        }
    }

    pub fn insert(&self, range: ByteRange) {
        if range.len == 0 {
            return;
        }
        let mut ranges = self.lock();
        // Everything touching the new range is replaced by one merged range.
        let lo = ranges.partition_point(|r| r.end() < range.start);
        let hi = ranges.partition_point(|r| r.start <= range.end());
        let start = ranges[lo..hi]
            .first()
            .map_or(range.start, |r| r.start.min(range.start));
        let end = ranges[lo..hi]
            .last()
            .map_or(range.end(), |r| r.end().max(range.end()));
        ranges.splice(
            lo..hi,
            [ByteRange {
                start,
                len: end - start,
            }],
        );
    }

    pub fn overlaps(&self, start: u64, len: u64) -> bool {
        self.bad_bytes_in(start, len) > 0
    }

    /// Number of bad bytes inside `[start, start+len)`.
    pub fn bad_bytes_in(&self, start: u64, len: u64) -> u64 {
        let end = start.saturating_add(len);
        let ranges = self.lock();
        let first = ranges.partition_point(|r| r.end() <= start);
        ranges[first..]
            .iter()
            .take_while(|r| r.start < end)
            .map(|r| r.end().min(end) - r.start.max(start))
            .sum()
    }

    /// Returns a copy restricted to `[start, start+len)` and rebased so `start` becomes 0.
    /// Used to hand a volume-relative map to a filesystem reader.
    pub fn slice(&self, start: u64, len: u64) -> BadSectorMap {
        let end = start.saturating_add(len);
        let ranges = self.lock();
        BadSectorMap::from_ranges(
            ranges
                .iter()
                .filter(|r| r.start < end && r.end() > start)
                .map(|r| {
                    let s = r.start.max(start);
                    ByteRange {
                        start: s - start,
                        len: r.end().min(end) - s,
                    }
                }),
        )
    }

    pub fn total_bad_bytes(&self) -> u64 {
        self.lock().iter().map(|r| r.len).sum()
    }

    pub fn ranges(&self) -> Vec<ByteRange> {
        self.lock().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<ByteRange>> {
        // A panic while holding this lock cannot leave the Vec half-updated in a way
        // that breaks invariants worse than losing one insert, so recover the data.
        self.ranges.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_and_counts_overlap() {
        let m = BadSectorMap::new();
        m.insert(ByteRange {
            start: 1024,
            len: 512,
        });
        m.insert(ByteRange {
            start: 512,
            len: 512,
        });
        m.insert(ByteRange {
            start: 4096,
            len: 512,
        });
        assert_eq!(
            m.ranges(),
            vec![
                ByteRange {
                    start: 512,
                    len: 1024
                },
                ByteRange {
                    start: 4096,
                    len: 512
                }
            ]
        );
        assert_eq!(m.bad_bytes_in(0, 600), 88);
        assert_eq!(m.bad_bytes_in(1536, 2560), 0);
        assert_eq!(m.bad_bytes_in(0, 10_000), 1536);
        assert!(!m.overlaps(1536, 2560));
    }

    #[test]
    fn building_at_once_equals_inserting_one_by_one() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        for round in 0..200 {
            let spread = 10 + round * 20;
            let mut ranges: Vec<ByteRange> = (0..100)
                .map(|_| ByteRange {
                    start: next(spread),
                    len: next(12),
                })
                .collect();
            ranges.push(ByteRange {
                start: u64::MAX - next(5),
                len: 10,
            });
            let one_by_one = BadSectorMap::new();
            for &r in &ranges {
                one_by_one.insert(r);
            }
            assert_eq!(
                BadSectorMap::from_ranges(ranges).ranges(),
                one_by_one.ranges()
            );
        }
    }

    #[test]
    fn slice_rebases() {
        let m = BadSectorMap::from_ranges([ByteRange {
            start: 1000,
            len: 100,
        }]);
        let s = m.slice(1050, 1000);
        assert_eq!(s.ranges(), vec![ByteRange { start: 0, len: 50 }]);
    }
}
