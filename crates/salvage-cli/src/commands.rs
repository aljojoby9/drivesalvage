use crate::cli::{ImageArgs, LsArgs, RecoverArgs, ScanArgs};
use crate::fmt::{
    human_duration, human_rate, human_size, normalize_prefix, path_matches, percent, render_table,
    yes_no,
};
use crate::progress::StatusLine;
use crate::resolve::{find_device, open_source};
use anyhow::{bail, Context, Result};
use salvage_core::{
    CancelToken, EntryState, FileRef, FileStatus, ImagingOptions, ImagingPhase, MountedVolume,
    RecoverOptions, ScanOptions, ScanPhase, Session,
};
use serde_json::json;
use std::collections::HashSet;
use std::process::ExitCode;

pub const EXIT_PROBLEMS: u8 = 2;
pub const EXIT_CANCELLED: u8 = 130;

pub fn list(json: bool) -> Result<ExitCode> {
    let devices = salvage_core::list_devices().context("could not list devices")?;
    if json {
        let text = serde_json::to_string_pretty(&devices).context("could not encode devices")?;
        println!("{text}");
        return Ok(ExitCode::SUCCESS);
    }
    if devices.is_empty() {
        println!("No storage devices found.");
        return Ok(ExitCode::SUCCESS);
    }
    let rows: Vec<Vec<String>> = devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            vec![
                format!("#{}", i + 1),
                d.path.clone(),
                d.model.clone(),
                human_size(d.size),
                d.bus.clone(),
                yes_no(d.removable).into(),
                yes_no(d.is_system).into(),
                d.mount_points.join(", "),
            ]
        })
        .collect();
    println!(
        "{}",
        render_table(
            &[
                "#",
                "PATH",
                "MODEL",
                "SIZE",
                "BUS",
                "REMOVABLE",
                "SYSTEM",
                "MOUNTS"
            ],
            &rows
        )
    );
    Ok(ExitCode::SUCCESS)
}

pub fn image(args: &ImageArgs, cancel: &CancelToken) -> Result<ExitCode> {
    let device = find_device(&args.device)?;
    let defaults = ImagingOptions::default();
    let opts = ImagingOptions {
        chunk_size: args.chunk_size.unwrap_or(defaults.chunk_size),
        retries: args.retries,
        ..defaults
    };
    eprintln!(
        "Imaging {} ({}, {}) -> {}",
        device.path,
        device.model,
        human_size(device.size),
        args.image_file.display()
    );
    eprintln!("Press Ctrl+C to stop; progress is saved and the run can be resumed.");

    let mut status = StatusLine::new();
    let mut on_progress = |p: &salvage_core::ImagingProgress| {
        let eta = (p.bytes_per_sec > 0.0).then(|| p.pending as f64 / p.bytes_per_sec);
        status.update(&format!(
            "{} {:5.1}%  rescued {}  bad {}  {}  ETA {}",
            phase_name(p.phase),
            percent(p.total.saturating_sub(p.pending), p.total),
            human_size(p.rescued),
            human_size(p.bad),
            human_rate(p.bytes_per_sec),
            human_duration(eta),
        ));
    };
    let result =
        salvage_core::create_image(&device, &args.image_file, &opts, &mut on_progress, cancel);
    status.finish();

    let report = match result {
        Ok(r) => r,
        Err(salvage_core::SalvageError::Cancelled) => {
            return Ok(cancelled_image());
        }
        Err(e) => return Err(e).context("imaging failed"),
    };
    if !report.complete {
        return Ok(cancelled_image());
    }
    let bad: u64 = report.bad_ranges.iter().map(|r| r.len).sum();
    println!(
        "Image complete: {} ({} rescued of {}, {} unreadable in {} range(s), {})",
        report.image_path.display(),
        human_size(report.rescued),
        human_size(report.total),
        human_size(bad),
        report.bad_ranges.len(),
        human_duration(Some(report.elapsed_secs)),
    );
    println!("Map file: {}", report.map_path.display());
    Ok(if bad > 0 {
        ExitCode::from(EXIT_PROBLEMS)
    } else {
        ExitCode::SUCCESS
    })
}

fn cancelled_image() -> ExitCode {
    eprintln!("Imaging stopped. Progress was saved; re-run the same command to resume.");
    ExitCode::from(EXIT_CANCELLED)
}

fn phase_name(phase: ImagingPhase) -> &'static str {
    match phase {
        ImagingPhase::Copying => "copying ",
        ImagingPhase::Scraping => "scraping",
        ImagingPhase::Retrying => "retrying",
        ImagingPhase::Finished => "finished",
    }
}

/// Opens the source and runs the scan with a live status line.
fn scan_session(
    source: &str,
    deep: bool,
    carve: bool,
    unlisted: bool,
    cancel: &CancelToken,
) -> Result<Session> {
    let mut session = open_source(source)?;
    let opts = ScanOptions {
        detect: salvage_core::DetectOptions {
            deep,
            ..Default::default()
        },
        carve,
        carve_only_unlisted: unlisted,
        ..ScanOptions::default()
    };
    let mut status = StatusLine::new();
    let mut on_update = |u: &salvage_core::ScanUpdate| {
        let label = match u.phase {
            ScanPhase::DetectingVolumes => "detecting volumes".to_string(),
            ScanPhase::ReadingFilesystem { volume } => format!("reading volume {}", volume + 1),
            ScanPhase::DeepScan => "deep scan".to_string(),
        };
        let detail = u.progress.map_or(String::new(), |p| {
            format!(" {:5.1}%  found {}", percent(p.position, p.total), p.found)
        });
        let line = format!("{label}{detail}  {}", u.message);
        status.update(line.trim_end());
    };
    let result = session.scan(&opts, &mut on_update, cancel);
    status.finish();
    result.context("scan failed")?;
    Ok(session)
}

#[derive(Default)]
struct Counts {
    files: u64,
    deleted: u64,
    orphaned: u64,
    damaged: u64,
}

fn count_volume(vol: &MountedVolume) -> Counts {
    let mut c = Counts::default();
    for e in vol.entries().iter().filter(|e| !e.is_dir) {
        match e.state {
            EntryState::Active => c.files += 1,
            EntryState::Deleted => c.deleted += 1,
            EntryState::Orphaned => c.orphaned += 1,
        }
        if vol.damaged_bytes(e.id) > 0 {
            c.damaged += 1;
        }
    }
    c
}

pub fn scan(args: &ScanArgs, cancel: &CancelToken) -> Result<ExitCode> {
    let session = scan_session(&args.source, args.deep, args.carve, args.unlisted, cancel)?;
    let info = session.info();

    if args.json {
        let volumes: Vec<_> = session
            .volumes()
            .iter()
            .map(|v| {
                let c = count_volume(v);
                json!({
                    "volume": v.index + 1,
                    "name": v.display_name(),
                    "filesystem": v.kind.map(|k| k.display_name()),
                    "label": v.label,
                    "offset": v.detected.offset,
                    "size": v.detected.len,
                    "mounted": v.is_mounted(),
                    "error": v.error,
                    "notes": v.notes,
                    "files": c.files,
                    "deleted": c.deleted,
                    "orphaned": c.orphaned,
                    "damaged": c.damaged,
                })
            })
            .collect();
        let doc = json!({
            "source": info.description,
            "size": info.size,
            "bad_bytes": session.bad_map().total_bad_bytes(),
            "volumes": volumes,
            "carved": session.carved().len(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).context("could not encode scan")?
        );
        return Ok(ExitCode::SUCCESS);
    }

    println!("Source: {} ({})", info.description, human_size(info.size));
    let bad = session.bad_map().total_bad_bytes();
    if bad > 0 {
        println!("Unreadable data: {}", human_size(bad));
    }
    if session.volumes().is_empty() {
        println!("No volumes found.");
    }
    for v in session.volumes() {
        let c = count_volume(v);
        println!(
            "\nVolume {}: {} at offset {}, {}",
            v.index + 1,
            v.display_name(),
            v.detected.offset,
            human_size(v.detected.len)
        );
        if let Some(err) = &v.error {
            println!("  cannot read filesystem: {err}");
        }
        for note in &v.notes {
            println!("  note: {note}");
        }
        if v.is_mounted() {
            println!(
                "  files: {}  deleted: {}  orphaned: {}  damaged: {}",
                c.files, c.deleted, c.orphaned, c.damaged
            );
        }
    }
    if args.carve {
        println!("\nCarved files: {}", session.carved().len());
    }
    Ok(ExitCode::SUCCESS)
}

fn state_allowed(state: EntryState, include_deleted: bool) -> bool {
    include_deleted || state == EntryState::Active
}

/// Volumes selected by the 1-based `--volume`, or all of them.
fn chosen_volumes(session: &Session, volume: Option<u32>) -> Result<Vec<&MountedVolume>> {
    let vols: Vec<&MountedVolume> = session
        .volumes()
        .iter()
        .filter(|v| volume.is_none_or(|n| v.index + 1 == n as usize))
        .collect();
    if let (Some(n), true) = (volume, vols.is_empty()) {
        bail!("volume {n} not found; run `drivesalvage-cli scan` to see volumes");
    }
    Ok(vols)
}

/// Entries at or below any prefix, minus those already covered by a selected parent.
fn entries_under<'a>(
    vol: &'a MountedVolume,
    prefixes: &[String],
    include_deleted: bool,
) -> Vec<&'a salvage_core::FsEntry> {
    let matched: Vec<&salvage_core::FsEntry> = vol
        .entries()
        .iter()
        .filter(|e| state_allowed(e.state, include_deleted))
        .filter(|e| {
            let path = vol.path_of(e.id);
            prefixes.iter().any(|p| path_matches(&path, p))
        })
        .collect();
    let ids: HashSet<_> = matched.iter().map(|e| e.id).collect();
    matched
        .into_iter()
        .filter(|e| e.parent.is_none_or(|p| !ids.contains(&p)))
        .collect()
}

pub fn ls(args: &LsArgs, cancel: &CancelToken) -> Result<ExitCode> {
    let session = scan_session(&args.source, args.deep, false, false, cancel)?;
    let prefixes = [args
        .path
        .as_deref()
        .map(normalize_prefix)
        .unwrap_or_default()];
    let mut rows = Vec::new();
    for vol in chosen_volumes(&session, args.volume)? {
        for e in vol
            .entries()
            .iter()
            .filter(|e| state_allowed(e.state, args.deleted))
        {
            let path = vol.path_of(e.id);
            if !prefixes.iter().any(|p| path_matches(&path, p)) {
                continue;
            }
            let damaged = vol.damaged_bytes(e.id);
            rows.push(vec![
                (vol.index + 1).to_string(),
                format!("{:?}", e.state).to_lowercase(),
                if e.is_dir {
                    "<dir>".into()
                } else {
                    human_size(e.size)
                },
                if e.is_dir {
                    String::new()
                } else if damaged > 0 {
                    format!("damaged ({})", human_size(damaged))
                } else {
                    "ok".into()
                },
                if e.is_dir { format!("{path}/") } else { path },
            ]);
        }
    }
    if rows.is_empty() {
        println!("No entries found.");
    } else {
        println!(
            "{}",
            render_table(&["VOL", "STATE", "SIZE", "CONDITION", "PATH"], &rows)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn build_selection(session: &Session, args: &RecoverArgs) -> Result<Vec<FileRef>> {
    if args.paths.is_empty() && args.volume.is_none() && !args.all && !args.carve {
        bail!("nothing selected: pass --all, --volume N, --path PREFIX or --carve");
    }
    let mut selection = Vec::new();
    // --carve alone means carved files only; a path or volume narrows the filesystem part.
    let want_entries = args.all || args.volume.is_some() || !args.paths.is_empty();
    if want_entries {
        let prefixes: Vec<String> = args.paths.iter().map(|p| normalize_prefix(p)).collect();
        for vol in chosen_volumes(session, args.volume)? {
            let entries: Vec<_> = if prefixes.is_empty() {
                vol.children(None)
                    .iter()
                    .map(|&i| &vol.entries()[i])
                    .filter(|e| state_allowed(e.state, args.deleted))
                    .collect()
            } else {
                entries_under(vol, &prefixes, args.deleted)
            };
            selection.extend(entries.iter().map(|e| FileRef::Entry {
                volume: vol.index,
                id: e.id,
            }));
        }
    }
    if args.carve {
        selection.extend((0..session.carved().len()).map(|index| FileRef::Carved { index }));
    }
    if selection.is_empty() {
        bail!("nothing matched the selection");
    }
    Ok(selection)
}

pub fn recover(args: &RecoverArgs, cancel: &CancelToken) -> Result<ExitCode> {
    let session = scan_session(&args.source, args.deep, args.carve, args.unlisted, cancel)?;
    let selection = build_selection(&session, args)?;

    if let Some(device) = &session.info().device {
        salvage_core::check_destination(&args.dest_dir, Some(device), 0)
            .context("destination is not safe")?;
    }

    eprintln!(
        "Recovering {} item(s) to {}",
        selection.len(),
        args.dest_dir.display()
    );
    let mut status = StatusLine::new();
    let mut on_progress = |p: &salvage_core::RecoveryProgress| {
        status.update(&format!(
            "{}/{} files  {:5.1}%  {} of {}  {}",
            p.files_done,
            p.files_total,
            percent(p.bytes_done, p.bytes_total),
            human_size(p.bytes_done),
            human_size(p.bytes_total),
            p.current,
        ));
    };
    let result = session.recover(
        &selection,
        &args.dest_dir,
        // `repair` accepts the report as proof that the files are safe.
        &RecoverOptions {
            write_report: true,
            ..Default::default()
        },
        &mut on_progress,
        cancel,
    );
    status.finish();
    let report = result.context("recovery failed")?;

    println!(
        "Recovered {} file(s): {} intact, {} damaged, {} failed ({} written)",
        report.files.len(),
        report.intact,
        report.damaged,
        report.failed,
        human_size(report.bytes_written),
    );
    for f in report
        .files
        .iter()
        .filter(|f| !matches!(f.status, FileStatus::Intact))
    {
        match &f.status {
            FileStatus::Failed { reason } => println!("  failed:  {} ({reason})", f.source),
            status => println!("  check:   {} ({})", f.source, status.problem(human_size)),
        }
    }
    println!("Output:     {}", report.dest_dir.display());

    if !report.completed {
        let reason = report.aborted_reason.as_deref().unwrap_or("stopped");
        eprintln!("Recovery did not finish: {reason}.");
        return Ok(ExitCode::from(EXIT_CANCELLED));
    }
    Ok(if report.damaged + report.failed > 0 {
        ExitCode::from(EXIT_PROBLEMS)
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_filter() {
        assert!(state_allowed(EntryState::Active, false));
        assert!(!state_allowed(EntryState::Deleted, false));
        assert!(!state_allowed(EntryState::Orphaned, false));
        assert!(state_allowed(EntryState::Orphaned, true));
    }

    #[test]
    fn phase_names_align() {
        let widths: HashSet<usize> = [
            ImagingPhase::Copying,
            ImagingPhase::Scraping,
            ImagingPhase::Retrying,
            ImagingPhase::Finished,
        ]
        .into_iter()
        .map(|p| phase_name(p).len())
        .collect();
        assert_eq!(widths.len(), 1);
    }
}
