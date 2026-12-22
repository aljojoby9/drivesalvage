//! Device access for DriveSalvage: listing, read-only raw opening, imaging, destination
//! safety checks and repair.
//!
//! Safety invariant: the only code that opens a device is read-only (see `tests/no_write_access.rs`).
//! Devices are modified exclusively by [`repair_device`], through the OS's own tools.

// Only the Windows and macOS backends read raw devices; the tests run everywhere.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
mod aligned;
mod dest;
mod image;
mod map;
mod parse_mac;
mod parse_win;
mod regions;
mod repair;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;
#[cfg(not(any(windows, target_os = "macos")))]
use unsupported as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

pub use dest::{check_destination, free_space};
pub use image::create_image;
pub use map::{load_map, map_path_for, ImageMap};
pub use repair::{plan_repair, repair_device};

use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SharedSource};

/// Lists physical disks. Works without administrator rights.
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    platform::list_devices()
}

/// A cheap value that changes when a drive is connected, removed or gets new media.
/// [`list_devices`] takes seconds on Windows; this takes milliseconds, so it can be polled.
pub fn device_signature() -> u64 {
    platform::device_signature()
}

/// True when raw devices can be opened right now. On macOS this is always true because
/// opening prompts for authorisation on demand.
pub fn has_raw_access() -> bool {
    platform::has_raw_access()
}

/// Opens the device read-only. The returned source accepts any offset and length.
pub fn open_device(dev: &DeviceInfo) -> Result<SharedSource> {
    platform::open_device(dev)
}
