//! Windows backend: device listing, read-only raw disk access, volume-to-disk mapping.

use crate::aligned::{AlignedReader, RawRead};
use crate::parse_win::{bus_name, parse_disks, to_devices, RawDisk, LIST_SCRIPT};
use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError, SharedSource};
use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION,
    ERROR_NOT_READY, ERROR_NO_MEDIA_IN_DRIVE, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, FILE_SHARE_READ, FILE_SHARE_WRITE,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, DISK_GEOMETRY_EX, GET_LENGTH_INFORMATION,
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOVABLE;
use windows_sys::Win32::System::IO::DeviceIoControl;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PHYSICAL_DRIVE_PREFIX: &str = r"\\.\PhysicalDrive";

pub(crate) fn hide_console(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

fn powershell_exe() -> PathBuf {
    // Prefer the system copy so a rogue powershell.exe earlier on PATH is never run.
    std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| "powershell".into())
}

/// Asks the drivers directly, which takes milliseconds. PowerShell needs seconds, but copes
/// with setups this does not know, so it is used whenever anything is unclear.
pub(crate) fn list_devices() -> Result<Vec<DeviceInfo>> {
    match list_disks() {
        Ok(disks) => Ok(to_devices(disks)),
        Err(e) => {
            log::warn!("listing disks through PowerShell instead: {e}");
            list_devices_powershell()
        }
    }
}

/// Fails unless Windows itself also says that this is not the disk it runs from. Used before
/// a disk is modified, so that no single mistake in [`list_disks`] can put it at risk.
pub(crate) fn confirm_not_system(dev: &DeviceInfo) -> Result<()> {
    refuse_system(dev, &list_devices_powershell()?)
}

fn refuse_system(dev: &DeviceInfo, listed: &[DeviceInfo]) -> Result<()> {
    match listed.iter().find(|d| d.id == dev.id) {
        Some(d) if !d.is_system => Ok(()),
        Some(d) => Err(SalvageError::Unsafe(format!(
            "{} is the system disk",
            d.path
        ))),
        None => Err(SalvageError::Unsafe(format!(
            "{} is no longer connected; refresh the device list",
            dev.path
        ))),
    }
}

fn list_devices_powershell() -> Result<Vec<DeviceInfo>> {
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

/// Everything here opens devices without any access rights: metadata only, and it needs no
/// administrator rights.
fn list_disks() -> Result<Vec<RawDisk>> {
    let mut disks = Vec::new();
    for n in 0..MAX_PROBED_DISKS {
        let path = format!("{PHYSICAL_DRIVE_PREFIX}{n}");
        let describe = |e: io::Error| SalvageError::Other(format!("cannot query {path}: {e}"));
        match open_handle(OsStr::new(&path), 0) {
            Ok(handle) => disks.push(describe_disk(n, &handle).map_err(describe)?),
            Err(e) if is_code(&e, ERROR_FILE_NOT_FOUND) => {}
            Err(e) => return Err(describe(e)),
        }
    }

    let mark = |disks: &mut [RawDisk], ids: &[String], set: &mut dyn FnMut(&mut RawDisk)| {
        for id in ids {
            let disk = disks.iter_mut().find(|d| d.number.to_string() == *id);
            set(disk.ok_or_else(|| {
                SalvageError::Other(format!("a volume is on disk {id}, which was not found"))
            })?);
        }
        Ok::<(), SalvageError>(())
    };
    let boot = disks_hosting(&windows_directory()?)?;
    let system = system_partition_disks()?;
    if boot.is_empty() || system.is_empty() {
        return Err(SalvageError::Other("cannot tell the system disk".into()));
    }
    mark(&mut disks, &boot, &mut |d| d.is_boot = Some(true))?;
    mark(&mut disks, &system, &mut |d| d.is_system = Some(true))?;

    // SAFETY: takes no arguments and only reads system state.
    let letters = unsafe { GetLogicalDrives() };
    for letter in (b'A'..=b'Z').filter(|l| letters >> (l - b'A') & 1 == 1) {
        let letter = char::from(letter);
        let root = wide(OsStr::new(&format!("{letter}:\\")));
        // Network, substituted and virtual drives have no volume and are on no disk.
        let Ok(volume) = volume_name(&root) else {
            continue;
        };
        let ids = match volume_disks(&volume) {
            Ok(ids) => ids,
            // CD drives, floppy drives and empty card readers.
            Err(e)
                if [
                    ERROR_INVALID_FUNCTION,
                    ERROR_NOT_READY,
                    ERROR_NO_MEDIA_IN_DRIVE,
                ]
                .iter()
                .any(|&c| is_code(&e, c)) =>
            {
                continue
            }
            Err(e) => {
                return Err(SalvageError::Other(format!(
                    "cannot find the disk of {letter}: {e}"
                )))
            }
        };
        // SAFETY: `root` is NUL-terminated.
        let removable = unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOVABLE;
        mark(&mut disks, &ids, &mut |d| {
            d.drive_letters.push(letter.to_string());
            d.removable = Some(d.removable.unwrap_or(false) || removable);
        })?;
    }
    Ok(disks)
}

fn is_code(e: &io::Error, code: u32) -> bool {
    e.raw_os_error() == Some(code as i32)
}

fn describe_disk(number: u32, handle: &OwnedHandle) -> io::Result<RawDisk> {
    let mut geometry = [0u64; 64];
    let (sector, size) = match query_ioctl(handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut geometry)
    {
        Ok(n) => {
            parse_geometry(&geometry, n).ok_or_else(|| io::Error::other("short geometry reply"))?
        }
        Err(e) if is_code(&e, ERROR_NOT_READY) || is_code(&e, ERROR_NO_MEDIA_IN_DRIVE) => (0, 0),
        Err(e) => return Err(e),
    };

    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut reply = [0u64; 512];
    let returned = ioctl(
        handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        Some(&query),
        &mut reply,
    )?;
    if returned < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return Err(io::Error::other("short device description"));
    }
    // SAFETY: the driver filled at least a STORAGE_DEVICE_DESCRIPTOR and the buffer is 8-aligned.
    let d = unsafe { &*reply.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
    let bytes: Vec<u8> = reply.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let text = |offset: u32| {
        let field = match offset {
            0 => &[],
            o => bytes[..returned].get(o as usize..).unwrap_or(&[]),
        };
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        String::from_utf8_lossy(&field[..end]).trim().to_owned()
    };
    Ok(RawDisk {
        number,
        friendly_name: Some(format!(
            "{} {}",
            text(d.VendorIdOffset),
            text(d.ProductIdOffset)
        )),
        size: Some(size),
        logical_sector_size: Some(sector),
        bus_type: Some(bus_name(d.BusType).to_owned()),
        is_system: None,
        is_boot: None,
        drive_letters: Vec::new(),
        removable: None,
    })
}

/// Bytes per sector and size of the disk.
fn parse_geometry(reply: &[u64; 64], returned: usize) -> Option<(u32, u64)> {
    if returned < std::mem::size_of::<DISK_GEOMETRY_EX>() {
        return None;
    }
    // SAFETY: the driver filled at least a DISK_GEOMETRY_EX and the buffer is 8-aligned.
    let g = unsafe { &*reply.as_ptr().cast::<DISK_GEOMETRY_EX>() };
    Some((g.Geometry.BytesPerSector, g.DiskSize.max(0) as u64))
}

fn windows_directory() -> Result<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: `buf` is valid for the length passed.
    let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(SalvageError::Other(format!(
            "cannot find the Windows folder: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..n])))
}

/// Disks holding the partition the PC starts from, which can be on another disk than Windows.
fn system_partition_disks() -> Result<Vec<String>> {
    let fail = |e: io::Error| SalvageError::Other(format!("cannot find the system partition: {e}"));
    let (key, name) = (
        wide(OsStr::new(r"SYSTEM\Setup")),
        wide(OsStr::new("SystemPartition")),
    );
    let mut value = [0u16; 512];
    let mut size = std::mem::size_of_val(&value) as u32;
    // SAFETY: the names are NUL-terminated and `value` is valid for `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast::<c_void>(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(fail(io::Error::from_raw_os_error(status as i32)));
    }
    let end = value.iter().position(|&c| c == 0).unwrap_or(value.len());
    let mut device = OsString::from(r"\\?\GLOBALROOT");
    device.push(OsString::from_wide(&value[..end]));
    volume_disks(&device).map_err(fail)
}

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
    ioctl(handle, code, None, out)
}

fn ioctl(
    handle: &OwnedHandle,
    code: u32,
    input: Option<&STORAGE_PROPERTY_QUERY>,
    out: &mut [u64],
) -> io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    let mut returned = 0u32;
    // SAFETY: `out` is valid for `size_of_val(out)` bytes and 8-byte aligned; `input` is a
    // live struct of the size passed, or null with size 0.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            code,
            input.map_or(std::ptr::null(), |i| std::ptr::from_ref(i).cast::<c_void>()),
            input.map_or(0, |i| std::mem::size_of_val(i) as u32),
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
        Ok(n) => parse_geometry(&geometry, n)
            .ok_or_else(|| SalvageError::Other(format!("short geometry reply for {}", dev.path)))?,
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
    let volume = volume_name(&root)
        .map_err(|e| fail("cannot resolve volume name (network or virtual path?)", e))?;
    volume_disks(&volume).map_err(|e| fail("cannot find the disk", e))
}

/// The device behind a NUL-terminated mount point such as `C:\`.
fn volume_name(root: &[u16]) -> io::Result<OsString> {
    let mut guid = [0u16; 1024];
    // SAFETY: `root` is NUL-terminated; `guid` is valid for its length.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let end = guid.iter().position(|&c| c == 0).unwrap_or(guid.len());
    let name = &guid[..end];
    // CreateFileW wants the volume device without its trailing backslash.
    let name = name.strip_suffix(&[u16::from(b'\\')]).unwrap_or(name);
    Ok(OsString::from_wide(name))
}

fn volume_disks(volume: &OsStr) -> io::Result<Vec<String>> {
    let handle = open_handle(volume, 0)?;
    let mut buf = [0u64; 512];
    let returned = query_ioctl(&handle, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut buf)?;
    parse_extents(&buf, returned).ok_or_else(|| io::Error::other("unexpected disk extent reply"))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists the disks of the PC running the test; reads nothing from them.
    #[test]
    fn both_ways_of_listing_disks_agree() {
        let direct = to_devices(list_disks().unwrap());
        assert_eq!(direct, list_devices_powershell().unwrap());
        assert!(direct.iter().any(|d| d.is_system));
    }

    #[test]
    fn a_disk_is_only_cleared_when_the_listing_says_so() {
        let mut listed = to_devices(list_disks().unwrap());
        let mut disk = listed.pop().unwrap();
        disk.is_system = false;
        let system = DeviceInfo {
            is_system: true,
            ..disk.clone()
        };
        assert!(refuse_system(&disk, std::slice::from_ref(&disk)).is_ok());
        assert!(refuse_system(&disk, &[system]).is_err());
        assert!(refuse_system(&disk, &[]).is_err());
    }
}
