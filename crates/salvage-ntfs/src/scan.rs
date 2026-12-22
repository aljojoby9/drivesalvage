//! Sequential MFT enumeration and entry assembly.

use crate::boot::Geometry;
use crate::facts::{ref_index, ref_seq, Content, Facts, NameFact};
use crate::mft::MftPlan;
use crate::record::{load_record, walk_attrs, RecordError};
use salvage_io::{BlockSource, EntryState, FsEntry};

const SCAN_CHUNK_BYTES: usize = 4 << 20;
const MAX_RECORDS: u64 = 1 << 32;
const ROOT_RECORD: u64 = 5;
const LAST_RESERVED_RECORD: u64 = 23;
/// In a guessed MFT tail, this many consecutive non-records mean the MFT has ended.
const PROBE_GIVE_UP: u32 = 512;
const ROOT_METADATA_NAMES: [&str; 11] = [
    "$MFT", "$MFTMirr", "$LogFile", "$Volume", "$AttrDef", "$Bitmap", "$Boot", "$BadClus",
    "$Secure", "$UpCase", "$Extend",
];

const META_VALID: u8 = 1;
const META_IN_USE: u8 = 2;
const META_DIR: u8 = 4;

#[derive(Clone, Copy, Default)]
struct Meta {
    seq: u16,
    bits: u8,
}

struct Built {
    entry: FsEntry,
    content: Content,
    in_use: bool,
    parent_index: u64,
    parent_seq: u16,
}

pub(crate) struct Output {
    pub entries: Vec<FsEntry>,
    pub contents: Vec<Content>,
    pub label: Option<String>,
}

#[derive(Default)]
struct Counters {
    unreadable: usize,
    repaired: usize,
    run_errors: usize,
    encrypted: usize,
    tail_records: u64,
}

pub(crate) fn enumerate(
    src: &dyn BlockSource,
    g: &Geometry,
    plan: &MftPlan,
    notes: &mut Vec<String>,
) -> Output {
    let mft = &plan.mft;
    let rs = mft.record_size;
    let cs = mft.cluster_size;
    let volume_len = src.len();
    let total = (mft.map.total_clusters().saturating_mul(cs) / rs as u64).min(MAX_RECORDS);
    let chunk_records = (SCAN_CHUNK_BYTES / rs).max(1) as u64;
    let mut buf = vec![0u8; chunk_records as usize * rs];

    let mut meta: Vec<Meta> = Vec::new();
    let mut built: Vec<Built> = Vec::new();
    let mut pending: Vec<Facts> = Vec::new();
    let mut label: Option<String> = None;
    let mut c = Counters::default();
    let mut streak = 0u32;

    'scan: for base in (0..total).step_by(chunk_records as usize) {
        let n = chunk_records.min(total - base) as usize;
        mft.map
            .read_at(src, cs, base * rs as u64, &mut buf[..n * rs]);
        for i in 0..n {
            let idx = base + i as u64;
            let in_tail = plan.probe_tail && idx >= plan.known_records;
            let raw = &mut buf[i * rs..(i + 1) * rs];
            let header = match load_record(raw) {
                Ok(h) if !in_tail || h.recno == Some(idx as u32) => Some(h),
                Ok(_) => None,
                Err(RecordError::Blank) => None,
                Err(RecordError::Damaged(_)) => {
                    if !in_tail {
                        c.unreadable += 1;
                    }
                    None
                }
            };
            let attrs = header
                .as_ref()
                .and_then(|h| match walk_attrs(raw, h.attrs_off) {
                    Ok(a) => Some(a),
                    Err(_) => {
                        if !in_tail {
                            c.unreadable += 1;
                        }
                        None
                    }
                });
            let (Some(h), Some(attrs)) = (header, attrs) else {
                meta.push(Meta::default());
                if in_tail {
                    streak += 1;
                    if streak >= PROBE_GIVE_UP {
                        break 'scan;
                    }
                }
                continue;
            };
            streak = 0;
            if in_tail {
                c.tail_records += 1;
            }
            if h.fixup_mismatches > 0 {
                c.repaired += 1;
            }
            let mut bits = META_VALID;
            if h.in_use() {
                bits |= META_IN_USE;
            }
            if h.is_dir() {
                bits |= META_DIR;
            }
            meta.push(Meta { seq: h.seq, bits });
            if h.base_ref != 0 {
                continue;
            }
            let mut facts = Facts::new(idx, &h);
            facts.absorb(idx, &attrs, true);
            if idx == 3 {
                label = facts.label.take();
            }
            if idx <= LAST_RESERVED_RECORD {
                continue;
            }
            if facts.has_list() {
                pending.push(facts);
            } else {
                push_built(&mut built, facts, volume_len, cs, &mut c);
            }
        }
    }

    for mut facts in pending {
        facts.resolve_list(mft, src);
        push_built(&mut built, facts, volume_len, cs, &mut c);
    }

    if label.is_none() {
        label = mirror_label(src, g);
    }
    if c.tail_records > 0 {
        notes.push(format!(
            "{} MFT records found beyond the extent recorded in $MFT/$MFTMirr",
            c.tail_records
        ));
    }
    if c.unreadable > 0 {
        notes.push(format!("{} MFT records unreadable", c.unreadable));
    }
    if c.repaired > 0 {
        notes.push(format!(
            "{} MFT records had damaged update-sequence markers but were parsed anyway",
            c.repaired
        ));
    }
    if c.run_errors > 0 {
        notes.push(format!(
            "{} files have damaged or incomplete data-run lists; their content may be truncated or zero-filled",
            c.run_errors
        ));
    }
    if c.encrypted > 0 {
        notes.push(format!(
            "{} files are EFS-encrypted and cannot be recovered",
            c.encrypted
        ));
    }

    let assembled = assemble(built, &meta);
    if assembled.orphans > 0 {
        notes.push(format!(
            "{} entries are orphaned (parent directory missing, reused or part of a loop)",
            assembled.orphans
        ));
    }
    Output {
        entries: assembled.entries,
        contents: assembled.contents,
        label,
    }
}

fn mirror_label(src: &dyn BlockSource, g: &Geometry) -> Option<String> {
    let rs = u64::from(g.record_size);
    let mut buf = vec![0u8; g.record_size as usize];
    crate::util::read_zero_fill(src, g.mftmirr_offset?.checked_add(3 * rs)?, &mut buf);
    let h = load_record(&mut buf).ok()?;
    let attrs = walk_attrs(&buf, h.attrs_off).ok()?;
    let mut f = Facts::new(3, &h);
    f.absorb(3, &attrs, true);
    f.label
}

fn push_built(out: &mut Vec<Built>, f: Facts, volume_len: u64, cs: u64, c: &mut Counters) {
    let in_use = f.in_use();
    let is_dir = f.is_dir();
    let name = match f.name.clone() {
        Some(n) => n,
        None if in_use && (is_dir || f.head.is_some()) => NameFact {
            parent_ref: u64::MAX,
            rank: 0,
            name: format!("_unnamed_{}", f.index),
            created: None,
            modified: None,
        },
        None => return,
    };
    let (content, extents, incomplete) = f.content(volume_len, cs);
    if incomplete || f.run_errors > 0 {
        c.run_errors += 1;
    }
    if content.encrypted {
        c.encrypted += 1;
    }
    out.push(Built {
        entry: FsEntry {
            id: f.index,
            parent: None,
            name: name.name,
            is_dir,
            size: content.size,
            modified: f.si_modified.or(name.modified),
            created: f.si_created.or(name.created),
            state: if in_use {
                EntryState::Active
            } else {
                EntryState::Deleted
            },
            extents,
            location_uncertain: false,
        },
        content,
        in_use,
        parent_index: ref_index(name.parent_ref),
        parent_seq: ref_seq(name.parent_ref),
    });
}

struct Assembled {
    entries: Vec<FsEntry>,
    contents: Vec<Content>,
    orphans: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Root,
    Hidden,
    Parent(usize),
    Lost,
}

/// A parent reference is valid when the sequence numbers agree. A freed record's
/// sequence number is bumped, so a deleted parent may be exactly one ahead.
fn parent_seq_matches(ref_seq: u16, m: Meta) -> bool {
    ref_seq == 0
        || ref_seq == m.seq
        || (m.bits & META_IN_USE == 0 && ref_seq.wrapping_add(1) == m.seq)
}

fn assemble(mut built: Vec<Built>, meta: &[Meta]) -> Assembled {
    built.sort_by_key(|b| b.entry.id);
    let n = built.len();

    let mut links: Vec<Link> = Vec::with_capacity(n);
    for b in &built {
        let p = b.parent_index;
        let link = if p == ROOT_RECORD {
            Link::Root
        } else if p <= LAST_RESERVED_RECORD {
            Link::Hidden
        } else if p == b.entry.id {
            Link::Lost
        } else {
            let parent_ok = meta.get(p as usize).is_some_and(|m| {
                m.bits & META_VALID != 0
                    && m.bits & META_DIR != 0
                    && parent_seq_matches(b.parent_seq, *m)
            });
            match built.binary_search_by_key(&p, |x| x.entry.id) {
                Ok(j) if parent_ok => Link::Parent(j),
                _ => Link::Lost,
            }
        };
        links.push(link);
    }

    let mut cycle_victims = 0usize;
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut cur = Some(start);
        while let Some(c) = cur {
            if state[c] == 2 {
                break;
            }
            if state[c] == 1 {
                if let Some(at) = path.iter().position(|&x| x == c) {
                    for &x in &path[at..] {
                        links[x] = Link::Lost;
                        cycle_victims += 1;
                    }
                }
                break;
            }
            state[c] = 1;
            path.push(c);
            cur = match links[c] {
                Link::Parent(j) => Some(j),
                _ => None,
            };
        }
        for x in path {
            state[x] = 2;
        }
    }

    let own_hidden = |i: usize| {
        links[i] == Link::Hidden
            || (links[i] == Link::Root
                && ROOT_METADATA_NAMES
                    .iter()
                    .any(|m| built[i].entry.name.eq_ignore_ascii_case(m)))
    };
    let mut hidden: Vec<Option<bool>> = vec![None; n];
    for start in 0..n {
        let mut chain = Vec::new();
        let mut cur = Some(start);
        let mut inherited = false;
        while let Some(c) = cur {
            if let Some(h) = hidden[c] {
                inherited = h;
                break;
            }
            chain.push(c);
            cur = match links[c] {
                Link::Parent(j) => Some(j),
                _ => None,
            };
        }
        for &c in chain.iter().rev() {
            inherited = inherited || own_hidden(c);
            hidden[c] = Some(inherited);
        }
    }

    let mut entries = Vec::with_capacity(n);
    let mut contents = Vec::with_capacity(n);
    let mut orphans = cycle_victims;
    let ids: Vec<u64> = built.iter().map(|b| b.entry.id).collect();
    for (i, b) in built.into_iter().enumerate() {
        if hidden[i] == Some(true) {
            continue;
        }
        let mut e = b.entry;
        match links[i] {
            Link::Parent(j) => e.parent = Some(ids[j]),
            Link::Root => {}
            Link::Hidden | Link::Lost => {
                if b.in_use {
                    e.state = EntryState::Orphaned;
                    orphans += 1;
                }
            }
        }
        entries.push(e);
        contents.push(b.content);
    }
    Assembled {
        entries,
        contents,
        orphans,
    }
}
