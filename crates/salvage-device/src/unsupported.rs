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

pub(crate) fn confirm_not_system(_dev: &DeviceInfo) -> Result<()> {
    unsupported()
}

pub(crate) fn device_signature() -> u64 {
    0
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

/// Reading disk images and recovering from them works everywhere, so free space is real.
#[cfg(unix)]
pub(crate) fn free_space(path: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let fail = |e: std::io::Error| {
        SalvageError::Other(format!("cannot read free space of {}: {e}", path.display()))
    };
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| fail(std::io::Error::new(std::io::ErrorKind::InvalidInput, e)))?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: c_path is NUL-terminated and st is a valid out-pointer for statvfs.
    if unsafe { libc::statvfs(c_path.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(fail(std::io::Error::last_os_error()));
    }
    // SAFETY: statvfs returned 0, so it initialised st.
    let st = unsafe { st.assume_init() };
    #[allow(clippy::unnecessary_cast)] // field widths differ between libc targets
    Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(unix))]
pub(crate) fn free_space(_path: &Path) -> Result<u64> {
    unsupported()
}
