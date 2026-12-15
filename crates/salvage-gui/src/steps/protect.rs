//! Step 2: make a read-only safety image of the drive before anything else touches it.

use crate::app::{App, OpenRequest, Source};
use crate::error::UserError;
use crate::picker::Picker;
use crate::tasks::Task;
use crate::theme::{self, Palette};
use crate::widgets::{self, callout, progress};
use crate::{format, platform};
use eframe::egui::{self, vec2, Align, Layout, RichText, Ui};
use salvage_core::{DeviceInfo, ImagingOptions, ImagingPhase, ImagingProgress, ImagingReport};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct State {
    dest: Option<PathBuf>,
    /// `Err` holds a message explaining why the folder cannot be used.
    check: Option<Result<(), String>>,
    picker: Option<Picker>,
    task: Option<Task<ImagingProgress, ImagingReport>>,
    progress: Option<ImagingProgress>,
    outcome: Option<ImagingReport>,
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
}

fn device(app: &App) -> Option<DeviceInfo> {
    match &app.source {
        Some(Source::Device(d)) => Some(d.clone()),
        _ => None,
    }
}

/// A stable name per drive, so choosing the same folder again resumes the copy.
fn image_path(dest: &Path, dev: &DeviceInfo) -> PathBuf {
    let model: String = dev
        .model
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let model = model.trim();
    let model = if model.is_empty() { "Drive" } else { model };
    dest.join(format!(
        "DriveSalvage copy - {model} ({}).img",
        format::size(dev.size).replace(' ', "")
    ))
}

fn resumable(path: &Path) -> bool {
    path.exists() && salvage_core::map_path_for(path).exists()
}

fn validate(dest: &Path, dev: &DeviceInfo) -> Result<(), String> {
    let needed = if resumable(&image_path(dest, dev)) {
        0
    } else {
        dev.size
    };
    salvage_core::check_destination(dest, Some(dev), needed).map_err(|e| crate::error::verbatim(&e))
}

pub fn poll(app: &mut App) {
    if let Some(picker) = &app.protect.picker {
        if let Some(choice) = picker.poll() {
            app.protect.picker = None;
            if let (Some(dest), Some(dev)) = (choice, device(app)) {
                app.protect.check = Some(validate(&dest, &dev));
                app.protect.dest = Some(dest);
            }
        }
    }

    let Some(task) = &mut app.protect.task else {
        return;
    };
    let mut latest = None;
    let Some(result) = task.poll(|p| latest = Some(p)) else {
        if latest.is_some() {
            app.protect.progress = latest;
        }
        return;
    };
    app.protect.task = None;
    match result {
        Ok(report) => {
            if report.complete {
                app.imaging_report = Some(report.clone());
                if let Some(dev) = device(app) {
                    app.begin_open(OpenRequest::Image {
                        path: report.image_path.clone(),
                        origin: Some(dev),
                    });
                }
            }
            app.protect.outcome = Some(report);
        }
        Err(e) => app.show_job_error("Making the safety copy", e),
    }
}

fn start(app: &mut App) {
    let (Some(dest), Some(dev)) = (app.protect.dest.clone(), device(app)) else {
        return;
    };
    if let Err(msg) = validate(&dest, &dev) {
        app.protect.check = Some(Err(msg));
        return;
    }
    let path = image_path(&dest, &dev);
    app.protect.outcome = None;
    app.protect.progress = None;
    app.protect.task = Some(Task::spawn(&app.ctx, "imaging", move |rep, cancel| {
        salvage_core::create_image(
            &dev,
            &path,
            &ImagingOptions::default(),
            &mut |p| rep.progress(p.clone()),
            cancel,
        )
    }));
}

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::page_header(
        ui,
        "Make a safety copy first",
        "A failing drive can get worse every time it is read. DriveSalvage copies it once, \
         sector by sector, into a file on another disk, and recovers your files from that copy.",
    );
    let Some(dev) = device(app) else {
        callout::info(
            ui,
            "This step only applies to drives. Disk images are already copies.",
        );
        return;
    };

    if let Some(task) = &app.protect.task {
        running_view(
            ui,
            &p,
            app.protect.progress.as_ref(),
            task.cancel.is_cancelled(),
        );
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let stopping = task.cancel.is_cancelled();
            if ui
                .add_enabled(!stopping, egui::Button::new("Pause"))
                .clicked()
            {
                task.cancel.cancel();
            }
            ui.label(theme::muted(
                "Pausing keeps everything copied so far. Choose the same folder later to continue.",
                &p,
            ));
        });
        return;
    }

    if let Some(report) = app.protect.outcome.clone() {
        outcome_view(app, ui, &report);
        ui.add_space(18.0);
    }

    widgets::card(ui, |ui| {
        ui.label(theme::section("Where should the copy go?", &p));
        ui.add_space(4.0);
        widgets::wrapped(
            ui,
            format!(
                "Choose a folder on a different disk with at least {} free. Never choose a folder on the damaged drive.",
                format::size(dev.size)
            ),
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let picking = app.protect.picker.is_some();
            if ui
                .add_enabled(
                    !picking,
                    egui::Button::new("Choose folder...").min_size(vec2(0.0, 32.0)),
                )
                .clicked()
            {
                app.protect.picker = Some(Picker::folder(
                    &app.ctx,
                    "Choose where to save the safety copy",
                ));
            }
            match &app.protect.dest {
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
        if let (Some(dest), Some(Ok(()))) = (&app.protect.dest, &app.protect.check) {
            if resumable(&image_path(dest, &dev)) {
                ui.add_space(8.0);
                callout::info(ui, "An unfinished copy of this drive is in this folder. Starting will continue it.");
            }
        }
        if let Some(Err(msg)) = &app.protect.check {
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
    let ready = matches!(app.protect.check, Some(Ok(()))) && app.opening_description().is_none();
    let mut start_clicked = false;
    let mut skip_clicked = false;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(ready, |ui| {
            if widgets::primary_button(ui, "Start safety copy").clicked() {
                start_clicked = true;
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled(
                    app.opening_description().is_none(),
                    egui::Button::new("Skip and read the drive directly"),
                )
                .on_hover_text(
                    "Still read-only, but a failing drive is read more than once. \
                     Use this when there is no space for a copy.",
                )
                .clicked()
            {
                skip_clicked = true;
            }
        });
    });
    if let Some(text) = app.opening_description() {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(text);
        });
    }

    if start_clicked {
        start(app);
    } else if skip_clicked {
        app.begin_open(OpenRequest::Device(dev));
    }
}

fn phase_text(phase: ImagingPhase) -> &'static str {
    match phase {
        ImagingPhase::Copying => "Copying everything that reads easily",
        ImagingPhase::Scraping => "Going back for hard-to-read areas, one sector at a time",
        ImagingPhase::Retrying => "Trying unreadable sectors once more",
        ImagingPhase::Finished => "Finished",
    }
}

fn running_view(ui: &mut Ui, p: &Palette, progress: Option<&ImagingProgress>, stopping: bool) {
    widgets::card(ui, |ui| {
        let Some(pr) = progress else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Opening the drive...");
            });
            return;
        };
        let title = if stopping {
            "Pausing safely..."
        } else {
            phase_text(pr.phase)
        };
        ui.label(theme::section(title, p));
        ui.add_space(8.0);
        progress::bar(ui, format::percent(pr.rescued + pr.bad, pr.total));
        ui.add_space(10.0);
        progress::health_strip(ui, pr.rescued, pr.bad, pr.total);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            progress::stat(ui, &format::size(pr.rescued), "copied", p.ok);
            ui.add_space(24.0);
            progress::stat(
                ui,
                &format::size(pr.bad),
                "unreadable",
                if pr.bad > 0 { p.bad } else { p.muted },
            );
            ui.add_space(24.0);
            progress::stat(ui, &format::size(pr.pending), "still to read", p.text);
            ui.add_space(24.0);
            progress::stat(ui, &format::speed(pr.bytes_per_sec), "speed", p.text);
            if let Some(eta) = format::eta(pr.pending, pr.bytes_per_sec) {
                ui.add_space(24.0);
                progress::stat(ui, &eta, "remaining", p.text);
            }
        });
    });
}

fn outcome_view(app: &mut App, ui: &mut Ui, report: &ImagingReport) {
    let bad: u64 = report.bad_ranges.iter().map(|r| r.len).sum();
    if report.complete && bad == 0 {
        callout::show(
            ui,
            callout::Kind::Success,
            Some("Safety copy complete"),
            "Every sector was copied. Opening the copy...",
            None,
        );
    } else if report.complete {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("Safety copy complete, with unreadable areas"),
            &format!(
                "{} could not be read and is filled with zeros in the copy. Files that used those areas \
                 will be marked \"Damaged\" so you know which ones to check. Opening the copy...",
                format::size(bad)
            ),
            None,
        );
    } else {
        callout::show(
            ui,
            callout::Kind::Info,
            Some("Safety copy paused"),
            &format!(
                "{} of {} copied. Start again with the same folder to continue where it stopped, \
                 or recover from what has been copied so far (anything not yet copied is treated as damaged).",
                format::size(report.rescued),
                format::size(report.total)
            ),
            None,
        );
        ui.add_space(8.0);
        let path = report.image_path.clone();
        if ui
            .add_enabled(
                app.opening_description().is_none(),
                egui::Button::new("Use the partial copy"),
            )
            .clicked()
        {
            if let Some(dev) = device(app) {
                app.begin_open(OpenRequest::Image {
                    path,
                    origin: Some(dev),
                });
            }
        }
    }
    if !report.complete {
        return;
    }
    if app.opening_description().is_none() && app.session.is_none() {
        // Opening finished with an error (shown as a dialog); let the user retry.
        if ui.button("Open the copy").clicked() {
            if let Some(dev) = device(app) {
                app.begin_open(OpenRequest::Image {
                    path: report.image_path.clone(),
                    origin: Some(dev),
                });
            } else {
                app.show_error(UserError::new(
                    "No drive selected",
                    "Go back to the first step and choose the drive.",
                    "",
                ));
            }
        }
    }
}
