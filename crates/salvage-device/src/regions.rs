//! In-memory rescue state: a sorted, gap-free partition of `[0, total)` into regions.

use salvage_io::ByteRange;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// Never read, or skipped over after an error. Persisted as `pending`.
    Untried,
    /// A chunk read failed; sectors inside may still be good. Persisted as `pending`.
    Failed,
    Bad,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Region {
    pub start: u64,
    pub len: u64,
    pub state: State,
}

impl Region {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RegionMap {
    total: u64,
    regions: Vec<Region>,
}

impl RegionMap {
    pub fn new(total: u64) -> Self {
        let regions = if total == 0 {
            Vec::new()
        } else {
            vec![Region {
                start: 0,
                len: total,
                state: State::Untried,
            }]
        };
        Self { total, regions }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    /// Marks `[start, start+len)` (clamped to the device) with `state`, splitting and
    /// merging neighbours so the list stays minimal.
    pub fn set(&mut self, start: u64, len: u64, state: State) {
        let end = start.saturating_add(len).min(self.total);
        if start >= end {
            return;
        }
        let first = self.regions.partition_point(|r| r.end() <= start);
        let last = self.regions.partition_point(|r| r.start < end);
        let mut replacement = Vec::with_capacity(3);
        if let Some(head) = self.regions.get(first).filter(|r| r.start < start) {
            replacement.push(Region {
                start: head.start,
                len: start - head.start,
                state: head.state,
            });
        }
        replacement.push(Region {
            start,
            len: end - start,
            state,
        });
        if let Some(tail) = self
            .regions
            .get(last.wrapping_sub(1))
            .filter(|r| last > first && r.end() > end)
        {
            replacement.push(Region {
                start: end,
                len: tail.end() - end,
                state: tail.state,
            });
        }
        self.regions.splice(first..last, replacement);
        self.merge_around(first);
    }

    fn merge_around(&mut self, idx: usize) {
        let lo = idx.saturating_sub(1);
        let hi = (idx + 3).min(self.regions.len());
        let mut merged: Vec<Region> = Vec::with_capacity(hi - lo);
        for r in self.regions[lo..hi].iter().copied() {
            match merged.last_mut() {
                Some(prev) if prev.state == r.state && prev.end() == r.start => prev.len += r.len,
                _ => merged.push(r),
            }
        }
        self.regions.splice(lo..hi, merged);
    }

    pub fn bytes_in(&self, state: State) -> u64 {
        self.regions
            .iter()
            .filter(|r| r.state == state)
            .map(|r| r.len)
            .sum()
    }

    pub fn bytes_unresolved(&self) -> u64 {
        self.bytes_in(State::Untried) + self.bytes_in(State::Failed)
    }

    pub fn bad_ranges(&self) -> Vec<ByteRange> {
        self.regions
            .iter()
            .filter(|r| r.state == State::Bad)
            .map(|r| ByteRange {
                start: r.start,
                len: r.len,
            })
            .collect()
    }

    pub fn unresolved_ranges(&self) -> Vec<ByteRange> {
        let mut out: Vec<ByteRange> = Vec::new();
        for r in self
            .regions
            .iter()
            .filter(|r| matches!(r.state, State::Untried | State::Failed))
        {
            match out.last_mut() {
                Some(prev) if prev.end() == r.start => prev.len += r.len,
                _ => out.push(ByteRange {
                    start: r.start,
                    len: r.len,
                }),
            }
        }
        out
    }

    /// First region at or after `from` in one of `states`, clipped to start at `from`.
    pub fn next_in(&self, from: u64, states: &[State]) -> Option<Region> {
        let idx = self.regions.partition_point(|r| r.end() <= from);
        self.regions[idx..]
            .iter()
            .find(|r| states.contains(&r.state))
            .map(|r| {
                let start = r.start.max(from);
                Region {
                    start,
                    len: r.end() - start,
                    state: r.state,
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(m: &RegionMap) -> Vec<(u64, u64, State)> {
        m.regions()
            .iter()
            .map(|r| (r.start, r.len, r.state))
            .collect()
    }

    #[test]
    fn splits_and_merges() {
        let mut m = RegionMap::new(100);
        m.set(10, 20, State::Finished);
        m.set(30, 10, State::Finished);
        assert_eq!(
            states(&m),
            vec![
                (0, 10, State::Untried),
                (10, 30, State::Finished),
                (40, 60, State::Untried)
            ]
        );
        m.set(20, 30, State::Bad);
        assert_eq!(
            states(&m),
            vec![
                (0, 10, State::Untried),
                (10, 10, State::Finished),
                (20, 30, State::Bad),
                (50, 50, State::Untried)
            ]
        );
        m.set(0, 100, State::Finished);
        assert_eq!(states(&m), vec![(0, 100, State::Finished)]);
    }

    #[test]
    fn clamps_and_ignores_empty() {
        let mut m = RegionMap::new(10);
        m.set(5, 100, State::Bad);
        m.set(3, 0, State::Finished);
        m.set(50, 5, State::Finished);
        assert_eq!(states(&m), vec![(0, 5, State::Untried), (5, 5, State::Bad)]);
        assert!(RegionMap::new(0).regions().is_empty());
    }

    #[test]
    fn next_in_clips_to_cursor() {
        let mut m = RegionMap::new(100);
        m.set(0, 50, State::Finished);
        let r = m.next_in(60, &[State::Untried]).unwrap();
        assert_eq!((r.start, r.len), (60, 40));
        assert!(m.next_in(0, &[State::Bad]).is_none());
    }
}
