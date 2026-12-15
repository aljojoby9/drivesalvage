//! Step 6 (optional): repair or erase the drive, only once the user's files are safe.
//!
//! This is the only screen in DriveSalvage that can change a drive. It is unlocked by a
//! [`RepairAuthorization`], which the core only grants after a completed recovery or a
//! complete safety copy of this exact device.

use crate::app::{App, Source, Step};
use crate::tasks::Task;
use crate::theme::{self, Palette};
use crate::widgets::{self, callout};
use eframe::egui::{self, Align, Layout, RichText, TextEdit, Ui};
use salvage_core::{DeviceInfo, FormatFs, RepairAction, RepairAuthorization, RepairOutcome};

const ERASE_WORD: &str = "ERASE";

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Choice {
    #[default]
    CheckAndFix,
    Reformat,
}

pub struct State {
    choice: Choice,
    fs: FormatFs,
    label: String,
    understood: bool,
    confirm_text: String,
    task: Option<Task<String, RepairOutcome>>,
    log: Vec<String>,
    outcome: Option<RepairOutcome>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            choice: Choice::default(),
            fs: FormatFs::ExFat,
            label: "USB DRIVE".into(),
            understood: false,
            confirm_text: String::new(),
            task: None,
            log: Vec::new(),
            outcome: None,
        }
    }
}

impl State {
    pub fn running(&self) -> bool {
        self.task.is_some()
    }

    fn action(&self) -> RepairAction {
        match self.choice {
            Choice::CheckAndFix => RepairAction::CheckAndFix,
            Choice::Reformat => RepairAction::Reformat {
                fs: self.fs,
                label: self.label.clone(),
            },
        }
    }

    fn confirmed(&self) -> bool {
        match self.choice {
            Choice::CheckAndFix => self.understood,
            Choice::Reformat => self.understood && self.confirm_text.trim() == ERASE_WORD,
        }
    }
}

fn device(app: &App) -> Option<DeviceInfo> {
    match &app.source {
        Some(Source::Device(d)) => Some(d.clone()),
        _ => None,
    }
}

fn authorization(app: &App, dev: &DeviceInfo) -> Option<RepairAuthorization> {
    let from_recovery = app
        .recover
        .report()
        .and_then(|r| RepairAuthorization::from_recovery(dev, r).ok());
    from_recovery.or_else(|| {
        app.imaging_report
            .as_ref()
            .and_then(|r| RepairAuthorization::from_image(dev, r).ok())
    })
}

fn fs_name(fs: FormatFs) -> &'static str {
    match fs {
        FormatFs::ExFat => "exFAT (recommended, works on Windows and Mac)",
        FormatFs::Fat32 => "FAT32 (older devices, files up to 4 GB)",
        FormatFs::Ntfs => "NTFS (Windows only)",
    }
}

pub fn poll(app: &mut App) {
    let Some(task) = &mut app.repair.task else {
        return;
    };
    let mut lines = Vec::new();
    let result = task.poll(|line| lines.push(line));
    app.repair.log.extend(lines);
    let Some(result) = result else { return };
    app.repair.task = None;
    match result {
        Ok(outcome) => {
            log::info!("repair finished: success={}", outcome.success);
            app.repair.outcome = Some(outcome);
        }
        Err(e) => app.show_job_error("Fixing the drive", e),
    }
}

fn start(app: &mut App, dev: DeviceInfo, auth: RepairAuthorization) {
    // A session reading the device directly holds an open handle to it, which would make
    // the repair tools fail to lock the volume. Image-backed sessions can stay open.
    if app
        .session
        .as_ref()
        .is_some_and(|s| s.info().image_path.is_none())
    {
        app.session = None;
        app.reached = app.reached.min(Step::Scan.index());
    }
    let action = app.repair.action();
    app.repair.log.clear();
    app.repair.outcome = None;
    app.repair.task = Some(Task::spawn(&app.ctx, "repair", move |rep, _| {
        salvage_core::repair_device(&dev, &action, &auth, &mut |line| {
            rep.always(line.to_owned())
        })
    }));
}

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::page_header(
        ui,
        "Fix the drive (optional)",
        "Your recovered files are already safe on another disk. If you want to keep using this \
         drive, DriveSalvage can ask your computer to repair it, or erase it so it works like new.",
    );
    let Some(dev) = device(app) else {
        callout::info(ui, "This step only applies to drives. You opened a disk image, which DriveSalvage never changes.");
        return;
    };
    if dev.is_system {
        callout::show(
            ui,
            callout::Kind::Error,
            Some("This is the computer's own system disk"),
            "DriveSalvage never repairs or erases the disk your computer is running from.",
            None,
        );
        return;
    }

    if app.repair.task.is_some() {
        running_view(ui, &p, &app.repair.log);
        return;
    }
    if let Some(outcome) = app.repair.outcome.clone() {
        outcome_view(ui, &p, &outcome, &app.repair.log);
        ui.add_space(18.0);
    }

    let Some(auth) = authorization(app, &dev) else {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("Recover your files first"),
            "Repairing or erasing a drive can make the files on it impossible to get back. This step \
             unlocks after a recovery from this drive has finished, or after a complete safety copy.",
            None,
        );
        ui.add_space(10.0);
        if ui.button("Go to Select files").clicked() {
            app.go(Step::Select);
        }
        return;
    };

    widgets::card(ui, |ui| {
        ui.label(theme::section(
            format!("What should be done to {}?", dev.model),
            &p,
        ));
        ui.add_space(8.0);
        let st = &mut app.repair;
        let before = st.choice;
        ui.radio_value(
            &mut st.choice,
            Choice::CheckAndFix,
            RichText::new("Check and fix errors").strong(),
        );
        ui.indent("check-help", |ui| {
            widgets::wrapped(
                ui,
                theme::muted(
                    if cfg!(windows) {
                        "Runs Windows' own disk check (chkdsk) on the drive. Usually keeps the files on it, \
                         but damaged files may be removed or moved to a FOUND folder."
                    } else {
                        "Runs macOS's own disk check (First Aid). Usually keeps the files on it, \
                         but damaged files may be removed."
                    },
                    &p,
                ),
            );
        });
        ui.add_space(6.0);
        ui.radio_value(
            &mut st.choice,
            Choice::Reformat,
            RichText::new("Erase and start fresh").strong(),
        );
        ui.indent("erase-help", |ui| {
            widgets::wrapped(
                ui,
                theme::muted(
                    "Deletes everything on the drive and creates a new, empty volume. Best for drives \
                     that keep failing the check. A drive with physical damage may still fail later.",
                    &p,
                ),
            );
            if st.choice == Choice::Reformat {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Format:");
                    egui::ComboBox::from_id_salt("format-fs").selected_text(fs_name(st.fs)).width(320.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut st.fs, FormatFs::ExFat, fs_name(FormatFs::ExFat));
                        ui.selectable_value(&mut st.fs, FormatFs::Fat32, fs_name(FormatFs::Fat32));
                        if cfg!(windows) {
                            ui.selectable_value(&mut st.fs, FormatFs::Ntfs, fs_name(FormatFs::Ntfs));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.add(TextEdit::singleline(&mut st.label).char_limit(32).desired_width(200.0));
                });
            }
        });
        if st.choice != before {
            st.understood = false;
            st.confirm_text.clear();
        }
    });

    ui.add_space(12.0);
    let action = app.repair.action();
    let plan = salvage_core::plan_repair(&dev, &action);
    match &plan {
        Ok(steps) => {
            egui::CollapsingHeader::new("Show exactly what will run").show(ui, |ui| {
                for s in steps {
                    ui.label(RichText::new(&s.description).strong());
                    let mut cmd = format!("{} {}", s.program, s.args.join(" "));
                    if let Some(script) = &s.script {
                        cmd.push_str("\n\n");
                        cmd.push_str(&script.replace("\r\n", "\n"));
                    }
                    ui.label(RichText::new(cmd).monospace().size(12.5));
                    ui.add_space(6.0);
                }
            });
        }
        Err(e) => {
            callout::show(
                ui,
                callout::Kind::Error,
                Some("This cannot be done on this drive"),
                &crate::error::verbatim(e),
                None,
            );
            return;
        }
    }

    ui.add_space(12.0);
    let st = &mut app.repair;
    let erase = st.choice == Choice::Reformat;
    if erase {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("Everything on this drive will be deleted"),
            &format!(
                "This includes any files you did not recover. {} ({}) will be erased.",
                dev.model,
                crate::format::size(dev.size)
            ),
            None,
        );
        ui.add_space(8.0);
    }
    ui.checkbox(
        &mut st.understood,
        "My files are recovered and I have checked them in the recovery folder",
    );
    if erase {
        ui.horizontal(|ui| {
            ui.label(format!("Type {ERASE_WORD} to confirm:"));
            ui.add(TextEdit::singleline(&mut st.confirm_text).desired_width(120.0));
        });
    }
    ui.add_space(12.0);
    let ready = st.confirmed();
    let mut go = false;
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.add_enabled_ui(ready, |ui| {
            let clicked = if erase {
                widgets::danger_button(ui, "Erase the drive").clicked()
            } else {
                widgets::primary_button(ui, "Check and fix").clicked()
            };
            go = clicked;
        });
    });
    if go {
        app.repair.understood = false;
        app.repair.confirm_text.clear();
        start(app, dev, auth);
    }
}

fn log_view(ui: &mut Ui, log: &[String]) {
    egui::ScrollArea::vertical()
        .max_height(280.0)
        .auto_shrink([false, true])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for line in log {
                ui.label(RichText::new(line).monospace().size(12.5));
            }
        });
}

fn running_view(ui: &mut Ui, p: &Palette, log: &[String]) {
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(theme::section("Working on the drive...", p));
        });
        ui.add_space(4.0);
        widgets::wrapped(
            ui,
            theme::muted(
                "Do not unplug the drive or close DriveSalvage until this finishes.",
                p,
            ),
        );
        ui.add_space(8.0);
        log_view(ui, log);
    });
}

fn outcome_view(ui: &mut Ui, p: &Palette, outcome: &RepairOutcome, log: &[String]) {
    if outcome.success {
        callout::show(ui, callout::Kind::Success, Some("Done"), "The drive was processed successfully. You can unplug it safely from the system tray or Finder.", None);
    } else {
        callout::show(
            ui,
            callout::Kind::Error,
            Some("The repair did not finish successfully"),
            "The system tool reported a problem; see the log below. If the drive keeps failing, it is \
             probably physically worn out and should be replaced.",
            None,
        );
    }
    ui.add_space(8.0);
    egui::CollapsingHeader::new(RichText::new("Log").color(p.muted))
        .default_open(!outcome.success)
        .show(ui, |ui| log_view(ui, log));
}
