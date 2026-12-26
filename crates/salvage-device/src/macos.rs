//! macOS backend: `diskutil` listing, read-only raw access through `authopen`, and
//! mapping a destination folder to the physical disk(s) behind it.

use crate::aligned::{AlignedReader, RawRead};
use crate::parse_mac::{
    backing_disks, device_from_info, mount_points_by_disk, parse_plist, physical_disk_ids,
};
use salvage_io::model::DeviceInfo;
use salvage_io::{Result, SalvageError, SharedSource};
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

const DISKUTIL: &str = "/usr/sbin/diskutil";
const AUTHOPEN: &str = "/usr/libexec/authopen";
/// `_IOR('d', 24, uint32_t)` and `_IOR('d', 25, uint64_t)` from <sys/disk.h>.
const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;

pub(crate) fn hide_console(_cmd: &mut Command) {}

fn diskutil(args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(DISKUTIL)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| SalvageError::Other(format!("cannot run diskutil: {e}")))?;
    if !output.status.success() {
        return Err(SalvageError::Other(format!(
            "diskutil {} failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn info(target: &str) -> Result<plist::Dictionary> {
    parse_plist(&diskutil(&["info", "-plist", target])?, "diskutil info")
}

pub(crate) fn list_devices() -> Result<Vec<DeviceInfo>> {
    let physical = parse_plist(&diskutil(&["list", "-plist", "physical"])?, "diskutil list")?;
    let all = parse_plist(&diskutil(&["list", "-plist"])?, "diskutil list")?;
    let mounts = mount_points_by_disk(&physical, &all);
    let system: HashSet<String> = info("/")
        .map(|i| backing_disks(&i).into_iter().collect())
        .unwrap_or_else(|e| {
            log::warn!("cannot identify the boot disk: {e}");
            HashSet::new()
        });

    let mut devices = Vec::new();
    for id in physical_disk_ids(&physical) {
        let disk_info = match info(&id) {
            Ok(i) => i,
            Err(e) => {
                log::warn!("skipping {id}: {e}");
                continue;
            }
        };
        let mount_points = mounts.get(&id).cloned().unwrap_or_default();
        if let Some(dev) = device_from_info(&disk_info, mount_points, system.contains(&id)) {
            devices.push(dev);
        }
    }
    Ok(devices)
}

/// [`list_devices`] already asks the system's own tool.
pub(crate) fn confirm_not_system(_dev: &DeviceInfo) -> Result<()> {
    Ok(())
}

pub(crate) fn device_signature() -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut names: Vec<_> = ["/dev", "/Volumes"]
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            !e.path().starts_with("/dev") || e.file_name().to_string_lossy().starts_with("disk")
        })
        .map(|e| e.path())
        .collect();
    names.sort();
    let mut h = DefaultHasher::new();
    names.hash(&mut h);
    h.finish()
}

pub(crate) fn has_raw_access() -> bool {
    true
}

struct RawDisk {
    file: File,
}

impl RawRead for RawDisk {
    fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read_at(buf, offset)
    }
}

pub(crate) fn open_device(dev: &DeviceInfo) -> Result<SharedSource> {
    let id = dev
        .path
        .strip_prefix("/dev/disk")
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| SalvageError::Other(format!("not a whole-disk path: {}", dev.path)))?;
    // The raw (character) node bypasses the buffer cache: faster, and no stale cached data.
    let raw_path = format!("/dev/rdisk{id}");

    // SAFETY: geteuid has no preconditions.
    let fd = if unsafe { libc::geteuid() } == 0 {
        File::open(&raw_path)
            .map(OwnedFd::from)
            .map_err(|e| SalvageError::Other(format!("cannot open {raw_path}: {e}")))?
    } else {
        open_with_authopen(&raw_path)?
    };

    let file = File::from(fd);
    let sector = ioctl_u32(&file, DKIOCGETBLOCKSIZE)
        .map_err(|e| SalvageError::Other(format!("cannot read sector size of {raw_path}: {e}")))?;
    let count = ioctl_u64(&file, DKIOCGETBLOCKCOUNT)
        .map_err(|e| SalvageError::Other(format!("cannot read sector count of {raw_path}: {e}")))?;
    let size = count
        .checked_mul(u64::from(sector))
        .filter(|&s| s > 0)
        .ok_or_else(|| {
            SalvageError::Other(format!(
                "{raw_path} reported an unusable size ({count} x {sector})"
            ))
        })?;
    Ok(Arc::new(AlignedReader::new(
        RawDisk { file },
        size,
        sector,
        dev.path.clone(),
    )))
}

fn ioctl_u32(file: &File, request: libc::c_ulong) -> io::Result<u32> {
    let mut value: u32 = 0;
    // SAFETY: `request` is a read ioctl that stores exactly one u32 into `value`.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, &mut value as *mut u32) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

fn ioctl_u64(file: &File, request: libc::c_ulong) -> io::Result<u64> {
    let mut value: u64 = 0;
    // SAFETY: `request` is a read ioctl that stores exactly one u64 into `value`.
    if unsafe { libc::ioctl(file.as_raw_fd(), request, &mut value as *mut u64) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// Asks the user for administrator approval via the system `authopen` helper, which opens
/// the device read-only (no `-w`) and hands the descriptor back over a Unix socket.
fn open_with_authopen(raw_path: &str) -> Result<OwnedFd> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors socketpair writes.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } == -1 {
        return Err(SalvageError::Other(format!(
            "cannot create socket for authopen: {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: socketpair succeeded, so both descriptors are open and owned by nobody else.
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };

    let mut child = Command::new(AUTHOPEN)
        .args(["-stdoutpipe", raw_path])
        .stdin(Stdio::null())
        .stdout(Stdio::from(theirs))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SalvageError::Other(format!("cannot start authopen: {e}")))?;

    let received = receive_fd(&ours);
    let status = child
        .wait()
        .map_err(|e| SalvageError::Other(format!("authopen did not finish: {e}")))?;
    match received {
        Ok(Some(fd)) => Ok(fd),
        Ok(None) => {
            let mut detail = String::new();
            if let Some(mut err) = child.stderr.take() {
                let _ = io::Read::read_to_string(&mut err, &mut detail);
            }
            Err(SalvageError::Other(format!(
                "macOS did not grant access to {raw_path} (authorization cancelled or denied; authopen {status}){}",
                if detail.trim().is_empty() { String::new() } else { format!(": {}", detail.trim()) }
            )))
        }
        Err(e) => Err(SalvageError::Other(format!(
            "cannot receive device handle from authopen: {e}"
        ))),
    }
}

fn receive_fd(sock: &OwnedFd) -> io::Result<Option<OwnedFd>> {
    let mut data = [0u8; 64];
    // u64 storage keeps the control buffer aligned for cmsghdr.
    let mut control = [0u64; 16];
    loop {
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        // SAFETY: an all-zero msghdr is a valid empty message header.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control) as libc::socklen_t;

        // SAFETY: msg points at buffers that live for the duration of the call.
        let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Ok(None);
        }
        // SAFETY: the kernel filled `msg`; CMSG_* walk only within msg_controllen.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let fd = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::c_int>());
                    if fd >= 0 {
                        return Ok(Some(OwnedFd::from_raw_fd(fd)));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
    }
}

fn statfs(path: &Path) -> io::Result<libc::statfs> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: an all-zero statfs is valid storage for the kernel to fill.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is NUL-terminated and `st` is valid for writes.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

/// Whole-disk identifiers backing the volume that contains `path`.
pub(crate) fn disks_hosting(path: &Path) -> Result<Vec<String>> {
    let st = statfs(path).map_err(|e| {
        SalvageError::Other(format!("cannot find the volume of {}: {e}", path.display()))
    })?;
    // SAFETY: the kernel NUL-terminates f_mntonname within the array.
    let mount = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let volume = info(&mount)?;
    Ok(backing_disks(&volume))
}

pub(crate) fn free_space(path: &Path) -> Result<u64> {
    let st = statfs(path).map_err(|e| {
        SalvageError::Other(format!("cannot read free space of {}: {e}", path.display()))
    })?;
    Ok(st.f_bavail.saturating_mul(u64::from(st.f_bsize)))
}
