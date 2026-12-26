//! Step 5: copy the selected files to another disk, verify each one, and show the result.

use crate::app::{App, Source, Step};
use crate::error::UserError;
use crate::picker::Picker;
use crate::tasks::Task;
use crate::theme::{self, Palette};
use crate::widgets::{self, callout, progress};
use crate::{format, platform};
use eframe::egui::{self, vec2, Align, Label, Layout, RichText, Ui};
use salvage_core::{FileStatus, RecoverOptions, RecoveryProgress, RecoveryReport, Session};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PROBLEM_ROWS: usize = 500;

#[derive(Default)]
pub struct State {
    dest: Option<PathBuf>,
    /// `Err` holds a message explaining why the folder cannot be used.
    check: Option<Result<(), String>>,
    picker: Option<Picker>,
    task: Option<Task<RecoveryProgress, RecoveryReport>>,
    progress: Option<RecoveryProgress>,
    report: Option<RecoveryReport>,
}

impl State {
    pub fn running(&self) -> bool {
        self.task.is_some()
    }

    pub fn cancel(&self) {
        if let Some(t) = &self.task {
            t.cancel.cancel();
        }
    }

    /// The last finished recovery run, used to authorize repairing the drive.
    pub fn report(&self) -> Option<&RecoveryReport> {
        self.report.as_ref()
    }
}

fn validate(dest: &Path, session: &Session, bytes: u64) -> Result<(), String> {
    salvage_core::check_destination(dest, session.info().device.as_ref(), bytes)
        .map_err(|e| crate::error::verbatim(&e))
}

pub fn poll(app: &mut App) {
    if let Some(picker) = &app.recover.picker {
        if let Some(choice) = picker.poll() {
            app.recover.picker = None;
            if let (Some(dest), Some(session)) = (choice, app.session.clone()) {
                let (_, bytes) = app.select.summary(&session);
                app.recover.check = Some(validate(&dest, &session, bytes));
                app.recover.dest = Some(dest);
            }
        }
    }

    let Some(task) = &mut app.recover.task else {
        return;
    };
    let mut latest = None;
    let Some(result) = task.poll(|p| latest = Some(p)) else {
        if latest.is_some() {
            app.recover.progress = latest;
        }
        return;
    };
    app.recover.task = None;
    match result {
        Ok(report) => {
            log::info!(
                "recovery finished: {} intact, {} damaged, {} failed, completed={}",
                report.intact,
                report.damaged,
                report.failed,
                report.completed
            );
            app.recover.report = Some(report);
        }
        Err(e) => app.show_job_error("Recovering files", e),
    }
}

fn start(app: &mut App) {
    let (Some(dest), Some(session)) = (app.recover.dest.clone(), app.session.clone()) else {
        return;
    };
    let selection = app.select.selection();
    if selection.is_empty() {
        return;
    }
    let (_, bytes) = app.select.summary(&session);
    if let Err(msg) = validate(&dest, &session, bytes) {
        app.recover.check = Some(Err(msg));
        return;
    }
    app.recover.report = None;
    app.recover.progress = None;
    let session: Arc<Session> = session;
    app.recover.task = Some(Task::spawn(&app.ctx, "recover", move |rep, cancel| {
        session.recover(
            &selection,
            &dest,
            &RecoverOptions::default(),
            &mut |p| rep.progress(p.clone()),
            cancel,
        )
    }));
}

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::page_header(
        ui,
        "Recover your files",
        "Files are copied to a folder on a different disk. Each copy is read back and checked \
         against what was read from the drive, and files that need a closer look are listed.",
    );
    let Some(session) = app.session.clone() else {
        callout::info(ui, "Scan a drive first.");
        return;
    };
    let (files, bytes) = app.select.summary(&session);

    if let Some(task) = &app.recover.task {
        running_view(
            ui,
            &p,
            app.recover.progress.as_ref(),
            task.cancel.is_cancelled(),
        );
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let stopping = task.cancel.is_cancelled();
            if ui
                .add_enabled(!stopping, egui::Button::new("Stop"))
                .clicked()
            {
                task.cancel.cancel();
            }
            ui.label(theme::muted("Files already copied are kept.", &p));
        });
        return;
    }

    if let Some(report) = app.recover.report.clone() {
        results(app, ui, &p, &report);
        ui.add_space(22.0);
        ui.separator();
        ui.add_space(10.0);
        ui.label(theme::section("Recover more files", &p));
        ui.add_space(6.0);
    }

    if files == 0 {
        callout::info(
            ui,
            "No files are selected. Go back to \"Select files\" and tick what you need.",
        );
        if ui.button("Select files").clicked() {
            app.go(Step::Select);
        }
        return;
    }

    widgets::card(ui, |ui| {
        ui.label(theme::section("Where should the files go?", &p));
        ui.add_space(4.0);
        widgets::wrapped(
            ui,
            format!(
                "{} files ({}) are selected. Choose a folder on a different disk with enough free space. \
                 A new folder named after today's date is created inside it.",
                format::count(files),
                format::size(bytes)
            ),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let picking = app.recover.picker.is_some();
            if ui
                .add_enabled(
                    !picking,
                    egui::Button::new("Choose folder...").min_size(vec2(0.0, 32.0)),
                )
                .clicked()
            {
                app.recover.picker = Some(Picker::folder(
                    &app.ctx,
                    "Choose where to save the recovered files",
                ));
            }
            match &app.recover.dest {
                Some(d) => {
                    ui.label(
                        RichText::new(format::shorten_middle(&d.display().to_string(), 70))
                            .strong(),
                    );
                    if let Some(free) = platform::free_space(d) {
                        ui.label(theme::muted(format!("{} free", format::size(free)), &p));
                    }
                }
                None => {
                    ui.label(theme::muted("No folder chosen yet", &p));
                }
            }
        });
        if let Some(Err(msg)) = &app.recover.check {
            ui.add_space(8.0);
            callout::show(
                ui,
                callout::Kind::Error,
                Some("This folder cannot be used"),
                msg,
                None,
            );
        }
    });

    ui.add_space(16.0);
    let ready = matches!(app.recover.check, Some(Ok(())));
    let mut go = false;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(ready, |ui| {
            if widgets::primary_button(ui, &format!("Recover {} files", format::count(files)))
                .clicked()
            {
                go = true;
            }
        });
    });
    if go {
        start(app);
    }
}

fn running_view(ui: &mut Ui, p: &Palette, pr: Option<&RecoveryProgress>, stopping: bool) {
    widgets::card(ui, |ui| {
        let Some(pr) = pr else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Preparing...");
            });
            return;
        };
        ui.label(theme::section(
            if stopping {
                "Stopping after the current file..."
            } else {
                "Copying and checking files"
            },
            p,
        ));
        ui.add_space(8.0);
        progress::bar(ui, format::percent(pr.bytes_done, pr.bytes_total));
        ui.add_space(8.0);
        ui.add(Label::new(theme::muted(&pr.current, p)).truncate());
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            progress::stat(
                ui,
                &format!(
                    "{} / {}",
                    format::count(pr.files_done),
                    format::count(pr.files_total)
                ),
                "files",
                p.text,
            );
            ui.add_space(24.0);
            progress::stat(
                ui,
                &format!(
                    "{} / {}",
                    format::size(pr.bytes_done),
                    format::size(pr.bytes_total)
                ),
                "copied",
                p.text,
            );
        });
    });
}

fn results(app: &mut App, ui: &mut Ui, p: &Palette, report: &RecoveryReport) {
    let total = report.intact + report.damaged + report.failed;
    if let Some(reason) = &report.aborted_reason {
        callout::show(
            ui,
            callout::Kind::Error,
            Some("Recovery stopped early"),
            &format!("{reason}. Files copied before this point are kept and listed in the report."),
            None,
        );
    } else if !report.completed {
        callout::show(
            ui,
            callout::Kind::Info,
            Some("Recovery stopped"),
            "You stopped the recovery. Files copied so far are kept.",
            None,
        );
    } else if report.damaged == 0 && report.failed == 0 {
        callout::show(
            ui,
            callout::Kind::Success,
            Some("All files recovered"),
            &format!(
                "{} files were copied, and every copy matches what was read from the drive.",
                format::count(total)
            ),
            None,
        );
    } else {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("Recovery finished, some files need attention"),
            "These files were copied, but part of each was unreadable or overwritten, or its \
             location is uncertain. Open them before relying on them; the reasons are listed below.",
            None,
        );
    }
    ui.add_space(12.0);

    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            progress::stat(ui, &format::count(report.intact), "complete", p.ok);
            ui.add_space(28.0);
            progress::stat(
                ui,
                &format::count(report.damaged),
                "need attention",
                if report.damaged > 0 { p.warn } else { p.muted },
            );
            ui.add_space(28.0);
            progress::stat(
                ui,
                &format::count(report.failed),
                "not recovered",
                if report.failed > 0 { p.bad } else { p.muted },
            );
            ui.add_space(28.0);
            progress::stat(ui, &format::size(report.bytes_written), "written", p.text);
        });
        ui.add_space(10.0);
        ui.label(theme::muted(
            format!("Saved in {}", report.dest_dir.display()),
            p,
        ));
        ui.add_space(10.0);
        let mut open = None;
        ui.horizontal(|ui| {
            if widgets::primary_button(ui, "Open folder").clicked() {
                open = Some(report.dest_dir.clone());
            }
            if report.report_html.exists() && widgets::secondary_button(ui, "Open report").clicked()
            {
                open = Some(report.report_html.clone());
            }
        });
        if let Some(path) = open {
            if let Err(e) = platform::open_path(&path) {
                app.show_error(UserError::from_io("Opening the folder", &e));
            }
        }
    });

    let problems: Vec<_> = report
        .files
        .iter()
        .filter(|f| f.status != FileStatus::Intact)
        .collect();
    if !problems.is_empty() {
        ui.add_space(12.0);
        egui::CollapsingHeader::new(format!(
            "Files that need attention ({})",
            format::count(problems.len() as u64)
        ))
        .default_open(problems.len() <= 20)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for f in problems.iter().take(PROBLEM_ROWS) {
                        ui.horizontal(|ui| {
                            let (text, color) = match &f.status {
                                FileStatus::Failed { reason } => {
                                    (format!("Not recovered: {reason}"), p.bad)
                                }
                                FileStatus::Unconfirmed => {
                                    (format!("Check: {}", f.status.problem(format::size)), p.warn)
                                }
                                status => {
                                    (format!("Damaged: {}", status.problem(format::size)), p.warn)
                                }
                            };
                            ui.add_sized(
                                [260.0, 20.0],
                                Label::new(RichText::new(text).color(color)).truncate(),
                            );
                            ui.add(Label::new(&f.source).truncate());
                        });
                    }
                    if problems.len() > PROBLEM_ROWS {
                        ui.label(theme::muted(
                            format!(
                                "...and {} more. See the report for the full list.",
                                problems.len() - PROBLEM_ROWS
                            ),
                            p,
                        ));
                    }
                });
        });
    }

    if matches!(app.source, Some(Source::Device(_))) && report.completed {
        ui.add_space(16.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if widgets::secondary_button(ui, "Next: fix the drive (optional)").clicked() {
                app.go(Step::Repair);
            }
        });
    }
}
