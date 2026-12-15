//! On-disk map file: JSON describing which byte ranges of the image are trustworthy.

use crate::regions::{Region, RegionMap, State};
use salvage_io::{ByteRange, Result, SalvageError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAP_VERSION: u32 = 1;

/// `<image>.map`, next to the image.
pub fn map_path_for(image_path: &Path) -> PathBuf {
    let mut name = image_path.as_os_str().to_owned();
    name.push(".map");
    PathBuf::from(name)
}

/// Summary of a map file for callers that only need to know what is unreadable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMap {
    pub total: u64,
    pub bad_ranges: Vec<ByteRange>,
    /// Ranges never read because imaging stopped early. Zero-filled in the image, so
    /// data there is as untrustworthy as data on bad sectors.
    pub pending_ranges: Vec<ByteRange>,
    /// True when no byte is still pending (bad bytes are allowed).
    pub complete: bool,
}

#[derive(Serialize, Deserialize)]
struct MapFile {
    version: u32,
    total: u64,
    source: String,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    start: u64,
    len: u64,
    state: EntryState,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum EntryState {
    Finished,
    Pending,
    Bad,
}

pub(crate) struct LoadedMap {
    pub total: u64,
    pub source: String,
    pub regions: RegionMap,
}

fn read_map_file(map_path: &Path) -> Result<MapFile> {
    let text = fs::read_to_string(map_path).map_err(|e| {
        SalvageError::Other(format!("cannot read map file {}: {e}", map_path.display()))
    })?;
    let file: MapFile = serde_json::from_str(&text).map_err(|e| {
        SalvageError::Corrupt(format!("map file {} is not valid: {e}", map_path.display()))
    })?;
    if file.version != MAP_VERSION {
        return Err(SalvageError::Other(format!(
            "map file {} has unsupported version {} (expected {MAP_VERSION})",
            map_path.display(),
            file.version
        )));
    }
    Ok(file)
}

/// Gaps in the file are treated as pending; overlaps or out-of-range entries are corrupt.
fn to_regions(file: &MapFile, map_path: &Path) -> Result<RegionMap> {
    let corrupt =
        |why: &str| SalvageError::Corrupt(format!("map file {}: {why}", map_path.display()));
    let mut regions = RegionMap::new(file.total);
    let mut cursor = 0u64;
    for e in &file.entries {
        let end = e
            .start
            .checked_add(e.len)
            .ok_or_else(|| corrupt("entry range overflows"))?;
        if e.start < cursor {
            return Err(corrupt("entries are unsorted or overlap"));
        }
        if end > file.total {
            return Err(corrupt("entry extends past the total size"));
        }
        cursor = end;
        let state = match e.state {
            EntryState::Finished => State::Finished,
            EntryState::Bad => State::Bad,
            EntryState::Pending => continue,
        };
        regions.set(e.start, e.len, state);
    }
    Ok(regions)
}

pub(crate) fn load_regions(map_path: &Path) -> Result<LoadedMap> {
    let file = read_map_file(map_path)?;
    let regions = to_regions(&file, map_path)?;
    Ok(LoadedMap {
        total: file.total,
        source: file.source,
        regions,
    })
}

pub fn load_map(map_path: &Path) -> Result<ImageMap> {
    let loaded = load_regions(map_path)?;
    Ok(ImageMap {
        total: loaded.total,
        bad_ranges: loaded.regions.bad_ranges(),
        pending_ranges: loaded.regions.unresolved_ranges(),
        complete: loaded.regions.bytes_unresolved() == 0,
    })
}

/// Writes to a temp file then renames, so a crash never leaves a truncated map.
pub(crate) fn save_regions(map_path: &Path, source: &str, regions: &RegionMap) -> Result<()> {
    let entries = regions
        .regions()
        .iter()
        .map(|&Region { start, len, state }| Entry {
            start,
            len,
            state: match state {
                State::Finished => EntryState::Finished,
                State::Bad => EntryState::Bad,
                State::Untried | State::Failed => EntryState::Pending,
            },
        })
        .collect();
    let file = MapFile {
        version: MAP_VERSION,
        total: regions.total(),
        source: source.to_owned(),
        entries,
    };
    let json = serde_json::to_vec(&file)
        .map_err(|e| SalvageError::Other(format!("cannot serialise map: {e}")))?;

    let mut tmp_name = map_path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let write = || -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        fs::rename(&tmp, map_path)
    };
    write().map_err(|e| {
        SalvageError::Other(format!("cannot save map file {}: {e}", map_path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_path_appends_suffix() {
        assert_eq!(
            map_path_for(Path::new("/x/disk.img")),
            PathBuf::from("/x/disk.img.map")
        );
    }

    #[test]
    fn round_trips_and_summarises() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.map");
        let mut r = RegionMap::new(100);
        r.set(0, 40, State::Finished);
        r.set(40, 10, State::Bad);
        r.set(50, 10, State::Failed);
        save_regions(&path, "src", &r).unwrap();
        let loaded = load_regions(&path).unwrap();
        assert_eq!(loaded.source, "src");
        assert_eq!(loaded.regions.bytes_in(State::Finished), 40);
        assert_eq!(loaded.regions.bytes_in(State::Untried), 50);
        let summary = load_map(&path).unwrap();
        assert_eq!(summary.bad_ranges, vec![ByteRange { start: 40, len: 10 }]);
        assert!(!summary.complete);
    }

    #[test]
    fn rejects_overlapping_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.map");
        fs::write(
            &path,
            r#"{"version":1,"total":100,"source":"s","entries":[
            {"start":0,"len":60,"state":"finished"},{"start":50,"len":10,"state":"bad"}]}"#,
        )
        .unwrap();
        assert!(matches!(load_map(&path), Err(SalvageError::Corrupt(_))));
        fs::write(&path, "not json").unwrap();
        assert!(matches!(load_map(&path), Err(SalvageError::Corrupt(_))));
    }
}
