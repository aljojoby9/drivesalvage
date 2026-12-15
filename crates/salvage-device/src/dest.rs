//! Destination safety: never write recovered data to the disk being recovered, or to a
//! disk that cannot hold it.

use crate::platform;
use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError};
use std::path::{Path, PathBuf};

/// The destination may not exist yet; OS queries need a path that does.
fn nearest_existing(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)
        .map_err(|e| SalvageError::Other(format!("cannot resolve {}: {e}", path.display())))?;
    absolute
        .ancestors()
        .find(|p| p.exists())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            SalvageError::Other(format!(
                "no existing parent directory for {}",
                path.display()
            ))
        })
}

pub fn free_space(path: &Path) -> Result<u64> {
    platform::free_space(&nearest_existing(path)?)
}

pub fn check_destination(
    dest: &Path,
    device: Option<&DeviceInfo>,
    required_bytes: u64,
) -> Result<()> {
    let existing = nearest_existing(dest)?;
    if let Some(dev) = device {
        let disks = platform::disks_hosting(&existing).map_err(|e| {
            SalvageError::Unsafe(format!(
                "cannot determine which physical disk {} is on ({e}); refusing to write there in case it is the damaged device {}",
                dest.display(),
                dev.path
            ))
        })?;
        if disks.is_empty() {
            return Err(SalvageError::Unsafe(format!(
                "the OS did not report a physical disk for {}; refusing to write there",
                dest.display()
            )));
        }
        if disks.iter().any(|d| d == &dev.id) {
            return Err(SalvageError::Unsafe(format!(
                "{} is on the device being recovered ({}); choose a destination on a different disk",
                dest.display(),
                dev.path
            )));
        }
    }
    let free = platform::free_space(&existing)?;
    if free < required_bytes {
        return Err(SalvageError::Unsafe(format!(
            "not enough free space at {}: {free} bytes available, {required_bytes} needed",
            dest.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_ancestor_of_new_path() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a").join("b").join("file.img");
        assert_eq!(nearest_existing(&deep).unwrap(), dir.path());
    }

    #[cfg(windows)]
    #[test]
    fn real_volume_queries_work() {
        let dir = tempfile::tempdir().unwrap();
        let free = free_space(&dir.path().join("new.img")).unwrap();
        assert!(free > 0);
        let disks = platform::disks_hosting(dir.path()).unwrap();
        assert!(!disks.is_empty(), "temp dir should live on a physical disk");
        let other = DeviceInfo {
            path: r"\\.\PhysicalDrive999".into(),
            id: "999".into(),
            model: "x".into(),
            size: 1,
            sector_size: 512,
            removable: true,
            bus: "USB".into(),
            is_system: false,
            mount_points: vec![],
        };
        check_destination(dir.path(), Some(&other), 1).unwrap();
        let same = DeviceInfo {
            id: disks[0].clone(),
            ..other.clone()
        };
        assert!(matches!(
            check_destination(dir.path(), Some(&same), 1),
            Err(SalvageError::Unsafe(_))
        ));
        assert!(matches!(
            check_destination(dir.path(), None, u64::MAX),
            Err(SalvageError::Unsafe(_))
        ));
    }
}
