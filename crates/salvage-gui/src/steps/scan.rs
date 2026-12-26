//! Step 3: find partitions and files, optionally with a deep (content) scan.

use crate::app::{App, Step};
use crate::error::UserError;
use crate::format;
use crate::tasks::{JobError, Task};
use crate::theme::{self, Palette};
use crate::widgets::{self, callout, progress};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use salvage_core::{SalvageError, ScanOptions, ScanPhase, ScanUpdate, Session};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct State {
    deep: bool,
    only_unlisted: bool,
    /// The session moves into the worker while scanning and comes back with the result.
    task: Option<Task<ScanUpdate, (Session, Option<SalvageError>)>>,
    last: Option<ScanUpdate>,
    finished: bool,
    stopped_early: bool,
    /// How many files of each kind the deep scan found.
    carved_summary: String,
    /// When and where the current phase started, for the time estimate.
    pace: Option<(ScanPhase, Instant, u64)>,
}

/// Rates from the first moments of a scan are mostly noise.
const MIN_PACE: Duration = Duration::from_secs(3);

impl State {
    fn track_pace(&mut self, update: &ScanUpdate) {
        let position = update.progress.map_or(0, |p| p.position);
        if self.pace.is_none_or(|(phase, ..)| phase != update.phase) {
            self.pace = Some((update.phase, Instant::now(), position));
        }
    }

    /// Reading speed and time left, once there is enough to go on.
    fn estimate(&self) -> Option<String> {
        let now = self.last.as_ref()?.progress?;
        let (_, since, from) = self.pace?;
        let elapsed = since.elapsed();
        if elapsed < MIN_PACE {
            return None;
        }
        let rate = now.position.saturating_sub(from) as f64 / elapsed.as_secs_f64();
        let left = format::eta(now.total.saturating_sub(now.position), rate)?;
        Some(format!("{}, about {left} left", format::speed(rate)))
    }

    pub fn running(&self) -> bool {
        self.task.is_some()
    }

    pub fn cancel(&self) {
        if let Some(t) = &self.task {
            t.cancel.cancel();
        }
    }
}

fn summarize_carved(session: &Session) -> String {
    let mut by_kind: BTreeMap<&str, u64> = BTreeMap::new();
    for c in session.carved() {
        *by_kind.entry(salvage_core::carved_label(c)).or_default() += 1;
    }
    let kinds: Vec<String> = by_kind
        .iter()
        .map(|(kind, n)| format!("{} {kind}", format::count(*n)))
        .collect();
    kinds.join(", ")
}

pub fn poll(app: &mut App) {
    let Some(task) = &mut app.scan.task else {
        return;
    };
    let mut latest = None;
    let Some(result) = task.poll(|u| latest = Some(u)) else {
        if let Some(update) = latest {
            app.scan.track_pace(&update);
            app.scan.last = Some(update);
        }
        return;
    };
    app.scan.task = None;
    app.select = crate::steps::select::State::default();
    match result {
        Ok((session, err)) => {
            app.scan.carved_summary = summarize_carved(&session);
            app.session = Some(Arc::new(session));
            app.scan.finished = true;
            match err {
                None => {}
                Some(SalvageError::Cancelled) => app.scan.stopped_early = true,
                Some(e) => app.show_job_error("Scanning", JobError::Failed(e)),
            }
        }
        Err(e) => {
            // The session was lost with the worker; the user has to reopen the source.
            app.show_job_error("Scanning", e);
            app.reset_workflow();
            app.go(Step::Source);
        }
    }
}

fn start(app: &mut App) {
    let Some(arc) = app.session.take() else {
        return;
    };
    let mut session = match Arc::try_unwrap(arc) {
        Ok(s) => s,
        Err(arc) => {
            app.session = Some(arc);
            app.show_error(UserError::new(
                "Please wait",
                "Another operation is still using the drive. Try again when it has finished.",
                "session is shared",
            ));
            return;
        }
    };
    let opts = ScanOptions {
        carve: app.scan.deep,
        carve_only_unlisted: app.scan.only_unlisted,
        detect: salvage_core::DetectOptions {
            deep: app.scan.deep,
            ..Default::default()
        },
        ..Default::default()
    };
    app.scan.finished = false;
    app.scan.stopped_early = false;
    app.scan.last = None;
    app.scan.pace = None;
    app.scan.task = Some(Task::spawn(&app.ctx, "scan", move |rep, cancel| {
        let err = session
            .scan(&opts, &mut |u| rep.progress(u.clone()), cancel)
            .err();
        Ok((session, err))
    }));
}

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::page_header(
        ui,
        "Find your files",
        "DriveSalvage reads the drive's folders, including deleted files and partitions that no longer show up.",
    );

    if let Some(task) = &app.scan.task {
        widgets::card(ui, |ui| {
            let message = app
                .scan
                .last
                .as_ref()
                .map(|u| u.message.as_str())
                .unwrap_or("Starting...");
            let stopping = task.cancel.is_cancelled();
            ui.label(theme::section(
                if stopping { "Stopping..." } else { message },
                &p,
            ));
            ui.add_space(8.0);
            match app.scan.last.as_ref().and_then(|u| u.progress) {
                Some(pr) if pr.total > 0 => {
                    progress::bar(ui, format::percent(pr.position, pr.total));
                    ui.add_space(6.0);
                    let found = if matches!(
                        app.scan.last.as_ref().map(|u| u.phase),
                        Some(ScanPhase::DeepScan)
                    ) {
                        format!(", {} files found", format::count(pr.found))
                    } else {
                        String::new()
                    };
                    ui.label(theme::muted(
                        format!(
                            "{} of {} read{found}",
                            format::size(pr.position),
                            format::size(pr.total)
                        ),
                        &p,
                    ));
                    if let Some(text) = app.scan.estimate() {
                        ui.label(theme::muted(text, &p));
                    }
                }
                _ => progress::indeterminate(ui),
            }
        });
        ui.add_space(12.0);
        let stopping = task.cancel.is_cancelled();
        if ui
            .add_enabled(!stopping, egui::Button::new("Stop"))
            .clicked()
        {
            task.cancel.cancel();
        }
        return;
    }

    if app.session.is_none() {
        callout::info(ui, "Choose a drive or disk image first.");
        return;
    }

    if !app.scan.finished {
        widgets::card(ui, |ui| {
            ui.checkbox(&mut app.scan.deep, RichText::new("Deep scan").strong());
            ui.indent("deep-help", |ui| {
                widgets::wrapped(
                    ui,
                    RichText::new(
                        "Also reads every sector to find lost partitions and files by their content \
                         (photos, documents, videos...). Use it when the drive was formatted or a quick \
                         scan finds nothing. It takes as long as reading the whole drive.",
                    )
                    .color(p.muted),
                );
                if app.scan.deep {
                    ui.add_space(8.0);
                    ui.checkbox(
                        &mut app.scan.only_unlisted,
                        "Faster: skip the space of files already found",
                    );
                    widgets::wrapped(
                        ui,
                        RichText::new(
                            "Saves the most time on a nearly full drive. Good for files deleted by \
                             mistake. Leave it off if the drive is damaged or was formatted, because \
                             files could be missed.",
                        )
                        .color(p.muted),
                    );
                }
            });
        });
        ui.add_space(16.0);
        if widgets::primary_button(ui, "Start scan").clicked() {
            start(app);
        }
        return;
    }

    let Some(session) = app.session.clone() else {
        return;
    };
    let rescan = results(app, ui, &p, &session);
    // `start` needs sole ownership of the session.
    drop(session);
    if rescan {
        app.scan.deep = true;
        start(app);
    }
}

/// Returns true when the user asked to scan again.
fn results(app: &mut App, ui: &mut Ui, p: &Palette, session: &Session) -> bool {
    if app.scan.stopped_early {
        callout::warning(
            ui,
            "The scan was stopped early. Results found so far are shown below.",
        );
        ui.add_space(10.0);
    }

    let mut any = false;
    for v in session.volumes() {
        any |= v.is_mounted();
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(v.display_name()).size(16.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(theme::muted(format::size(v.detected.len), p));
                });
            });
            if v.is_mounted() {
                let totals = v.totals();
                ui.label(format!(
                    "{} files ({}), including {} deleted",
                    format::count(totals.files),
                    format::size(totals.bytes),
                    format::count(totals.deleted)
                ));
            } else if let Some(err) = &v.error {
                ui.label(RichText::new("The files on this volume could not be read.").color(p.bad));
                crate::widgets::callout::details_section(ui, err);
            }
            for note in &v.notes {
                ui.add_space(4.0);
                callout::show(ui, callout::Kind::Warning, None, note, None);
            }
        });
        ui.add_space(10.0);
    }

    if !session.carved().is_empty() {
        any = true;
        widgets::card(ui, |ui| {
            ui.label(RichText::new("Found by deep scan").size(16.0).strong());
            widgets::wrapped(
                ui,
                RichText::new(
                    "Recognised by their content. Original names and folders are unknown.",
                )
                .color(p.muted),
            );
            ui.add_space(4.0);
            widgets::wrapped(ui, app.scan.carved_summary.as_str());
            if session.duplicates_hidden() > 0 {
                ui.add_space(4.0);
                ui.label(theme::muted(
                    format!(
                        "{} more were left out because they are listed above with their names.",
                        format::count(session.duplicates_hidden() as u64)
                    ),
                    p,
                ));
            }
        });
        ui.add_space(10.0);
    }

    if !any {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("No files were found"),
            if app.scan.deep {
                "Even a deep scan found nothing readable. The drive may be blank, encrypted, or physically unable to return data."
            } else {
                "No readable folders were found. Run a deep scan to search the whole drive for files by their content."
            },
            None,
        );
        ui.add_space(10.0);
    }

    ui.add_space(6.0);
    let mut rescan = false;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(any, |ui| {
            if widgets::primary_button(ui, "Choose files to recover").clicked() {
                app.go(Step::Select);
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if app.scan.deep {
                "Scan again"
            } else {
                "Run a deep scan"
            };
            if ui.button(label).clicked() {
                rescan = true;
            }
        });
    });
    rescan
}
