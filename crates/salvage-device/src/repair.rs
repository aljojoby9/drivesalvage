//! Repair planning and execution. These are the only functions that may modify a source
//! device, and only through the OS's own formatting and repair tools.

use crate::platform;
use salvage_io::model::{DeviceInfo, FormatFs, RepairAction, RepairOutcome, RepairStep};
use salvage_io::{Result, SalvageError};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

const FAT32_WINDOWS_LIMIT: u64 = 32 << 30;
const DEFAULT_LABEL: &str = "DISK";

pub fn plan_repair(dev: &DeviceInfo, action: &RepairAction) -> Result<Vec<RepairStep>> {
    if dev.is_system {
        return Err(SalvageError::Unsafe(format!(
            "{} is the system disk; repair actions are never allowed on it",
            dev.path
        )));
    }
    if cfg!(windows) {
        plan_windows(dev, action)
    } else if cfg!(target_os = "macos") {
        plan_macos(dev, action)
    } else {
        Err(SalvageError::Other("unsupported platform".into()))
    }
}

/// Keeps only characters every target filesystem and tool accepts, and applies each
/// filesystem's length and case rules.
pub(crate) fn sanitize_label(label: &str, fs: FormatFs) -> String {
    let (max_len, upper) = match fs {
        FormatFs::ExFat => (15, false),
        FormatFs::Fat32 => (11, true),
        FormatFs::Ntfs => (32, false),
    };
    let cleaned: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == ' ' || c == '-');
    let cleaned: String = cleaned.chars().take(max_len).collect();
    let cleaned = cleaned.trim_end().to_owned();
    let cleaned = if upper {
        cleaned.to_ascii_uppercase()
    } else {
        cleaned
    };
    if cleaned.is_empty() {
        DEFAULT_LABEL.to_owned()
    } else {
        cleaned
    }
}

fn numeric_disk_id(dev: &DeviceInfo) -> Result<u32> {
    dev.id.parse::<u32>().map_err(|_| {
        SalvageError::Other(format!("unexpected disk id '{}' for {}", dev.id, dev.path))
    })
}

pub(crate) fn plan_windows(dev: &DeviceInfo, action: &RepairAction) -> Result<Vec<RepairStep>> {
    match action {
        RepairAction::CheckAndFix => {
            if dev.mount_points.is_empty() {
                return Err(SalvageError::Other(format!(
                    "{} has no drive letters, so there is no volume for chkdsk to check",
                    dev.path
                )));
            }
            dev.mount_points
                .iter()
                .map(|mp| {
                    let letter_ok = mp.len() == 2
                        && mp.as_bytes()[0].is_ascii_alphabetic()
                        && mp.ends_with(':');
                    if !letter_ok {
                        return Err(SalvageError::Other(format!(
                            "unexpected drive letter '{mp}'"
                        )));
                    }
                    Ok(RepairStep {
                        program: "chkdsk".into(),
                        args: vec![mp.clone(), "/f".into(), "/x".into()],
                        script: None,
                        description: format!("Check and repair volume {mp}"),
                    })
                })
                .collect()
        }
        RepairAction::Reformat { fs, label } => {
            let number = numeric_disk_id(dev)?;
            if *fs == FormatFs::Fat32 && dev.size > FAT32_WINDOWS_LIMIT {
                return Err(SalvageError::Other(format!(
                    "Windows cannot format {} as FAT32 because it is larger than 32 GiB; choose exFAT or NTFS",
                    dev.path
                )));
            }
            let fs_name = match fs {
                FormatFs::ExFat => "exfat",
                FormatFs::Fat32 => "fat32",
                FormatFs::Ntfs => "ntfs",
            };
            let label = sanitize_label(label, *fs);
            let label_arg = if label.contains(' ') {
                format!("\"{label}\"")
            } else {
                label.clone()
            };
            let script = format!(
                "select disk {number}\r\nclean\r\ncreate partition primary\r\n\
                 format fs={fs_name} quick label={label_arg}\r\nassign\r\n"
            );
            Ok(vec![RepairStep {
                program: "diskpart".into(),
                args: vec!["/s".into(), "{script}".into()],
                script: Some(script),
                description: format!(
                    "Erase disk {number} and format it as {fs_name} (label {label})"
                ),
            }])
        }
    }
}

fn is_mac_disk_id(id: &str) -> bool {
    id.strip_prefix("disk")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn plan_macos(dev: &DeviceInfo, action: &RepairAction) -> Result<Vec<RepairStep>> {
    match action {
        RepairAction::CheckAndFix => {
            if dev.mount_points.is_empty() {
                return Err(SalvageError::Other(format!(
                    "{} has no mounted volumes, so there is nothing for diskutil repairVolume to check",
                    dev.path
                )));
            }
            Ok(dev
                .mount_points
                .iter()
                .map(|mp| RepairStep {
                    program: "diskutil".into(),
                    args: vec!["repairVolume".into(), mp.clone()],
                    script: None,
                    description: format!("Verify and repair volume {mp}"),
                })
                .collect())
        }
        RepairAction::Reformat { fs, label } => {
            if !is_mac_disk_id(&dev.id) {
                return Err(SalvageError::Other(format!(
                    "unexpected disk id '{}' for {}",
                    dev.id, dev.path
                )));
            }
            let format = match fs {
                FormatFs::ExFat => "ExFAT",
                FormatFs::Fat32 => "MS-DOS FAT32",
                FormatFs::Ntfs => {
                    return Err(SalvageError::Other(
                        "macOS cannot format NTFS volumes; choose exFAT or FAT32".into(),
                    ))
                }
            };
            let label = sanitize_label(label, *fs);
            Ok(vec![RepairStep {
                program: "diskutil".into(),
                args: vec![
                    "eraseDisk".into(),
                    format.into(),
                    label.clone(),
                    "MBRFormat".into(),
                    format!("/dev/{}", dev.id),
                ],
                script: None,
                description: format!("Erase {} and format it as {format} (label {label})", dev.id),
            }])
        }
    }
}

/// Device numbers are reassigned when drives are replugged, so the id alone is not enough.
pub(crate) fn confirm_same_device(dev: &DeviceInfo, current: &[DeviceInfo]) -> Result<DeviceInfo> {
    let found = current.iter().find(|d| d.id == dev.id).ok_or_else(|| {
        SalvageError::Unsafe(format!(
            "{} is no longer connected; refresh the device list",
            dev.path
        ))
    })?;
    if found.size != dev.size || found.model != dev.model {
        return Err(SalvageError::Unsafe(format!(
            "{} now looks like a different device ({} / {} bytes, expected {} / {} bytes); \
             refresh the device list and select it again",
            dev.path, found.model, found.size, dev.model, dev.size
        )));
    }
    if found.is_system {
        return Err(SalvageError::Unsafe(format!(
            "{} is the system disk",
            found.path
        )));
    }
    Ok(found.clone())
}

pub fn repair_device(
    dev: &DeviceInfo,
    action: &RepairAction,
    log: &mut dyn FnMut(&str),
) -> Result<RepairOutcome> {
    if dev.is_system {
        return Err(SalvageError::Unsafe(format!(
            "{} is the system disk; repair actions are never allowed on it",
            dev.path
        )));
    }
    if cfg!(windows) && !platform::has_raw_access() {
        return Err(SalvageError::Other(
            "repairing a disk requires Administrator rights; restart DriveSalvage as Administrator"
                .into(),
        ));
    }
    platform::confirm_not_system(dev)?;
    // Listed last, so that as little time as possible passes before the disk is modified.
    let current = platform::list_devices()?;
    let fresh = confirm_same_device(dev, &current)?;
    let steps = plan_repair(&fresh, action)?;

    let mut transcript = String::new();
    let mut emit = |line: &str| {
        log(line);
        transcript.push_str(line);
        transcript.push('\n');
    };
    for step in &steps {
        emit(&format!("== {}", step.description));
        if !run_step(step, &mut emit)? {
            return Ok(RepairOutcome {
                success: false,
                log: transcript,
            });
        }
    }
    Ok(RepairOutcome {
        success: true,
        log: transcript,
    })
}

struct TempScript(std::path::PathBuf);

impl TempScript {
    fn create(contents: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("drivesalvage-{}-{nanos}.txt", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create_new(&path)?;
            f.write_all(contents.as_bytes())
        };
        write().map_err(|e| {
            SalvageError::Other(format!("cannot write script {}: {e}", path.display()))
        })?;
        Ok(Self(path))
    }
}

impl Drop for TempScript {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.0) {
            log::warn!("could not remove temp script {}: {e}", self.0.display());
        }
    }
}

fn forward_lines<R: std::io::Read + Send + 'static>(
    reader: R,
    tx: mpsc::Sender<String>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        // Tools such as chkdsk redraw progress with bare carriage returns.
        for chunk in BufReader::new(reader).split(b'\n') {
            let Ok(chunk) = chunk else { break };
            for part in chunk.split(|&b| b == b'\r') {
                let line = String::from_utf8_lossy(part);
                let line = line.trim_end();
                if !line.is_empty() && tx.send(line.to_owned()).is_err() {
                    return;
                }
            }
        }
    })
}

/// Resolves the OS repair tools to their fixed system locations so a same-named program
/// planted earlier on PATH can never be run with access to a disk.
fn system_program(name: &str) -> std::path::PathBuf {
    let fixed = if cfg!(windows) {
        matches!(name, "chkdsk" | "diskpart").then(|| {
            std::env::var_os("SystemRoot").map(|root| {
                std::path::Path::new(&root)
                    .join("System32")
                    .join(format!("{name}.exe"))
            })
        })
    } else if cfg!(target_os = "macos") {
        (name == "diskutil").then(|| Some(std::path::PathBuf::from("/usr/sbin/diskutil")))
    } else {
        None
    };
    fixed
        .flatten()
        .filter(|p| p.exists())
        .unwrap_or_else(|| name.into())
}

/// Runs one step, streaming its output to `emit`. Returns whether it exited with code 0.
pub(crate) fn run_step(step: &RepairStep, emit: &mut dyn FnMut(&str)) -> Result<bool> {
    let script = step.script.as_deref().map(TempScript::create).transpose()?;
    let args: Vec<String> = step
        .args
        .iter()
        .map(|a| match (&script, a.as_str()) {
            (Some(s), "{script}") => s.0.to_string_lossy().into_owned(),
            _ => a.clone(),
        })
        .collect();
    emit(&format!("$ {} {}", step.program, args.join(" ")));

    let mut cmd = Command::new(system_program(&step.program));
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::hide_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| SalvageError::Other(format!("cannot start {}: {e}", step.program)))?;

    let (tx, rx) = mpsc::channel();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(forward_lines(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(forward_lines(err, tx.clone()));
    }
    drop(tx);
    for line in rx {
        emit(&line);
    }
    for reader in readers {
        if reader.join().is_err() {
            log::warn!("output reader for {} panicked", step.program);
        }
    }
    let status = child
        .wait()
        .map_err(|e| SalvageError::Other(format!("cannot wait for {}: {e}", step.program)))?;
    emit(&format!("{} exited with {status}", step.program));
    Ok(status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, size: u64, mounts: &[&str]) -> DeviceInfo {
        DeviceInfo {
            path: format!("dev-{id}"),
            id: id.into(),
            model: "Stick".into(),
            size,
            sector_size: 512,
            removable: true,
            bus: "USB".into(),
            is_system: false,
            mount_points: mounts.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn labels_are_sanitised_per_filesystem() {
        assert_eq!(
            sanitize_label("my \"data\"; rm -rf /", FormatFs::Fat32),
            "MY DATA RM"
        );
        assert_eq!(
            sanitize_label("A very long label indeed", FormatFs::ExFat),
            "A very long lab"
        );
        assert_eq!(sanitize_label("a b", FormatFs::Ntfs), "a b");
        assert_eq!(sanitize_label("\"';&|", FormatFs::Ntfs), "DISK");
        assert_eq!(sanitize_label("-flag", FormatFs::ExFat), "flag");
        assert_eq!(sanitize_label("ünï", FormatFs::Fat32), "N");
    }

    #[test]
    fn windows_check_plans_one_chkdsk_per_letter() {
        let steps = plan_windows(
            &dev("2", 1 << 30, &["E:", "F:"]),
            &RepairAction::CheckAndFix,
        )
        .unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(
            (steps[0].program.as_str(), steps[0].args.clone()),
            ("chkdsk", vec!["E:".into(), "/f".into(), "/x".into()])
        );
        assert!(plan_windows(&dev("2", 1 << 30, &[]), &RepairAction::CheckAndFix).is_err());
        assert!(plan_windows(
            &dev("2", 1 << 30, &["E:\\ & calc"]),
            &RepairAction::CheckAndFix
        )
        .is_err());
    }

    #[test]
    fn windows_reformat_builds_diskpart_script() {
        let action = RepairAction::Reformat {
            fs: FormatFs::ExFat,
            label: "Photos".into(),
        };
        let steps = plan_windows(&dev("3", 16 << 30, &["E:"]), &action).unwrap();
        let step = &steps[0];
        assert_eq!(step.program, "diskpart");
        assert_eq!(step.args, vec!["/s", "{script}"]);
        assert_eq!(
            step.script.as_deref().unwrap(),
            "select disk 3\r\nclean\r\ncreate partition primary\r\nformat fs=exfat quick label=Photos\r\nassign\r\n"
        );
        let spaced = RepairAction::Reformat {
            fs: FormatFs::Ntfs,
            label: "My Disk".into(),
        };
        let s = plan_windows(&dev("3", 1 << 30, &[]), &spaced).unwrap();
        assert!(s[0]
            .script
            .as_deref()
            .unwrap()
            .contains("label=\"My Disk\""));
    }

    #[test]
    fn windows_fat32_limit_and_bad_ids() {
        let fat = RepairAction::Reformat {
            fs: FormatFs::Fat32,
            label: "X".into(),
        };
        assert!(plan_windows(&dev("3", 33 << 30, &[]), &fat).is_err());
        assert!(plan_windows(&dev("3", 32 << 30, &[]), &fat).is_ok());
        assert!(plan_windows(&dev("3; clean", 1 << 30, &[]), &fat).is_err());
    }

    #[test]
    fn macos_plans() {
        let d = dev("disk4", 1 << 30, &["/Volumes/USB"]);
        let steps = plan_macos(&d, &RepairAction::CheckAndFix).unwrap();
        assert_eq!(steps[0].args, vec!["repairVolume", "/Volumes/USB"]);
        let erase = RepairAction::Reformat {
            fs: FormatFs::Fat32,
            label: "backup".into(),
        };
        let steps = plan_macos(&d, &erase).unwrap();
        assert_eq!(
            steps[0].args,
            vec![
                "eraseDisk",
                "MS-DOS FAT32",
                "BACKUP",
                "MBRFormat",
                "/dev/disk4"
            ]
        );
        let ntfs = RepairAction::Reformat {
            fs: FormatFs::Ntfs,
            label: "x".into(),
        };
        assert!(plan_macos(&d, &ntfs).is_err());
        assert!(plan_macos(&dev("disk4s1", 1, &[]), &erase).is_err());
        assert!(plan_macos(&dev("4", 1, &[]), &erase).is_err());
    }

    #[test]
    fn system_disk_is_never_planned() {
        let mut d = dev("0", 1 << 30, &["C:"]);
        d.is_system = true;
        assert!(matches!(
            plan_repair(&d, &RepairAction::CheckAndFix),
            Err(SalvageError::Unsafe(_))
        ));
        let mut log = |_: &str| {};
        assert!(matches!(
            repair_device(&d, &RepairAction::CheckAndFix, &mut log),
            Err(SalvageError::Unsafe(_))
        ));
    }

    #[test]
    fn identity_must_match_after_relisting() {
        let original = dev("2", 1000, &["E:"]);
        assert!(confirm_same_device(&original, &[dev("2", 1000, &["E:"])]).is_ok());
        assert!(confirm_same_device(&original, &[dev("2", 2000, &[])]).is_err());
        let mut renamed = dev("2", 1000, &[]);
        renamed.model = "Other".into();
        assert!(confirm_same_device(&original, &[renamed]).is_err());
        assert!(confirm_same_device(&original, &[dev("5", 1000, &[])]).is_err());
        let mut sys = dev("2", 1000, &[]);
        sys.is_system = true;
        assert!(confirm_same_device(&original, &[sys]).is_err());
    }

    #[test]
    fn run_step_captures_both_streams_and_exit_code() {
        let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
            (
                "cmd",
                vec!["/C", "echo out-line& echo err-line 1>&2& exit 3"],
            )
        } else {
            ("sh", vec!["-c", "echo out-line; echo err-line >&2; exit 3"])
        };
        let step = RepairStep {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
            script: None,
            description: "t".into(),
        };
        let mut lines = Vec::new();
        let ok = run_step(&step, &mut |l| lines.push(l.to_owned())).unwrap();
        assert!(!ok);
        assert!(lines.iter().any(|l| l == "out-line"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "err-line"), "{lines:?}");
    }

    #[test]
    fn run_step_substitutes_script_placeholder() {
        let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
            ("cmd", vec!["/C", "type", "{script}"])
        } else {
            ("cat", vec!["{script}"])
        };
        let step = RepairStep {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
            script: Some("hello script\n".into()),
            description: "t".into(),
        };
        let mut lines = Vec::new();
        assert!(run_step(&step, &mut |l| lines.push(l.to_owned())).unwrap());
        assert!(lines.iter().any(|l| l == "hello script"), "{lines:?}");
    }
}
