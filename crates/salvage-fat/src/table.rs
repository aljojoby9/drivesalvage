//! Allocation-table decoding and cluster-chain walking shared by FAT and exFAT.

use crate::util::{le16, le32, Notes};
use salvage_io::Extent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Width {
    Fat12,
    Fat16,
    Fat32,
    ExFat,
}

impl Width {
    fn eoc_min(self) -> u32 {
        match self {
            Width::Fat12 => 0xFF8,
            Width::Fat16 => 0xFFF8,
            Width::Fat32 => 0x0FFF_FFF8,
            Width::ExFat => 0xFFFF_FFF8,
        }
    }

    fn bad(self) -> u32 {
        self.eoc_min() - 1
    }

    /// Bytes needed to address entries `0..entries`, plus slack for FAT12's straddling pairs.
    pub fn bytes_for(self, entries: u64) -> u64 {
        match self {
            Width::Fat12 => (entries * 3).div_ceil(2) + 1,
            Width::Fat16 => entries * 2,
            Width::Fat32 | Width::ExFat => entries * 4,
        }
    }

    pub fn entries_in(self, bytes: u64) -> u64 {
        match self {
            Width::Fat12 => bytes * 2 / 3,
            Width::Fat16 => bytes / 2,
            Width::Fat32 | Width::ExFat => bytes / 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Free,
    Bad,
    Eoc,
    Link(u32),
    Invalid,
}

pub(crate) struct Table {
    width: Width,
    data: Vec<u8>,
    /// Highest valid cluster number.
    pub max_cluster: u32,
}

impl Table {
    pub fn new(width: Width, data: Vec<u8>, max_cluster: u32) -> Self {
        let addressable = width.entries_in(data.len() as u64).saturating_sub(1);
        let max_cluster = u64::from(max_cluster)
            .min(addressable)
            .min(u64::from(u32::MAX)) as u32;
        Self {
            width,
            data,
            max_cluster,
        }
    }

    pub fn raw(&self, cluster: u32) -> Option<u32> {
        let c = cluster as usize;
        let d = &self.data;
        match self.width {
            Width::Fat12 => {
                let o = c.checked_add(c / 2)?;
                if o + 2 > d.len() {
                    return None;
                }
                let v = u32::from(le16(d, o));
                Some(if c.is_multiple_of(2) {
                    v & 0xFFF
                } else {
                    v >> 4
                })
            }
            Width::Fat16 => {
                let o = c.checked_mul(2)?;
                (o + 2 <= d.len()).then(|| u32::from(le16(d, o)))
            }
            Width::Fat32 | Width::ExFat => {
                let o = c.checked_mul(4)?;
                (o + 4 <= d.len()).then(|| {
                    let v = le32(d, o);
                    if self.width == Width::Fat32 {
                        v & 0x0FFF_FFFF
                    } else {
                        v
                    }
                })
            }
        }
    }

    pub fn classify(&self, v: u32) -> Next {
        if v == 0 {
            Next::Free
        } else if v >= self.width.eoc_min() {
            Next::Eoc
        } else if v == self.width.bad() {
            Next::Bad
        } else if v >= 2 && v <= self.max_cluster {
            Next::Link(v)
        } else {
            Next::Invalid
        }
    }

    pub fn next(&self, cluster: u32) -> Next {
        self.raw(cluster)
            .map_or(Next::Invalid, |v| self.classify(v))
    }

    pub fn is_free(&self, cluster: u32) -> bool {
        self.raw(cluster) == Some(0)
    }

    /// Entry 0 holds the media descriptor in its low byte (0xF0..=0xFF on real volumes).
    pub fn media_byte_ok(&self) -> bool {
        self.raw(0).is_some_and(|v| v & 0xFF >= 0xF0)
    }

    /// Number of entries that no healthy table can contain (value 1, or between the
    /// last cluster and the bad-cluster marker).
    pub fn anomalies(&self) -> u64 {
        (2..=self.max_cluster)
            .filter(|&c| self.next(c) == Next::Invalid)
            .count() as u64
    }
}

/// Orders table copies best-first: valid media byte, then fewest impossible entries.
/// The sort is stable so on a healthy volume copy 0 stays primary.
pub(crate) fn rank_copies(tables: &[Table]) -> Vec<usize> {
    let mut order: Vec<(usize, bool, u64)> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| (i, !t.media_byte_ok(), t.anomalies()))
        .collect();
    order.sort_by_key(|&(_, bad_media, anomalies)| (bad_media, anomalies));
    order.into_iter().map(|(i, _, _)| i).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Run {
    pub first: u32,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainEnd {
    Eoc,
    /// Stopped because enough clusters had been collected.
    Limit,
    Free,
    Bad,
    Invalid,
    Loop,
}

pub(crate) struct Chain {
    pub runs: Vec<Run>,
    pub len: u64,
    pub end: ChainEnd,
}

/// Walks chains with loop detection; the visited bitmap is reused between walks.
pub(crate) struct Walker {
    visited: Vec<u64>,
}

impl Walker {
    pub fn new(max_cluster: u32) -> Self {
        Self {
            visited: vec![0; (max_cluster as usize) / 64 + 1],
        }
    }

    fn test_and_set(&mut self, c: u32) -> bool {
        let (w, b) = (c as usize / 64, c % 64);
        match self.visited.get_mut(w) {
            Some(word) => {
                let seen = *word >> b & 1 == 1;
                *word |= 1 << b;
                seen
            }
            None => true,
        }
    }

    fn clear(&mut self, runs: &[Run]) {
        for r in runs {
            for c in r.first..r.first.saturating_add(r.count) {
                if let Some(word) = self.visited.get_mut(c as usize / 64) {
                    *word &= !(1u64 << (c % 64));
                }
            }
        }
    }

    /// Follows the chain from `start`, collecting at most `max_len` clusters.
    pub fn walk(&mut self, table: &Table, start: u32, max_len: u64) -> Chain {
        let mut runs: Vec<Run> = Vec::new();
        let mut len = 0u64;
        let mut cur = start;
        let end = loop {
            if len >= max_len {
                break ChainEnd::Limit;
            }
            if cur < 2 || cur > table.max_cluster {
                break ChainEnd::Invalid;
            }
            if self.test_and_set(cur) {
                break ChainEnd::Loop;
            }
            len += 1;
            match runs.last_mut() {
                Some(r) if r.first.checked_add(r.count) == Some(cur) => r.count += 1,
                _ => runs.push(Run {
                    first: cur,
                    count: 1,
                }),
            }
            if len >= max_len {
                break ChainEnd::Limit;
            }
            match table.next(cur) {
                Next::Link(n) => cur = n,
                Next::Eoc => break ChainEnd::Eoc,
                Next::Free => break ChainEnd::Free,
                Next::Bad => break ChainEnd::Bad,
                Next::Invalid => break ChainEnd::Invalid,
            }
        };
        self.clear(&runs);
        Chain { runs, len, end }
    }
}

/// Where cluster data lives inside the volume.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub data_start: u64,
    pub cluster_size: u64,
    pub volume_len: u64,
    pub max_cluster: u32,
}

impl Geometry {
    pub fn cluster_offset(&self, cluster: u32) -> u64 {
        self.data_start
            .saturating_add((u64::from(cluster) - 2) * self.cluster_size)
    }

    /// Converts cluster runs to byte extents holding at most `limit` bytes, clipped to
    /// the volume. The flag reports that data lay beyond the end of the volume.
    pub fn extents(&self, runs: &[Run], limit: u64) -> (Vec<Extent>, bool) {
        let mut out = Vec::with_capacity(runs.len());
        let mut left = limit;
        let mut clipped = false;
        for r in runs {
            if left == 0 {
                break;
            }
            let offset = self.cluster_offset(r.first);
            let mut len = (u64::from(r.count) * self.cluster_size).min(left);
            if offset >= self.volume_len {
                clipped = true;
                break;
            }
            if offset + len > self.volume_len {
                len = self.volume_len - offset;
                clipped = true;
            }
            left -= len;
            match out.last_mut() {
                Some(Extent { offset: o, len: l }) if *o + *l == offset => *l += len,
                _ => out.push(Extent { offset, len }),
            }
            if clipped {
                break;
            }
        }
        (out, clipped)
    }
}

/// Clusters a deleted file most likely occupied, clipped to the last valid cluster.
///
/// Its chain is gone, so it is assumed to run on from `first`. Clusters in use by other
/// files are stepped over: files are written into free space, so the file either went
/// around them or lost those parts anyway. If even the first cluster is taken the file was
/// overwritten and there is nothing to step around.
pub(crate) fn deleted_runs(
    table: Option<&Table>,
    first: u32,
    wanted: u64,
    max_cluster: u32,
) -> (Vec<Run>, bool) {
    if first < 2 || first > max_cluster || wanted == 0 {
        return (Vec::new(), wanted > 0);
    }
    let around = table.filter(|t| t.is_free(first));
    let mut runs: Vec<Run> = Vec::new();
    let mut left = wanted;
    for c in first..=max_cluster {
        if left == 0 {
            break;
        }
        if around.is_some_and(|t| !t.is_free(c)) {
            continue;
        }
        match runs.last_mut() {
            Some(r) if r.first + r.count == c => r.count += 1,
            _ => runs.push(Run { first: c, count: 1 }),
        }
        left -= 1;
    }
    (runs, left > 0)
}

/// The set of table copies plus a loop-safe walker; picks the best copy per chain.
pub(crate) struct Chains {
    /// Best table first, tagged with its original (0-based) FAT number.
    pub tables: Vec<(usize, Table)>,
    walker: Walker,
}

impl Chains {
    pub fn new(tables: Vec<(usize, Table)>, max_cluster: u32) -> Self {
        Self {
            tables,
            walker: Walker::new(max_cluster),
        }
    }

    /// Walks from `first` in each copy until one is valid. `needed` is the cluster count
    /// a file requires; directories pass `None` and must end properly (or hit `max_len`).
    pub fn choose(
        &mut self,
        first: u32,
        needed: Option<u64>,
        max_len: u64,
        notes: &mut Notes,
    ) -> Chain {
        let mut best: Option<Chain> = None;
        for slot in 0..self.tables.len() {
            let chain = self.walker.walk(&self.tables[slot].1, first, max_len);
            let good = match needed {
                Some(n) => chain.len >= n,
                None => chain.end == ChainEnd::Eoc || chain.len >= max_len,
            };
            if good {
                if slot > 0 {
                    let copy = self.tables[slot].0 + 1;
                    notes.count("chain recovered from a FAT mirror", || {
                        format!("cluster {first} (FAT #{copy})")
                    });
                }
                return chain;
            }
            if best.as_ref().is_none_or(|b| chain.len > b.len) {
                best = Some(chain);
            }
        }
        best.unwrap_or(Chain {
            runs: Vec::new(),
            len: 0,
            end: ChainEnd::Invalid,
        })
    }
}
