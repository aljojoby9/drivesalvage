//! DriveSalvage orchestration layer: the only API the GUI and CLI use.
//!
//! Workflow: list devices -> (optional) image device -> open session on device or image
//! -> scan -> browse -> recover selected files to another disk -> (optional) repair device.
//!
//! Safety invariant: nothing reachable from this crate writes to a source device except
//! [`repair_device`], which requires a [`RepairAuthorization`] that can only be obtained
//! after a recovery or a complete image exists.

mod recover;
mod session;

pub use recover::{
    carved_label, carved_name, Doubt, FileStatus, RecoverOptions, RecoveredFile, RecoveryProgress,
    RecoveryReport, REPORT_JSON,
};
pub use session::{
    FileRef, MountedVolume, ScanOptions, ScanPhase, ScanUpdate, Session, SourceInfo, Totals,
    TreeNode,
};

pub use salvage_device::map_path_for;
pub use salvage_io::model::*;
pub use salvage_io::{
    BadSectorMap, ByteRange, CancelToken, EntryId, EntryState, FsEntry, FsKind, SalvageError,
};

pub type Result<T> = std::result::Result<T, SalvageError>;

use std::path::Path;

/// Lists physical storage devices. Does not require administrator rights.
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    backend::list_devices()
}

/// A cheap value that changes when drives are connected or removed; safe to poll.
pub fn device_signature() -> u64 {
    backend::device_signature()
}

/// True when the process can open raw devices (Windows: elevated; macOS: authopen is used,
/// so this reports whether the user will be prompted).
pub fn has_raw_access() -> bool {
    backend::has_raw_access()
}

/// Copies every readable sector of `device` into `image_path`, recording unreadable ranges
/// in a `.map` file next to it. Resumes automatically if the map already exists.
/// The destination is validated with [`check_destination`] first.
pub fn create_image(
    device: &DeviceInfo,
    image_path: &Path,
    opts: &ImagingOptions,
    progress: &mut dyn FnMut(&ImagingProgress),
    cancel: &CancelToken,
) -> Result<ImagingReport> {
    backend::create_image(device, image_path, opts, progress, cancel)
}

/// Refuses destinations located on `device` and destinations without `required_bytes` free.
pub fn check_destination(
    dest: &Path,
    device: Option<&DeviceInfo>,
    required_bytes: u64,
) -> Result<()> {
    backend::check_destination(dest, device, required_bytes)
}

/// Proof that the user's data was secured before any write to the device is allowed.
#[derive(Debug, Clone)]
pub struct RepairAuthorization {
    device_id: String,
}

impl RepairAuthorization {
    /// Granted after a recovery run from this device (or its image) completed.
    pub fn from_recovery(device: &DeviceInfo, report: &RecoveryReport) -> Result<Self> {
        let recovered = report.intact + report.damaged;
        Self::check_recovery(
            device,
            report.completed,
            recovered,
            report.source_device.as_ref(),
        )
    }

    /// Granted after a complete image of this device exists.
    pub fn from_image(device: &DeviceInfo, report: &ImagingReport) -> Result<Self> {
        if !report.complete || report.total != device.size {
            return Err(SalvageError::Unsafe(
                "image of this device is not complete".into(),
            ));
        }
        if report.rescued == 0 {
            return Err(nothing_rescued());
        }
        Ok(Self {
            device_id: device.id.clone(),
        })
    }

    /// Like [`Self::from_image`], for an image made in an earlier run: the image's `.map`
    /// file must show that every sector was attempted.
    pub fn from_image_file(device: &DeviceInfo, image_path: &Path) -> Result<Self> {
        let map_path = salvage_device::map_path_for(image_path);
        if !map_path.is_file() {
            return Err(SalvageError::Unsafe(format!(
                "{} has no {} next to it, so it was not made by DriveSalvage",
                image_path.display(),
                map_path.display()
            )));
        }
        let map = salvage_device::load_map(&map_path)?;
        let image_len = std::fs::metadata(image_path)
            .map_err(|e| SalvageError::Other(format!("cannot read {}: {e}", image_path.display())))?
            .len();
        if map.total != device.size || image_len != device.size {
            return Err(SalvageError::Unsafe(format!(
                "{} is not an image of this device ({} bytes, the device has {})",
                image_path.display(),
                map.total,
                device.size
            )));
        }
        if !map.complete {
            return Err(SalvageError::Unsafe(
                "the image is unfinished; resume it until it completes".into(),
            ));
        }
        if map.bad_ranges.iter().map(|r| r.len).sum::<u64>() >= map.total {
            return Err(nothing_rescued());
        }
        Ok(Self {
            device_id: device.id.clone(),
        })
    }

    /// Like [`Self::from_recovery`], for a recovery folder written in an earlier run.
    pub fn from_recovery_folder(device: &DeviceInfo, folder: &Path) -> Result<Self> {
        // Only the fields needed for the decision; the rest of the report is not parsed.
        #[derive(serde::Deserialize)]
        struct Proof {
            completed: bool,
            #[serde(default)]
            intact: u64,
            #[serde(default)]
            damaged: u64,
            source_device: Option<DeviceInfo>,
        }
        let path = folder.join(REPORT_JSON);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            SalvageError::Unsafe(format!(
                "cannot read recovery report {}: {e}",
                path.display()
            ))
        })?;
        let proof: Proof = serde_json::from_str(&text).map_err(|e| {
            SalvageError::Unsafe(format!(
                "{} is not a DriveSalvage report: {e}",
                path.display()
            ))
        })?;
        Self::check_recovery(
            device,
            proof.completed,
            proof.intact + proof.damaged,
            proof.source_device.as_ref(),
        )
    }

    fn check_recovery(
        device: &DeviceInfo,
        completed: bool,
        recovered: u64,
        source: Option<&DeviceInfo>,
    ) -> Result<Self> {
        if recovered == 0 {
            return Err(SalvageError::Unsafe(
                "that recovery did not save a single file".into(),
            ));
        }
        if !completed {
            return Err(SalvageError::Unsafe("recovery did not complete".into()));
        }
        let same = source.is_some_and(|s| {
            s.id == device.id && s.size == device.size && s.model.trim() == device.model.trim()
        });
        if !same {
            return Err(SalvageError::Unsafe(
                "that recovery was not made from this device".into(),
            ));
        }
        Ok(Self {
            device_id: device.id.clone(),
        })
    }
}

fn nothing_rescued() -> SalvageError {
    SalvageError::Unsafe("nothing on this device could be read, so the image holds no data".into())
}

/// Describes exactly which commands a repair would run, for display before confirmation.
pub fn plan_repair(device: &DeviceInfo, action: &RepairAction) -> Result<Vec<RepairStep>> {
    backend::plan_repair(device, action)
}

/// The only operation in DriveSalvage that writes to a source device.
pub fn repair_device(
    device: &DeviceInfo,
    action: &RepairAction,
    auth: &RepairAuthorization,
    log: &mut dyn FnMut(&str),
) -> Result<RepairOutcome> {
    if auth.device_id != device.id {
        return Err(SalvageError::Unsafe(
            "authorization belongs to a different device".into(),
        ));
    }
    if device.is_system {
        return Err(SalvageError::Unsafe(
            "refusing to modify the system disk".into(),
        ));
    }
    backend::repair_device(device, action, log)
}

mod backend {
    use super::*;
    pub use salvage_device::{
        check_destination, create_image as image_source, device_signature, has_raw_access,
        list_devices, plan_repair, repair_device,
    };

    pub fn create_image(
        device: &DeviceInfo,
        image_path: &Path,
        opts: &ImagingOptions,
        progress: &mut dyn FnMut(&ImagingProgress),
        cancel: &CancelToken,
    ) -> Result<ImagingReport> {
        let parent = image_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let resuming = salvage_device::map_path_for(image_path).exists();
        let needed = if resuming { 0 } else { device.size };
        check_destination(parent, Some(device), needed)?;
        let source = salvage_device::open_device(device)?;
        image_source(source.as_ref(), image_path, opts, progress, cancel)
    }
}

#[cfg(test)]
mod authorization_tests {
    use super::*;
    use std::fs;

    const SIZE: u64 = 64 * 1024;

    fn device(id: &str) -> DeviceInfo {
        DeviceInfo {
            path: format!("/dev/{id}"),
            id: id.into(),
            model: "Test Stick".into(),
            size: SIZE,
            sector_size: 512,
            removable: true,
            bus: "USB".into(),
            is_system: false,
            mount_points: vec![],
        }
    }

    fn write_image(dir: &Path, map_entries: &str) -> std::path::PathBuf {
        let image = dir.join("disk.img");
        fs::write(&image, vec![0u8; SIZE as usize]).unwrap();
        let map = format!(
            r#"{{"version":1,"total":{SIZE},"source":"/dev/disk9","entries":[{map_entries}]}}"#
        );
        fs::write(salvage_device::map_path_for(&image), map).unwrap();
        image
    }

    #[test]
    fn complete_image_authorizes_only_a_device_of_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let image = write_image(
            dir.path(),
            &format!(r#"{{"start":0,"len":{SIZE},"state":"finished"}}"#),
        );
        assert!(RepairAuthorization::from_image_file(&device("disk9"), &image).is_ok());
        let mut bigger = device("disk9");
        bigger.size *= 2;
        assert!(RepairAuthorization::from_image_file(&bigger, &image).is_err());
    }

    #[test]
    fn unfinished_image_or_missing_map_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let half = SIZE / 2;
        let image = write_image(
            dir.path(),
            &format!(
                r#"{{"start":0,"len":{half},"state":"finished"}},{{"start":{half},"len":{half},"state":"pending"}}"#
            ),
        );
        assert!(RepairAuthorization::from_image_file(&device("disk9"), &image).is_err());
        let unreadable = tempfile::tempdir().unwrap();
        let blank = write_image(
            unreadable.path(),
            &format!(r#"{{"start":0,"len":{SIZE},"state":"bad"}}"#),
        );
        assert!(RepairAuthorization::from_image_file(&device("disk9"), &blank).is_err());
        fs::remove_file(salvage_device::map_path_for(&image)).unwrap();
        assert!(RepairAuthorization::from_image_file(&device("disk9"), &image).is_err());
    }

    #[test]
    fn recovery_folder_must_be_complete_and_from_this_device() {
        let dir = tempfile::tempdir().unwrap();
        let write = |completed: bool, intact: u64, source: Option<DeviceInfo>| {
            let json = serde_json::json!({ "completed": completed, "intact": intact, "source_device": source, "files": [] });
            fs::write(dir.path().join(REPORT_JSON), json.to_string()).unwrap();
        };
        let dev = device("disk9");

        write(true, 1, Some(dev.clone()));
        assert!(RepairAuthorization::from_recovery_folder(&dev, dir.path()).is_ok());

        write(true, 0, Some(dev.clone()));
        assert!(RepairAuthorization::from_recovery_folder(&dev, dir.path()).is_err());

        write(false, 1, Some(dev.clone()));
        assert!(RepairAuthorization::from_recovery_folder(&dev, dir.path()).is_err());

        write(true, 1, Some(device("disk3")));
        assert!(RepairAuthorization::from_recovery_folder(&dev, dir.path()).is_err());

        write(true, 1, None);
        assert!(RepairAuthorization::from_recovery_folder(&dev, dir.path()).is_err());

        let empty = tempfile::tempdir().unwrap();
        assert!(RepairAuthorization::from_recovery_folder(&dev, empty.path()).is_err());
    }
}
