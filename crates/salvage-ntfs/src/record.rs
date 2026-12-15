//! MFT record header validation, update-sequence (fixup) handling and attribute walking.

use crate::util::{u16_at, u32_at, u64_at};

pub(crate) const SECTOR: usize = 512;
pub(crate) const FLAG_IN_USE: u16 = 0x0001;
pub(crate) const FLAG_DIR: u16 = 0x0002;

pub(crate) const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub(crate) const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub(crate) const ATTR_FILE_NAME: u32 = 0x30;
pub(crate) const ATTR_VOLUME_NAME: u32 = 0x60;
pub(crate) const ATTR_INDEX_ROOT: u32 = 0x90;
pub(crate) const ATTR_DATA: u32 = 0x80;
pub(crate) const ATTR_EFS: u32 = 0x100;
const ATTR_END: u32 = 0xFFFF_FFFF;
const MAX_ATTRS_PER_RECORD: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecHeader {
    pub seq: u16,
    pub flags: u16,
    pub base_ref: u64,
    pub attrs_off: usize,
    /// Number of sector-end markers that did not match the update sequence number.
    pub fixup_mismatches: usize,
    /// Record number stored in the header (NTFS 3.1+ only).
    pub recno: Option<u32>,
}

impl RecHeader {
    pub fn in_use(&self) -> bool {
        self.flags & FLAG_IN_USE != 0
    }
    pub fn is_dir(&self) -> bool {
        self.flags & FLAG_DIR != 0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecordError {
    /// Signature bytes are all zero: an unused slot, not damage.
    Blank,
    Damaged(&'static str),
}

/// Validates the header and applies the fixups to `raw` in place. Call once per buffer.
///
/// A sector whose end marker does not match the update sequence number is left
/// untouched and counted in `fixup_mismatches`; the caller decides (via attribute
/// walking) whether the record is still structurally sound.
pub(crate) fn load_record(raw: &mut [u8]) -> Result<RecHeader, RecordError> {
    let rs = raw.len();
    if rs < SECTOR || !rs.is_multiple_of(SECTOR) {
        return Err(RecordError::Damaged("bad record size"));
    }
    if raw[..4] == [0, 0, 0, 0] {
        return Err(RecordError::Blank);
    }
    if &raw[..4] != b"FILE" {
        return Err(RecordError::Damaged("bad signature"));
    }
    let damaged = RecordError::Damaged;
    let usa_off = usize::from(u16_at(raw, 4).ok_or(damaged("short"))?);
    let usa_cnt = usize::from(u16_at(raw, 6).ok_or(damaged("short"))?);
    let sectors = rs / SECTOR;
    if usa_cnt != sectors + 1
        || usa_off < 0x2A
        || usa_off % 2 != 0
        || usa_off + usa_cnt * 2 > SECTOR
    {
        return Err(damaged("bad update sequence array"));
    }
    let usn = [raw[usa_off], raw[usa_off + 1]];
    let mut mismatches = 0;
    for i in 0..sectors {
        let end = (i + 1) * SECTOR - 2;
        let slot = usa_off + 2 * (i + 1);
        if raw[end..end + 2] == usn {
            raw[end] = raw[slot];
            raw[end + 1] = raw[slot + 1];
        } else {
            mismatches += 1;
        }
    }
    let attrs_off = usize::from(u16_at(raw, 0x14).ok_or(damaged("short"))?);
    if attrs_off < 0x2A || attrs_off % 2 != 0 || attrs_off + 8 > rs {
        return Err(damaged("bad attribute offset"));
    }
    let bytes_used = u32_at(raw, 0x18).ok_or(damaged("short"))? as usize;
    if bytes_used > rs || bytes_used < attrs_off + 4 {
        return Err(damaged("bad used size"));
    }
    Ok(RecHeader {
        seq: u16_at(raw, 0x10).unwrap_or(0),
        flags: u16_at(raw, 0x16).unwrap_or(0),
        base_ref: u64_at(raw, 0x20).unwrap_or(0),
        attrs_off,
        fixup_mismatches: mismatches,
        recno: if usa_off >= 0x30 {
            u32_at(raw, 0x2C)
        } else {
            None
        },
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Attr<'a> {
    pub type_code: u32,
    /// Attribute name as raw UTF-16LE bytes.
    pub name: &'a [u8],
    pub flags: u16,
    pub body: AttrBody<'a>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum AttrBody<'a> {
    Resident {
        /// Offset of the value within the record buffer.
        offset: usize,
        value: &'a [u8],
    },
    NonResident {
        lowest_vcn: u64,
        mapping: &'a [u8],
        comp_unit: u16,
        alloc: u64,
        real: u64,
        init: u64,
    },
}

/// Walks the attribute chain. Any structural inconsistency rejects the whole record:
/// attributes recovered from a record whose chain is broken cannot be trusted.
pub(crate) fn walk_attrs(buf: &[u8], start: usize) -> Result<Vec<Attr<'_>>, &'static str> {
    let mut attrs = Vec::with_capacity(6);
    let mut off = start;
    loop {
        let type_code = u32_at(buf, off).ok_or("attribute chain overruns record")?;
        if type_code == ATTR_END {
            return Ok(attrs);
        }
        if type_code % 0x10 != 0 || type_code == 0 || type_code > 0x1000 {
            return Err("invalid attribute type");
        }
        if attrs.len() >= MAX_ATTRS_PER_RECORD {
            return Err("too many attributes");
        }
        let len = u32_at(buf, off + 4).ok_or("attribute chain overruns record")? as usize;
        if len < 0x18 || !len.is_multiple_of(8) || off + len > buf.len() {
            return Err("invalid attribute length");
        }
        let a = &buf[off..off + len];
        let non_resident = a[8] != 0;
        let name_len = usize::from(a[9]);
        let name_off = usize::from(u16_at(a, 10).unwrap_or(0));
        let flags = u16_at(a, 12).unwrap_or(0);
        let name = if name_len == 0 {
            &a[0..0]
        } else {
            a.get(name_off..name_off + name_len * 2)
                .ok_or("attribute name out of bounds")?
        };
        let body = if non_resident {
            if len < 0x40 {
                return Err("non-resident attribute too short");
            }
            let map_off = usize::from(u16_at(a, 32).unwrap_or(0));
            if map_off < 0x40 || map_off > len {
                return Err("bad mapping pairs offset");
            }
            AttrBody::NonResident {
                lowest_vcn: u64_at(a, 16).unwrap_or(0),
                mapping: &a[map_off..],
                comp_unit: u16_at(a, 34).unwrap_or(0),
                alloc: u64_at(a, 40).unwrap_or(0),
                real: u64_at(a, 48).unwrap_or(0),
                init: u64_at(a, 56).unwrap_or(0),
            }
        } else {
            let vlen = u32_at(a, 16).unwrap_or(0) as usize;
            let voff = usize::from(u16_at(a, 20).unwrap_or(0));
            let value = a
                .get(voff..voff.checked_add(vlen).ok_or("bad value length")?)
                .ok_or("resident value out of bounds")?;
            AttrBody::Resident {
                offset: off + voff,
                value,
            }
        };
        attrs.push(Attr {
            type_code,
            name,
            flags,
            body,
        });
        off += len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_record(rs: usize) -> Vec<u8> {
        let mut r = vec![0u8; rs];
        r[..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&((rs / 512 + 1) as u16).to_le_bytes());
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
        r[0x18..0x1C].copy_from_slice(&0x40u32.to_le_bytes());
        r[0x38..0x3C].copy_from_slice(&ATTR_END.to_le_bytes());
        r
    }

    #[test]
    fn applies_fixups() {
        let mut r = blank_record(1024);
        r[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        r[0x32..0x34].copy_from_slice(&[1, 2]);
        r[0x34..0x36].copy_from_slice(&[3, 4]);
        r[510..512].copy_from_slice(&[0xAB, 0xCD]);
        r[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
        let h = load_record(&mut r).unwrap();
        assert_eq!(h.fixup_mismatches, 0);
        assert_eq!(&r[510..512], &[1, 2]);
        assert_eq!(&r[1022..1024], &[3, 4]);
        assert!(h.in_use());
    }

    #[test]
    fn counts_fixup_mismatch_without_failing() {
        let mut r = blank_record(1024);
        r[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        r[510..512].copy_from_slice(&[0xAB, 0xCD]);
        r[1022..1024].copy_from_slice(&[9, 9]);
        let h = load_record(&mut r).unwrap();
        assert_eq!(h.fixup_mismatches, 1);
    }

    #[test]
    fn blank_and_garbage() {
        assert_eq!(load_record(&mut vec![0u8; 1024]), Err(RecordError::Blank));
        let mut g = vec![0x5Au8; 1024];
        assert!(matches!(load_record(&mut g), Err(RecordError::Damaged(_))));
        let mut r = blank_record(1024);
        r[6..8].copy_from_slice(&200u16.to_le_bytes());
        assert!(matches!(load_record(&mut r), Err(RecordError::Damaged(_))));
        assert!(matches!(
            load_record(&mut [0u8; 100]),
            Err(RecordError::Damaged(_))
        ));
    }

    #[test]
    fn walk_rejects_overrun() {
        let mut r = blank_record(1024);
        r[0x38..0x3C].copy_from_slice(&0x10u32.to_le_bytes());
        r[0x3C..0x40].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
        assert!(walk_attrs(&r, 0x38).is_err());
        let mut r = blank_record(1024);
        r[0x38..0x3C].copy_from_slice(&0x77u32.to_le_bytes());
        assert!(walk_attrs(&r, 0x38).is_err());
    }
}
