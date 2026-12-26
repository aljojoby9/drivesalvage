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

/// The licences of the open-source parts, installed with the app.
pub fn licence_notices() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let dir = if cfg!(target_os = "macos") {
        dir.parent()?.join("Resources")
    } else {
        dir.to_owned()
    };
    Some(dir.join("THIRD-PARTY-NOTICES.txt")).filter(|file| file.is_file())
}

/// Keeps a command-line tool from flashing a black window.
pub fn hide_console(_cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        _cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Opens a file, folder or web address with the default application.
pub fn open_path(path: &Path) -> io::Result<()> {
    let mut cmd = if cfg!(windows) {
        Command::new("explorer.exe")
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(path);
    hide_console(&mut cmd);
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

/// Keeps the computer from going to sleep during long scans and copies. The screen may
/// still turn off.
#[derive(Default)]
pub struct KeepAwake {
    active: bool,
    #[cfg(target_os = "macos")]
    helper: Option<std::process::Child>,
}

impl KeepAwake {
    /// Must always be called from the same thread; Windows ties the request to it.
    pub fn set(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            self.apply(active);
        }
    }

    #[cfg(windows)]
    fn apply(&mut self, active: bool) {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
        };
        let wanted = if active { ES_SYSTEM_REQUIRED } else { 0 };
        // SAFETY: takes flags by value and touches no memory of ours.
        if unsafe { SetThreadExecutionState(ES_CONTINUOUS | wanted) } == 0 {
            log::warn!("Windows refused the request to stay awake");
        }
    }

    #[cfg(target_os = "macos")]
    fn apply(&mut self, active: bool) {
        if let Some(mut old) = self.helper.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        if active {
            // `-w` ends the helper with this process, even after a crash.
            let started = Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &std::process::id().to_string()])
                .spawn();
            match started {
                Ok(child) => self.helper = Some(child),
                Err(e) => log::warn!("cannot keep the Mac awake: {e}"),
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn apply(&mut self, _active: bool) {}
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}
