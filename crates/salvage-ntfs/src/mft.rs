//! Locating the $MFT data stream, with fallbacks for a damaged record 0.

use crate::boot::Geometry;
use crate::facts::Facts;
use crate::record::{load_record, walk_attrs, RecHeader};
use crate::runs::{Run, RunMap};
use crate::util::read_zero_fill;
use salvage_io::BlockSource;

pub(crate) struct Mft {
    pub map: RunMap,
    pub record_size: usize,
    pub cluster_size: u64,
}

impl Mft {
    /// Reads and fixes up one record by index. `None` for blank, unmapped or damaged records.
    pub fn read_record(&self, src: &dyn BlockSource, index: u64) -> Option<(Vec<u8>, RecHeader)> {
        let off = index.checked_mul(self.record_size as u64)?;
        let mut buf = vec![0u8; self.record_size];
        self.map.read_at(src, self.cluster_size, off, &mut buf);
        let hdr = load_record(&mut buf).ok()?;
        Some((buf, hdr))
    }
}

pub(crate) struct MftPlan {
    pub mft: Mft,
    /// Records the $MFT attributes vouch for. Beyond this, records are only trusted if
    /// they carry their own record number (see `probe_tail`).
    pub known_records: u64,
    /// True when the extent of the MFT is a guess (mirror was stale or unavailable).
    pub probe_tail: bool,
}

struct Candidate {
    runs: Vec<Run>,
    real_size: u64,
}

pub(crate) fn locate(src: &dyn BlockSource, g: &Geometry, notes: &mut Vec<String>) -> MftPlan {
    let cs = u64::from(g.cluster_size);
    let rs = g.record_size as usize;
    let expected_lcn = g.mft_offset / cs;

    let from_primary = try_candidate(src, g, g.mft_offset, expected_lcn);
    let (cand, via_mirror) = match from_primary {
        Some(c) => (Some(c), false),
        None => {
            let m = g
                .mftmirr_offset
                .and_then(|o| try_candidate(src, g, o, expected_lcn));
            (m, true)
        }
    };
    match cand {
        Some(c) => {
            let known = (c.real_size.min(
                RunMap::from_runs(&c.runs)
                    .total_clusters()
                    .saturating_mul(cs),
            )) / rs as u64;
            let mut runs = c.runs;
            if via_mirror {
                notes.push(
                    "$MFT record 0 damaged; MFT location recovered from $MFTMirr (the MFT may be larger than the mirror records, so following records are probed)"
                        .into(),
                );
                if let Some(Run { len, lcn: Some(l) }) = runs.last().copied() {
                    let after = l.saturating_add(len);
                    let room = (src.len() / cs).saturating_sub(after);
                    if room > 0 {
                        runs.push(Run {
                            len: room,
                            lcn: Some(after),
                        });
                    }
                }
            }
            MftPlan {
                mft: Mft {
                    map: RunMap::from_runs(&runs).clipped_to_volume(src.len(), cs),
                    record_size: rs,
                    cluster_size: cs,
                },
                known_records: known,
                probe_tail: via_mirror,
            }
        }
        None => {
            notes.push(
                "$MFT record 0 and $MFTMirr both unusable; scanning forward from the boot sector's MFT location"
                    .into(),
            );
            let room = (src.len() / cs).saturating_sub(expected_lcn);
            MftPlan {
                mft: Mft {
                    map: RunMap::from_runs(&[Run {
                        len: room,
                        lcn: Some(expected_lcn),
                    }]),
                    record_size: rs,
                    cluster_size: cs,
                },
                known_records: 0,
                probe_tail: true,
            }
        }
    }
}

fn try_candidate(
    src: &dyn BlockSource,
    g: &Geometry,
    offset: u64,
    expected_lcn: u64,
) -> Option<Candidate> {
    let cs = u64::from(g.cluster_size);
    let mut buf = vec![0u8; g.record_size as usize];
    read_zero_fill(src, offset, &mut buf);
    let hdr = load_record(&mut buf).ok()?;
    if hdr.base_ref != 0 || !hdr.in_use() {
        return None;
    }
    let attrs = walk_attrs(&buf, hdr.attrs_off).ok()?;
    let mut facts = Facts::new(0, &hdr);
    facts.absorb(0, &attrs, true);

    // The $MFT's own run list may continue in extension records stored inside the MFT.
    let first_pass = Mft {
        map: RunMap::from_runs(&facts.data_runs().0),
        record_size: g.record_size as usize,
        cluster_size: cs,
    };
    facts.resolve_list(&first_pass, src);

    let head = facts.head?;
    let (runs, incomplete) = facts.data_runs();
    if facts.resident.is_some() || runs.first().and_then(|r| r.lcn) != Some(expected_lcn) {
        return None;
    }
    if incomplete {
        log::warn!("$MFT run list is incomplete");
    }
    Some(Candidate {
        runs,
        real_size: head.real,
    })
}
