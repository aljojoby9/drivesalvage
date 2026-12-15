//! Data-run (mapping pairs) decoding and virtual-to-physical cluster mapping.

use crate::util::read_zero_fill;
use salvage_io::BlockSource;

/// Sanity ceilings so corrupt run lists cannot make us allocate or loop without bound.
const MAX_TOTAL_CLUSTERS: u64 = 1 << 40;
const MAX_LCN: u64 = 1 << 52;
pub(crate) const MAX_RUNS_PER_FILE: usize = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Run {
    pub len: u64,
    /// `None` is a sparse (unallocated) run.
    pub lcn: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Decoded {
    pub runs: Vec<Run>,
    /// Set when decoding stopped early; `runs` holds everything decoded before the error.
    pub error: Option<&'static str>,
}

pub(crate) fn decode_runs(data: &[u8]) -> Decoded {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut lcn: i64 = 0;
    let mut total: u64 = 0;
    let mut error = None;
    while let Some(&header) = data.get(pos) {
        if header == 0 {
            break;
        }
        pos += 1;
        let len_size = usize::from(header & 0x0F);
        let off_size = usize::from(header >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 {
            error = Some("invalid run header");
            break;
        }
        let Some(len_bytes) = data.get(pos..pos + len_size) else {
            error = Some("run list truncated");
            break;
        };
        pos += len_size;
        let Some(off_bytes) = data.get(pos..pos + off_size) else {
            error = Some("run list truncated");
            break;
        };
        pos += off_size;

        let len = le_unsigned(len_bytes);
        total = total.saturating_add(len);
        if len == 0 || total > MAX_TOTAL_CLUSTERS || runs.len() >= MAX_RUNS_PER_FILE {
            error = Some("implausible run length");
            break;
        }
        if off_size == 0 {
            runs.push(Run { len, lcn: None });
            continue;
        }
        match lcn.checked_add(le_signed(off_bytes)) {
            Some(next) if next >= 0 && (next as u64).saturating_add(len) <= MAX_LCN => {
                lcn = next;
                runs.push(Run {
                    len,
                    lcn: Some(next as u64),
                });
            }
            _ => {
                error = Some("run start cluster out of range");
                break;
            }
        }
    }
    Decoded { runs, error }
}

fn le_unsigned(b: &[u8]) -> u64 {
    b.iter()
        .rev()
        .fold(0u64, |acc, &x| (acc << 8) | u64::from(x))
}

fn le_signed(b: &[u8]) -> i64 {
    let negative = b.last().is_some_and(|&x| x & 0x80 != 0);
    let mut v = if negative { u64::MAX } else { 0 };
    for &x in b.iter().rev() {
        v = (v << 8) | u64::from(x);
    }
    v as i64
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Seg {
    pub vcn: u64,
    pub len: u64,
    pub lcn: Option<u64>,
}

/// Maps a virtual cluster stream (a file's content) onto the volume.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunMap {
    segs: Vec<Seg>,
    total: u64,
}

impl RunMap {
    pub fn from_runs(runs: &[Run]) -> Self {
        let mut segs = Vec::with_capacity(runs.len());
        let mut vcn = 0u64;
        for r in runs {
            segs.push(Seg {
                vcn,
                len: r.len,
                lcn: r.lcn,
            });
            vcn = vcn.saturating_add(r.len);
        }
        Self { segs, total: vcn }
    }

    pub fn total_clusters(&self) -> u64 {
        self.total
    }

    pub fn segs(&self) -> &[Seg] {
        &self.segs
    }

    /// Drops everything at and after the first run that starts outside the volume and
    /// trims a run that straddles its end, so scans never walk zero-filled phantom space.
    pub fn clipped_to_volume(&self, volume_len: u64, cluster_size: u64) -> Self {
        let limit = volume_len / cluster_size.max(1);
        let mut out = Vec::new();
        for s in &self.segs {
            match s.lcn {
                Some(l) if l >= limit => break,
                Some(l) => {
                    let len = s.len.min(limit - l);
                    out.push(Run { len, lcn: Some(l) });
                    if len < s.len {
                        break;
                    }
                }
                None => out.push(Run {
                    len: s.len,
                    lcn: None,
                }),
            }
        }
        Self::from_runs(&out)
    }

    /// Reads `buf.len()` bytes of the virtual stream starting at byte `offset`.
    /// Sparse runs, space past the last run and unreadable sectors all read as zeros.
    pub fn read_at(&self, src: &dyn BlockSource, cluster_size: u64, offset: u64, buf: &mut [u8]) {
        let cs = cluster_size.max(1);
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset.saturating_add(done as u64);
            let vcn = pos / cs;
            let idx = self
                .segs
                .partition_point(|s| s.vcn.saturating_add(s.len) <= vcn);
            let Some(seg) = self.segs.get(idx) else {
                buf[done..].fill(0);
                return;
            };
            let seg_end = seg.vcn.saturating_add(seg.len).saturating_mul(cs);
            let n = seg_end.saturating_sub(pos).min((buf.len() - done) as u64) as usize;
            let n = n.max(1);
            let dst = &mut buf[done..done + n];
            let phys = seg.lcn.and_then(|l| {
                l.checked_mul(cs)?
                    .checked_add(pos.saturating_sub(seg.vcn.saturating_mul(cs)))
            });
            match phys {
                Some(p) => read_zero_fill(src, p, dst),
                None => dst.fill(0),
            }
            done += n;
        }
    }

    /// Number of allocated (non-sparse) clusters among `count` clusters starting at `vcn`.
    pub fn allocated_in(&self, vcn: u64, count: u64) -> u64 {
        let end = vcn.saturating_add(count);
        let first = self
            .segs
            .partition_point(|s| s.vcn.saturating_add(s.len) <= vcn);
        let mut n = 0u64;
        for s in &self.segs[first..] {
            if s.vcn >= end {
                break;
            }
            if s.lcn.is_some() {
                let lo = s.vcn.max(vcn);
                let hi = s.vcn.saturating_add(s.len).min(end);
                n += hi.saturating_sub(lo);
            }
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salvage_io::MemorySource;

    #[test]
    fn decodes_classic_example() {
        let d = decode_runs(&[0x21, 0x18, 0x34, 0x56, 0x00]);
        assert_eq!(d.error, None);
        assert_eq!(
            d.runs,
            vec![Run {
                len: 0x18,
                lcn: Some(0x5634)
            }]
        );
    }

    #[test]
    fn decodes_negative_delta_and_sparse() {
        let d = decode_runs(&[
            0x31, 0x10, 0x00, 0x10, 0x01, // 16 clusters at 0x011000
            0x01, 0x08, // 8 sparse
            0x11, 0x05, 0xF0, // 5 clusters at previous - 16
            0x00,
        ]);
        assert_eq!(d.error, None);
        assert_eq!(
            d.runs,
            vec![
                Run {
                    len: 0x10,
                    lcn: Some(0x11000)
                },
                Run { len: 8, lcn: None },
                Run {
                    len: 5,
                    lcn: Some(0x11000 - 16)
                },
            ]
        );
    }

    #[test]
    fn sparse_run_does_not_move_lcn_base() {
        let d = decode_runs(&[0x11, 0x04, 0x20, 0x01, 0x04, 0x11, 0x04, 0x10, 0x00]);
        assert_eq!(d.runs[2].lcn, Some(0x30));
    }

    #[test]
    fn eight_byte_fields() {
        let mut data = vec![0x88];
        data.extend_from_slice(&3u64.to_le_bytes());
        data.extend_from_slice(&0x1000u64.to_le_bytes());
        data.push(0);
        let d = decode_runs(&data);
        assert_eq!(
            d.runs,
            vec![Run {
                len: 3,
                lcn: Some(0x1000)
            }]
        );
    }

    #[test]
    fn negative_first_lcn_is_an_error() {
        let d = decode_runs(&[0x11, 0x04, 0xFF, 0x00]);
        assert!(d.runs.is_empty());
        assert!(d.error.is_some());
    }

    #[test]
    fn bad_encodings_stop_decoding_but_keep_prefix() {
        let d = decode_runs(&[0x11, 0x04, 0x10, 0x09, 0x01]);
        assert_eq!(d.runs.len(), 1);
        assert!(d.error.is_some());
        let d = decode_runs(&[0x11, 0x04, 0x10, 0x31, 0x01]);
        assert_eq!(d.runs.len(), 1);
        assert_eq!(d.error, Some("run list truncated"));
        let d = decode_runs(&[0x11, 0x00, 0x10]);
        assert!(d.runs.is_empty());
        let d = decode_runs(&[0x01, 0x04, 0x11]);
        assert_eq!(d.runs.len(), 1);
    }

    #[test]
    fn unterminated_list_is_accepted() {
        let d = decode_runs(&[0x11, 0x02, 0x05]);
        assert_eq!(d.error, None);
        assert_eq!(d.runs.len(), 1);
    }

    #[test]
    fn run_map_reads_across_runs_and_sparse() {
        let mut disk = vec![0u8; 64];
        for (i, b) in disk.iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        let src = MemorySource::new(disk.clone(), "m");
        let map = RunMap::from_runs(&[
            Run {
                len: 2,
                lcn: Some(4),
            },
            Run { len: 1, lcn: None },
            Run {
                len: 1,
                lcn: Some(0),
            },
        ]);
        let mut buf = vec![0xAAu8; 40];
        map.read_at(&src, 8, 4, &mut buf);
        assert_eq!(&buf[..12], &disk[36..48]);
        assert!(buf[12..20].iter().all(|&b| b == 0));
        assert_eq!(&buf[20..28], &disk[0..8]);
        assert!(buf[28..].iter().all(|&b| b == 0));
        assert_eq!(map.allocated_in(0, 4), 3);
        assert_eq!(map.allocated_in(2, 1), 0);
    }

    #[test]
    fn clip_removes_out_of_volume_runs() {
        let map = RunMap::from_runs(&[
            Run {
                len: 4,
                lcn: Some(2),
            },
            Run {
                len: 4,
                lcn: Some(100),
            },
        ]);
        let c = map.clipped_to_volume(8 * 512, 512);
        assert_eq!(c.total_clusters(), 4);
        let c = map.clipped_to_volume(4 * 512, 512);
        assert_eq!(c.total_clusters(), 2);
    }
}
