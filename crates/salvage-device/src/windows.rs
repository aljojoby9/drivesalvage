//! Windows backend: PowerShell device listing, read-only raw disk access, volume-to-disk mapping.

use crate::aligned::{AlignedReader, RawRead};
use crate::parse_win::{parse_disks, LIST_SCRIPT};
use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError, SharedSource};
use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetLogicalDrives, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, GET_LENGTH_INFORMATION, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_LENGTH_INFO, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::DeviceIoControl;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PHYSICAL_DRIVE_PREFIX: &str = r"\\.\PhysicalDrive";

pub(crate) fn hide_console(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

fn powershell_exe() -> std::path::PathBuf {
    // Prefer the system copy so a rogue powershell.exe earlier on PATH is never run.
    std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| "powershell".into())
}

pub(crate) fn list_devices() -> Result<Vec<DeviceInfo>> {
    let mut cmd = Command::new(powershell_exe());
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", LIST_SCRIPT]);
    hide_console(&mut cmd);
    let output = cmd
        .output()
        .map_err(|e| SalvageError::Other(format!("cannot run PowerShell to list disks: {e}")))?;
    if !output.status.success() {
        return Err(SalvageError::Other(format!(
            "PowerShell disk listing failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    parse_disks(&output.stdout)
}

const MAX_PROBED_DISKS: u32 = 64;

pub(crate) fn device_signature() -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    // SAFETY: takes no arguments and only reads system state.
    unsafe { GetLogicalDrives() }.hash(&mut h);
    for n in 0..MAX_PROBED_DISKS {
        // Zero access rights: metadata only, and it needs no administrator rights.
        let Ok(handle) = open_handle(OsStr::new(&format!("{PHYSICAL_DRIVE_PREFIX}{n}")), 0) else {
            continue;
        };
        let mut geometry = [0u64; 64];
        let size = query_ioctl(&handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geometry).ok();
        (n, size.is_some(), geometry[..4].to_vec()).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn has_raw_access() -> bool {
    // SAFETY: plain FFI calls with valid out-pointers; the token handle is closed below.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Opens a device path. `access` is 0 for metadata-only handles and `GENERIC_READ` otherwise;
/// no caller ever asks for more.
fn open_handle(path: &OsStr, access: u32) -> io::Result<OwnedHandle> {
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call; other pointers are null.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a valid handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Runs a query IOCTL that takes no input, filling `out`; returns the bytes written.
fn query_ioctl(handle: &OwnedHandle, code: u32, out: &mut [u64]) -> io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    let mut returned = 0u32;
    // SAFETY: `out` is valid for `size_of_val(out)` bytes and 8-byte aligned.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            code,
            std::ptr::null(),
            0,
            out.as_mut_ptr().cast::<c_void>(),
            std::mem::size_of_val(out) as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(returned as usize)
    }
}

struct PhysicalDisk {
    file: File,
}

impl RawRead for PhysicalDisk {
    fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.file.seek_read(buf, offset)
    }
}

pub(crate) fn open_device(dev: &DeviceInfo) -> Result<SharedSource> {
    if !dev.path.starts_with(PHYSICAL_DRIVE_PREFIX) {
        return Err(SalvageError::Other(format!(
            "not a physical drive path: {}",
            dev.path
        )));
    }
    let handle = open_handle(OsStr::new(&dev.path), GENERIC_READ).map_err(|e| {
        if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            SalvageError::Other(format!(
                "access denied opening {}: DriveSalvage must run as Administrator to read a whole disk",
                dev.path
            ))
        } else {
            SalvageError::Other(format!("cannot open {}: {e}", dev.path))
        }
    })?;

    let mut geometry = [0u64; 64];
    let geometry_ok = query_ioctl(&handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geometry);
    let (sector, geometry_size) = match geometry_ok {
        Ok(n) if n >= std::mem::size_of::<DISK_GEOMETRY_EX>() => {
            // SAFETY: the driver filled at least a DISK_GEOMETRY_EX and the buffer is 8-aligned.
            let g = unsafe { &*geometry.as_ptr().cast::<DISK_GEOMETRY_EX>() };
            (g.Geometry.BytesPerSector, g.DiskSize.max(0) as u64)
        }
        Ok(_) => {
            return Err(SalvageError::Other(format!(
                "short geometry reply for {}",
                dev.path
            )))
        }
        Err(e) => {
            return Err(SalvageError::Other(format!(
                "cannot read geometry of {}: {e}",
                dev.path
            )))
        }
    };

    let mut length = [0u64; 2];
    let length_ok = query_ioctl(&handle, IOCTL_DISK_GET_LENGTH_INFO, &mut length);
    let size = match length_ok {
        Ok(n) if n >= std::mem::size_of::<GET_LENGTH_INFORMATION>() => length[0],
        _ => geometry_size,
    };
    if sector == 0 || size == 0 {
        return Err(SalvageError::Other(format!(
            "{} reported an unusable size ({size} bytes, {sector}-byte sectors)",
            dev.path
        )));
    }

    let file = File::from(handle);
    Ok(Arc::new(AlignedReader::new(
        PhysicalDisk { file },
        size,
        sector,
        dev.path.clone(),
    )))
}

/// Disk numbers (as `DeviceInfo::id` strings) that back the volume containing `path`.
pub(crate) fn disks_hosting(path: &Path) -> Result<Vec<String>> {
    let fail = |what: &str, e: io::Error| {
        SalvageError::Other(format!("{what} for {}: {e}", path.display()))
    };
    let input = wide(path.as_os_str());

    let mut root = vec![0u16; 1024];
    // SAFETY: both buffers are valid for the lengths passed.
    if unsafe { GetVolumePathNameW(input.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return Err(fail("cannot find volume", io::Error::last_os_error()));
    }
    let mut guid = vec![0u16; 1024];
    // SAFETY: `root` is NUL-terminated by the previous call; `guid` is valid for its length.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    } == 0
    {
        return Err(fail(
            "cannot resolve volume name (network or virtual path?)",
            io::Error::last_os_error(),
        ));
    }
    let end = guid.iter().position(|&c| c == 0).unwrap_or(guid.len());
    let mut name: Vec<u16> = guid[..end].to_vec();
    // CreateFileW wants the volume device without its trailing backslash.
    if name.last() == Some(&(b'\\' as u16)) {
        name.pop();
    }
    name.push(0);
    let volume_name = String::from_utf16_lossy(&name[..name.len() - 1]);
    let handle =
        open_handle(OsStr::new(&volume_name), 0).map_err(|e| fail("cannot open volume", e))?;

    let mut buf = [0u64; 512];
    let returned = query_ioctl(&handle, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut buf)
        .map_err(|e| fail("cannot query disk extents", e))?;
    parse_extents(&buf, returned).ok_or_else(|| {
        SalvageError::Other(format!(
            "unexpected disk extent reply for {}",
            path.display()
        ))
    })
}

fn parse_extents(buf: &[u64], returned: usize) -> Option<Vec<String>> {
    let header = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
    if returned < header {
        return None;
    }
    // SAFETY: the buffer is 8-aligned and at least `returned >= header` bytes were written.
    let base = unsafe { &*buf.as_ptr().cast::<VOLUME_DISK_EXTENTS>() };
    let count = base.NumberOfDiskExtents as usize;
    let extent_size = std::mem::size_of_val(&base.Extents[0]);
    if header.checked_add(count.checked_mul(extent_size)?)? > returned {
        return None;
    }
    // SAFETY: bounds were validated against the bytes the driver returned.
    let extents = unsafe { std::slice::from_raw_parts(base.Extents.as_ptr(), count) };
    let mut disks: Vec<String> = extents.iter().map(|e| e.DiskNumber.to_string()).collect();
    disks.sort();
    disks.dedup();
    Some(disks)
}

pub(crate) fn free_space(path: &Path) -> Result<u64> {
    let name = wide(path.as_os_str());
    let mut available = 0u64;
    // SAFETY: `name` is NUL-terminated; unused out-parameters may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(SalvageError::Other(format!(
            "cannot read free space of {}: {}",
            path.display(),
            io::Error::last_os_error()
        )));
    }
    Ok(available)
}
