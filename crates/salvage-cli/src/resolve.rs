use anyhow::{anyhow, bail, Context, Result};
use salvage_core::{DeviceInfo, Session};
use std::path::Path;

/// Matches `selector` against the device list: `#N` (1-based row in `list`), OS path, or id.
pub fn pick_device(devices: &[DeviceInfo], selector: &str) -> Result<DeviceInfo> {
    if let Some(n) = selector.strip_prefix('#') {
        let n: usize = n
            .parse()
            .with_context(|| format!("'{selector}' is not a device index"))?;
        return n
            .checked_sub(1)
            .and_then(|i| devices.get(i))
            .cloned()
            .ok_or_else(|| anyhow!("no device #{n}; run `drivesalvage-cli list`"));
    }
    devices
        .iter()
        .find(|d| d.path.eq_ignore_ascii_case(selector) || d.id.eq_ignore_ascii_case(selector))
        .cloned()
        .ok_or_else(|| anyhow!("no device matches '{selector}'; run `drivesalvage-cli list`"))
}

pub fn find_device(selector: &str) -> Result<DeviceInfo> {
    let devices = salvage_core::list_devices().context("could not list devices")?;
    pick_device(&devices, selector)
}

/// An existing regular file is an image; anything else must name a device.
pub fn open_source(source: &str) -> Result<Session> {
    let path = Path::new(source);
    if path.is_file() {
        return Session::open_image(path, None)
            .with_context(|| format!("could not open image {}", path.display()));
    }
    if path.exists() {
        bail!(
            "'{source}' exists but is not a regular file; pass a device path/id or an image file"
        );
    }
    let device = find_device(source)?;
    Session::open_device(&device).with_context(|| format!("could not open device {}", device.path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(path: &str, id: &str) -> DeviceInfo {
        DeviceInfo {
            path: path.into(),
            id: id.into(),
            model: "M".into(),
            size: 1,
            sector_size: 512,
            removable: true,
            bus: "USB".into(),
            is_system: false,
            mount_points: vec![],
        }
    }

    #[test]
    fn picks_by_path_id_and_index() {
        let devices = vec![
            dev(r"\\.\PhysicalDrive1", "1"),
            dev(r"\\.\PhysicalDrive2", "2"),
        ];
        assert_eq!(
            pick_device(&devices, "2").unwrap().path,
            r"\\.\PhysicalDrive2"
        );
        assert_eq!(
            pick_device(&devices, r"\\.\physicaldrive1").unwrap().id,
            "1"
        );
        assert_eq!(pick_device(&devices, "#1").unwrap().id, "1");
        assert!(pick_device(&devices, "#0").is_err());
        assert!(pick_device(&devices, "#3").is_err());
        assert!(pick_device(&devices, "nope").is_err());
    }
}
