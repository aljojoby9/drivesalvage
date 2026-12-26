//! Replaces the installed app with a downloaded release and starts it.

use salvage_core::SalvageError;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, SalvageError>;

/// An empty folder for the download. It lies next to the app, where only an administrator
/// can write: another program could swap a file in the temporary folder after it was checked.
pub fn prepare_folder() -> Result<PathBuf> {
    let dir = folder(&installed_app()?);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(no_access)?;
    }
    std::fs::create_dir(&dir).map_err(no_access)?;
    Ok(dir)
}

/// Removes what the last update left behind. The installer is still running when it starts
/// the new version, so this may only succeed at a later start.
pub fn clean_up() {
    if let Ok(app) = installed_app() {
        match std::fs::remove_dir_all(folder(&app)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                log::info!("files of the last update are still in use: {e}");
            }
            _ => {}
        }
    }
}

fn no_access(e: io::Error) -> SalvageError {
    log::error!("cannot prepare the update folder: {e}");
    SalvageError::Other(
        "DriveSalvage is not allowed to replace itself on this computer. Ask your IT team, or \
         install the new version from the download page."
            .into(),
    )
}

#[cfg(windows)]
mod imp {
    use super::*;

    /// The folder DriveSalvage was installed in.
    pub fn installed_app() -> Result<PathBuf> {
        let exe = std::env::current_exe()?;
        exe.parent()
            .filter(|dir| dir.join("unins000.exe").is_file())
            .map(Path::to_owned)
            .ok_or_else(|| {
                SalvageError::Other(
                    "This copy of DriveSalvage was not installed with the installer, so it cannot \
                     replace itself. Get the new version from the download page."
                        .into(),
                )
            })
    }

    pub fn folder(app: &Path) -> PathBuf {
        app.join("update")
    }

    /// The installer waits for this app to close, replaces it and starts it again.
    pub fn install(installer: &Path) -> Result<()> {
        Command::new(installer)
            // It must not close other DriveSalvage windows: one may be rescuing a drive.
            .args(["/SILENT", "/NORESTART", "/NOCLOSEAPPLICATIONS"])
            .arg("/RESTARTAPP=1")
            .spawn()?;
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// The app bundle that is running.
    pub fn installed_app() -> Result<PathBuf> {
        let exe = std::env::current_exe()?;
        let bundle = exe
            .ancestors()
            .nth(3)
            .filter(|b| b.extension().is_some_and(|e| e == "app"));
        // macOS runs an app that was never moved out of its download from a read-only copy.
        let temporary = exe.starts_with("/Volumes")
            || exe
                .components()
                .any(|c| c.as_os_str() == "AppTranslocation");
        match bundle {
            Some(bundle) if !temporary => Ok(bundle.to_owned()),
            _ => Err(SalvageError::Other(
                "Drag DriveSalvage to the Applications folder and open it from there. Then it \
                 can update itself."
                    .into(),
            )),
        }
    }

    pub fn folder(app: &Path) -> PathBuf {
        app.with_file_name(".DriveSalvage-update")
    }

    pub fn install(disk_image: &Path) -> Result<()> {
        let app = installed_app()?;
        replace(disk_image, &app, &folder(&app))?;
        run(Command::new("/usr/bin/open").arg("-n").arg(&app))
    }

    /// `work` must be on the same disk as `app`, so that swapping them is a rename.
    pub fn replace(disk_image: &Path, app: &Path, work: &Path) -> Result<()> {
        let mount = work.join("mount");
        let new = work.join("new.app");
        let old = work.join("old.app");
        run(Command::new("/usr/bin/hdiutil")
            .args(["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"])
            .arg(&mount)
            .arg(disk_image))?;
        let copied = run(Command::new("/usr/bin/ditto")
            .arg(mount.join("DriveSalvage.app"))
            .arg(&new));
        let detached = run(Command::new("/usr/bin/hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&mount));
        copied?;
        if let Err(e) = detached {
            log::warn!("the update's disk image is still open: {e}");
        }
        run(Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&new))?;

        std::fs::rename(app, &old).map_err(no_access)?;
        std::fs::rename(&new, app).map_err(|e| {
            if let Err(e) = std::fs::rename(&old, app) {
                log::error!("cannot put the old version back: {e}");
            }
            no_access(e)
        })
    }

    fn run(cmd: &mut Command) -> Result<()> {
        let out = cmd.output()?;
        if out.status.success() {
            return Ok(());
        }
        log::error!(
            "{:?} failed ({}): {}",
            cmd.get_program(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Err(SalvageError::Other(
            "The new version could not be installed. The version you have was not changed.".into(),
        ))
    }
}

pub use imp::install;
use imp::{folder, installed_app};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::imp::replace;
    use super::*;
    use std::fs;

    fn shell(cmd: &mut Command) {
        assert!(cmd.status().unwrap().success(), "{cmd:?}");
    }

    fn bundle(at: &Path, version: &str) {
        fs::create_dir_all(at.join("Contents/MacOS")).unwrap();
        fs::copy("/usr/bin/true", at.join("Contents/MacOS/DriveSalvage")).unwrap();
        fs::write(
            at.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
                 <key>CFBundleExecutable</key><string>DriveSalvage</string>\
                 <key>CFBundleIdentifier</key><string>test.drivesalvage</string>\
                 <key>CFBundleShortVersionString</key><string>{version}</string>\
                 </dict></plist>"
            ),
        )
        .unwrap();
        shell(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(at),
        );
    }

    fn version(app: &Path) -> String {
        fs::read_to_string(app.join("Contents/Info.plist")).unwrap()
    }

    #[test]
    fn the_app_is_swapped_and_kept_when_the_new_one_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Applications/DriveSalvage.app");
        bundle(&app, "1.0.0");
        let source = dir.path().join("source");
        bundle(&source.join("DriveSalvage.app"), "2.0.0");
        let image = |name: &str| {
            let file = dir.path().join(name);
            shell(
                Command::new("/usr/bin/hdiutil")
                    .args(["create", "-quiet", "-format", "UDZO", "-srcfolder"])
                    .arg(&source)
                    .arg(&file),
            );
            file
        };
        let good = image("good.dmg");
        fs::write(
            source.join("DriveSalvage.app/Contents/Info.plist"),
            "changed after signing",
        )
        .unwrap();
        let broken = image("broken.dmg");

        let work = folder(&app);
        fs::create_dir(&work).unwrap();
        assert!(replace(&broken, &app, &work).is_err());
        assert!(version(&app).contains("1.0.0"));

        fs::remove_dir_all(&work).unwrap();
        fs::create_dir(&work).unwrap();
        replace(&good, &app, &work).unwrap();
        assert!(version(&app).contains("2.0.0"));
    }
}
