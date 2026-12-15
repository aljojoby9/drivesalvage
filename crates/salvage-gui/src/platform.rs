//! OS integration that the standard library does not cover.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Per-user folder for log files.
pub fn log_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("DriveSalvage").join("logs"))
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Logs")
                .join("DriveSalvage"),
        )
    } else {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("DriveSalvage")
                .join("logs"),
        )
    }
}

/// Opens a file or folder with the default application.
pub fn open_path(path: &Path) -> io::Result<()> {
    let mut cmd = if cfg!(windows) {
        Command::new("explorer.exe")
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // explorer.exe reports exit code 1 even on success, so only a failed spawn is an error.
    cmd.spawn().map(|_| ())
}

/// Free bytes available to the current user at `path` (or its nearest existing parent).
pub fn free_space(path: &Path) -> Option<u64> {
    let mut current = Some(path);
    while let Some(p) = current {
        if let Ok(free) = fs4::available_space(p) {
            return Some(free);
        }
        current = p.parent();
    }
    None
}

pub const IS_WINDOWS: bool = cfg!(windows);
