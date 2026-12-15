//! Fallback backend for operating systems DriveSalvage does not support.
#![cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]

use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError, SharedSource};
use std::path::Path;
use std::process::Command;

fn unsupported<T>() -> Result<T> {
    Err(SalvageError::Other("unsupported platform".into()))
}

pub(crate) fn hide_console(_cmd: &mut Command) {}

pub(crate) fn list_devices() -> Result<Vec<DeviceInfo>> {
    unsupported()
}

pub(crate) fn has_raw_access() -> bool {
    false
}

pub(crate) fn open_device(_dev: &DeviceInfo) -> Result<SharedSource> {
    unsupported()
}

pub(crate) fn disks_hosting(_path: &Path) -> Result<Vec<String>> {
    unsupported()
}

pub(crate) fn free_space(_path: &Path) -> Result<u64> {
    unsupported()
}
