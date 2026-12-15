//! Per-file facts gathered from a base MFT record and any extension records.

use crate::mft::Mft;
use crate::record::*;
use crate::runs::{decode_runs, Run, RunMap, MAX_RUNS_PER_FILE};
use crate::util::{filetime_to_unix, u16_at, u32_at, u64_at, utf16le_lossy};
use salvage_io::{BlockSource, Extent};
use std::collections::BTreeSet;

const ATTR_FLAG_COMPRESSED: u16 = 0x0001;
const ATTR_FLAG_ENCRYPTED: u16 = 0x4000;
const FILE_ATTR_ENCRYPTED: u32 = 0x4000;
const MAX_LIST_BYTES: u64 = 8 << 20;
const MAX_EXTENSION_RECORDS: usize = 512;
/// Compression units above this (in bytes) are not real NTFS and would be a memory hazard.
const MAX_COMPRESSION_UNIT_BYTES: u64 = 4 << 20;
const MFT_REF_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

pub(crate) fn ref_index(r: u64) -> u64 {
    r & MFT_REF_MASK
}

pub(crate) fn ref_seq(r: u64) -> u16 {
    (r >> 48) as u16
}

#[derive(Debug, Clone)]
pub(crate) struct NameFact {
    pub parent_ref: u64,
    /// Higher is preferred: Win32 / Win32+DOS (3) > POSIX (2) > DOS (1).
    pub rank: u8,
    pub name: String,
    pub created: Option<i64>,
    pub modified: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DataHead {
    pub flags: u16,
    pub comp_unit: u16,
    pub alloc: u64,
    pub real: u64,
    pub init: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct DataFrag {
    pub lowest_vcn: u64,
    pub runs: Vec<Run>,
}

#[derive(Debug)]
pub(crate) enum ListSource {
    Resident(Vec<u8>),
    NonResident { runs: Vec<Run>, real: u64 },
}

#[derive(Debug, Clone)]
pub(crate) enum ContentKind {
    Empty,
    Resident {
        record: u64,
        offset: u32,
        len: u32,
    },
    NonResident {
        map: RunMap,
        init: u64,
        unit_clusters: Option<u64>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Content {
    pub kind: ContentKind,
    pub size: u64,
    pub encrypted: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Facts {
    pub index: u64,
    pub flags: u16,
    pub name: Option<NameFact>,
    pub si_created: Option<i64>,
    pub si_modified: Option<i64>,
    pub si_attrs: Option<u32>,
    pub resident: Option<(u64, u32, u32)>,
    pub head: Option<DataHead>,
    pub frags: Vec<DataFrag>,
    pub list: Option<ListSource>,
    pub has_index_root: bool,
    pub efs: bool,
    pub label: Option<String>,
    pub run_errors: usize,
}

impl Facts {
    pub fn new(index: u64, hdr: &RecHeader) -> Self {
        Self {
            index,
            flags: hdr.flags,
            ..Self::default()
        }
    }

    pub fn in_use(&self) -> bool {
        self.flags & FLAG_IN_USE != 0
    }

    pub fn is_dir(&self) -> bool {
        self.flags & FLAG_DIR != 0 || (self.has_index_root && self.head.is_none())
    }

    pub fn has_list(&self) -> bool {
        self.list.is_some()
    }

    /// Folds one record's attributes into the facts. Extension records pass `base = false`.
    pub fn absorb(&mut self, rec_index: u64, attrs: &[Attr<'_>], base: bool) {
        for a in attrs {
            match a.type_code {
                ATTR_STANDARD_INFORMATION => self.absorb_std_info(a),
                ATTR_FILE_NAME => self.absorb_file_name(a),
                ATTR_DATA if a.name.is_empty() => self.absorb_data(rec_index, a),
                ATTR_ATTRIBUTE_LIST if base => self.absorb_list(a),
                ATTR_INDEX_ROOT if utf16le_lossy(a.name) == "$I30" => self.has_index_root = true,
                ATTR_VOLUME_NAME if base => {
                    if let AttrBody::Resident { value, .. } = a.body {
                        self.label = Some(utf16le_lossy(value));
                    }
                }
                ATTR_EFS => self.efs = true,
                _ => {}
            }
        }
    }

    fn absorb_std_info(&mut self, a: &Attr<'_>) {
        let AttrBody::Resident { value, .. } = a.body else {
            return;
        };
        if self.si_modified.is_some() || self.si_created.is_some() {
            return;
        }
        self.si_created = u64_at(value, 0).and_then(filetime_to_unix);
        self.si_modified = u64_at(value, 8).and_then(filetime_to_unix);
        self.si_attrs = u32_at(value, 32);
    }

    fn absorb_file_name(&mut self, a: &Attr<'_>) {
        let AttrBody::Resident { value, .. } = a.body else {
            return;
        };
        let (Some(parent_ref), Some(&name_len), Some(&ns)) =
            (u64_at(value, 0), value.get(64), value.get(65))
        else {
            return;
        };
        let Some(raw) = value.get(66..66 + usize::from(name_len) * 2) else {
            return;
        };
        let rank = match ns {
            1 | 3 => 3,
            0 => 2,
            2 => 1,
            _ => return,
        };
        if self.name.as_ref().is_some_and(|n| n.rank >= rank) {
            return;
        }
        self.name = Some(NameFact {
            parent_ref,
            rank,
            name: utf16le_lossy(raw),
            created: u64_at(value, 8).and_then(filetime_to_unix),
            modified: u64_at(value, 16).and_then(filetime_to_unix),
        });
    }

    fn absorb_data(&mut self, rec_index: u64, a: &Attr<'_>) {
        match a.body {
            AttrBody::Resident { offset, value } => {
                if self.resident.is_none() && self.head.is_none() && self.frags.is_empty() {
                    self.resident = Some((rec_index, offset as u32, value.len() as u32));
                    self.head = Some(DataHead {
                        flags: a.flags,
                        comp_unit: 0,
                        alloc: value.len() as u64,
                        real: value.len() as u64,
                        init: value.len() as u64,
                    });
                }
            }
            AttrBody::NonResident {
                lowest_vcn,
                mapping,
                comp_unit,
                alloc,
                real,
                init,
            } => {
                if self.resident.is_some() {
                    return;
                }
                let decoded = decode_runs(mapping);
                if decoded.error.is_some() {
                    self.run_errors += 1;
                }
                if lowest_vcn == 0 && self.head.is_none() {
                    self.head = Some(DataHead {
                        flags: a.flags,
                        comp_unit,
                        alloc,
                        real,
                        init,
                    });
                }
                self.frags.push(DataFrag {
                    lowest_vcn,
                    runs: decoded.runs,
                });
            }
        }
    }

    fn absorb_list(&mut self, a: &Attr<'_>) {
        self.list = Some(match a.body {
            AttrBody::Resident { value, .. } => ListSource::Resident(value.to_vec()),
            AttrBody::NonResident { mapping, real, .. } => ListSource::NonResident {
                runs: decode_runs(mapping).runs,
                real,
            },
        });
    }

    /// Reads extension records named by `$ATTRIBUTE_LIST` and merges their attributes.
    pub fn resolve_list(&mut self, mft: &Mft, src: &dyn BlockSource) {
        let Some(list) = self.list.take() else { return };
        let bytes = match list {
            ListSource::Resident(v) => v,
            ListSource::NonResident { runs, real } => {
                let n = real.min(MAX_LIST_BYTES) as usize;
                let mut buf = vec![0u8; n];
                RunMap::from_runs(&runs).read_at(src, mft.cluster_size, 0, &mut buf);
                buf
            }
        };
        let mut wanted = BTreeSet::new();
        let mut off = 0usize;
        while let (Some(ty), Some(rec_len)) = (u32_at(&bytes, off), u16_at(&bytes, off + 4)) {
            let rec_len = usize::from(rec_len);
            if rec_len < 26 || off + rec_len > bytes.len() {
                break;
            }
            if let Some(r) = u64_at(&bytes, off + 16) {
                let idx = ref_index(r);
                if idx != self.index && matches!(ty, 0x10 | 0x30 | 0x80) {
                    wanted.insert(idx);
                }
            }
            off += rec_len;
        }
        for idx in wanted.into_iter().take(MAX_EXTENSION_RECORDS) {
            let Some((buf, hdr)) = mft.read_record(src, idx) else {
                continue;
            };
            if ref_index(hdr.base_ref) != self.index {
                continue;
            }
            if let Ok(attrs) = walk_attrs(&buf, hdr.attrs_off) {
                self.absorb(idx, &attrs, false);
            }
        }
    }

    /// Stitches data-run fragments (ordered by starting VCN) into one run list.
    /// Missing stretches become sparse runs so later data keeps its correct position.
    pub fn data_runs(&self) -> (Vec<Run>, bool) {
        let mut frags: Vec<&DataFrag> = self.frags.iter().collect();
        frags.sort_by_key(|f| f.lowest_vcn);
        let mut runs: Vec<Run> = Vec::new();
        let mut next = 0u64;
        let mut incomplete = false;
        for f in frags {
            if f.lowest_vcn < next {
                continue;
            }
            if f.lowest_vcn > next {
                incomplete = true;
                runs.push(Run {
                    len: f.lowest_vcn - next,
                    lcn: None,
                });
            }
            for r in &f.runs {
                next = next.saturating_add(r.len);
                runs.push(*r);
            }
            if runs.len() > MAX_RUNS_PER_FILE {
                incomplete = true;
                break;
            }
        }
        (runs, incomplete)
    }

    pub fn is_encrypted(&self) -> bool {
        let data_flag = self
            .head
            .is_some_and(|h| h.flags & ATTR_FLAG_ENCRYPTED != 0);
        let si_flag = self.si_attrs.is_some_and(|a| a & FILE_ATTR_ENCRYPTED != 0);
        !self.is_dir() && (data_flag || si_flag || self.efs)
    }

    /// Builds the content descriptor and the (volume-clipped) extent list.
    pub fn content(&self, volume_len: u64, cluster_size: u64) -> (Content, Vec<Extent>, bool) {
        let encrypted = self.is_encrypted();
        if self.is_dir() {
            return (
                Content {
                    kind: ContentKind::Empty,
                    size: 0,
                    encrypted: false,
                },
                vec![],
                false,
            );
        }
        if let Some((record, offset, len)) = self.resident {
            let c = Content {
                kind: ContentKind::Resident {
                    record,
                    offset,
                    len,
                },
                size: u64::from(len),
                encrypted,
            };
            return (c, vec![], false);
        }
        let Some(head) = self.head else {
            return (
                Content {
                    kind: ContentKind::Empty,
                    size: 0,
                    encrypted,
                },
                vec![],
                false,
            );
        };
        let (runs, incomplete) = self.data_runs();
        let map = RunMap::from_runs(&runs);
        let mut size = head.real;
        if head.alloc > 0 && size > head.alloc {
            size = head.alloc;
        }
        let compressed = head.flags & ATTR_FLAG_COMPRESSED != 0 && head.comp_unit > 0;
        let unit_clusters = if compressed && head.comp_unit <= 16 {
            let u = 1u64 << head.comp_unit;
            (u.saturating_mul(cluster_size) <= MAX_COMPRESSION_UNIT_BYTES).then_some(u)
        } else {
            None
        };
        let extents = extents_of(
            &map,
            size,
            volume_len,
            cluster_size,
            unit_clusters.is_none(),
        );
        let content = Content {
            kind: ContentKind::NonResident {
                map,
                init: head.init.min(size),
                unit_clusters,
            },
            size,
            encrypted,
        };
        (content, extents, incomplete)
    }
}

fn extents_of(
    map: &RunMap,
    size: u64,
    volume_len: u64,
    cs: u64,
    trim_to_size: bool,
) -> Vec<Extent> {
    let mut out: Vec<Extent> = Vec::new();
    for s in map.segs() {
        let Some(lcn) = s.lcn else { continue };
        let Some(offset_in_vol) = lcn.checked_mul(cs) else {
            continue;
        };
        let mut len = s.len.saturating_mul(cs);
        if trim_to_size {
            let file_pos = s.vcn.saturating_mul(cs);
            if file_pos >= size {
                break;
            }
            len = len.min(size - file_pos);
        }
        if offset_in_vol >= volume_len {
            continue;
        }
        len = len.min(volume_len - offset_in_vol);
        if let Some(last) = out.last_mut() {
            if last.offset + last.len == offset_in_vol {
                last.len += len;
                continue;
            }
        }
        out.push(Extent {
            offset: offset_in_vol,
            len,
        });
    }
    out
}
