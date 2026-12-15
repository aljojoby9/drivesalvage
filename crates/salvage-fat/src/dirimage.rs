//! A directory's bytes gathered from (possibly scattered) extents.

use crate::util::{read_zero_fill, STREAM_CHUNK};
use salvage_io::{BlockSource, Extent, Result};

pub(crate) struct DirImage {
    pub data: Vec<u8>,
    /// `(position in data, volume offset)` for the start of each extent read.
    segments: Vec<(usize, u64)>,
}

impl DirImage {
    /// Reads until `cap` bytes or the first end-of-directory marker (a slot whose first
    /// byte is zero), so a huge, mostly empty directory costs only what it uses.
    pub fn read(src: &dyn BlockSource, extents: &[Extent], cap: usize) -> Result<Self> {
        let mut data: Vec<u8> = Vec::new();
        let mut segments = Vec::with_capacity(extents.len());
        let mut scanned = 0usize;
        'outer: for ext in extents {
            segments.push((data.len(), ext.offset));
            let mut pos = ext.offset;
            let mut left = ext.len.min((cap - data.len()) as u64);
            while left > 0 {
                let n = left.min(STREAM_CHUNK as u64) as usize;
                let start = data.len();
                data.resize(start + n, 0);
                read_zero_fill(src, pos, &mut data[start..])?;
                pos += n as u64;
                left -= n as u64;
                while scanned + 32 <= data.len() {
                    if data[scanned] == 0 {
                        data.truncate(scanned);
                        break 'outer;
                    }
                    scanned += 32;
                }
            }
            if data.len() >= cap {
                break;
            }
        }
        Ok(Self { data, segments })
    }

    /// Volume offset of the byte at `index` in the directory data.
    pub fn offset_of(&self, index: usize) -> u64 {
        let seg = self
            .segments
            .partition_point(|&(start, _)| start <= index)
            .saturating_sub(1);
        match self.segments.get(seg) {
            Some(&(start, offset)) => offset + (index - start) as u64,
            None => index as u64,
        }
    }
}
