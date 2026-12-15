use crate::cli::{FsChoice, RepairArgs};
use crate::resolve::find_device;
use anyhow::{bail, Context, Result};
use salvage_core::{DeviceInfo, FormatFs, RepairAction, RepairAuthorization};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const DEFAULT_LABEL: &str = "DRIVE";

pub fn run(args: &RepairArgs) -> Result<ExitCode> {
    let device = find_device(&args.device)?;
    if device.is_system {
        bail!(
            "{} is the system disk; DriveSalvage will not modify it",
            device.path
        );
    }

    if args.label.is_some() && args.reformat.is_none() {
        bail!("--label only applies to --reformat");
    }
    let action = match args.reformat {
        Some(choice) => {
            let fs = match choice {
                FsChoice::Exfat => FormatFs::ExFat,
                FsChoice::Fat32 => FormatFs::Fat32,
                FsChoice::Ntfs => FormatFs::Ntfs,
            };
            let label = args
                .label
                .clone()
                .unwrap_or_else(|| DEFAULT_LABEL.to_string());
            validate_label(fs, &label)?;
            RepairAction::Reformat { fs, label }
        }
        None => RepairAction::CheckAndFix,
    };

    let auth = authorization_from_artifacts(&device, &args.i_have_recovered_my_data)?;
    let steps = salvage_core::plan_repair(&device, &action).context("could not plan the repair")?;

    println!(
        "Target: {} ({}, {})",
        device.path,
        device.model,
        crate::fmt::human_size(device.size)
    );
    println!("The following commands will run, in order:");
    for (i, step) in steps.iter().enumerate() {
        println!("  {}. {}", i + 1, step.description);
        println!("     {} {}", step.program, step.args.join(" "));
        if let Some(script) = &step.script {
            for line in script.lines() {
                println!("       | {line}");
            }
        }
    }
    if matches!(action, RepairAction::Reformat { .. }) {
        println!("\nWARNING: this ERASES everything on the device.");
    }

    if !confirm_model(&device)? {
        println!("Model did not match. Nothing was changed.");
        return Ok(ExitCode::from(1));
    }

    let mut log = |line: &str| eprintln!("{line}");
    let outcome =
        salvage_core::repair_device(&device, &action, &auth, &mut log).context("repair failed")?;
    if outcome.success {
        println!("Repair finished.");
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("Repair reported failure. Log:\n{}", outcome.log);
        Ok(ExitCode::from(1))
    }
}

fn confirm_model(device: &DeviceInfo) -> Result<bool> {
    print!(
        "\nType the device model exactly as shown above ({}) to continue: ",
        device.model
    );
    std::io::stdout()
        .flush()
        .context("could not write prompt")?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("could not read confirmation")?;
    Ok(model_matches(&line, &device.model))
}

fn model_matches(typed: &str, model: &str) -> bool {
    let model = model.trim();
    !model.is_empty() && typed.trim() == model
}

/// The proof is either a complete image of this device or a finished recovery folder.
fn authorization_from_artifacts(device: &DeviceInfo, proof: &Path) -> Result<RepairAuthorization> {
    let meta = std::fs::metadata(proof)
        .with_context(|| format!("cannot read proof path {}", proof.display()))?;
    let auth = if meta.is_file() {
        RepairAuthorization::from_image_file(device, proof)
    } else {
        RepairAuthorization::from_recovery_folder(device, proof)
    };
    auth.with_context(|| {
        format!(
            "{} does not prove this device's data is safe",
            proof.display()
        )
    })
}

fn validate_label(fs: FormatFs, label: &str) -> Result<()> {
    let max = match fs {
        FormatFs::Fat32 | FormatFs::ExFat => 11,
        FormatFs::Ntfs => 32,
    };
    if label.chars().count() > max {
        bail!("label '{label}' is longer than {max} characters, the limit for this filesystem");
    }
    if label
        .chars()
        .any(|c| c.is_control() || "\"*/:<>?\\|".contains(c))
    {
        bail!("label '{label}' contains characters not allowed in volume labels");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_rules() {
        assert!(validate_label(FormatFs::Fat32, "BACKUP").is_ok());
        assert!(validate_label(FormatFs::Fat32, "TWELVE_CHARS").is_err());
        assert!(validate_label(FormatFs::Ntfs, "TWELVE_CHARS").is_ok());
        assert!(validate_label(FormatFs::ExFat, "a/b").is_err());
    }

    #[test]
    fn model_confirmation() {
        assert!(model_matches("SanDisk Ultra\r\n", "SanDisk Ultra "));
        assert!(!model_matches("sandisk ultra", "SanDisk Ultra"));
        assert!(!model_matches("", ""));
    }

    #[test]
    fn proof_must_exist() {
        let device = DeviceInfo {
            path: "/dev/x".into(),
            id: "x".into(),
            model: "M".into(),
            size: 10,
            sector_size: 512,
            removable: true,
            bus: "USB".into(),
            is_system: false,
            mount_points: vec![],
        };
        assert!(
            authorization_from_artifacts(&device, Path::new("definitely-missing.img")).is_err()
        );
    }
}
