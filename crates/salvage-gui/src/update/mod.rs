//! "Check for updates": looks for a newer release, installs it and restarts the app.
//!
//! This is the only part of the app that uses the internet, and only after a click.

mod fetch;
mod install;

use crate::app::App;
use crate::error::{verbatim, UserError};
use crate::tasks::{JobError, Task};
use crate::theme::{self, Palette};
use crate::widgets::{self, progress};
use crate::{format, platform};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use fetch::{Release, Version};
use salvage_core::SalvageError;

pub use install::clean_up;

#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    Checking(Task<(), Option<Release>>),
    UpToDate,
    Available(Release),
    Downloading {
        task: Task<Progress, ()>,
        release: Release,
        now: Progress,
    },
    /// The new version is about to start; this one has to close.
    Restarting(Version),
    Failed(String),
}

#[derive(Clone, Copy)]
pub enum Progress {
    Received(u64),
    Installing,
}

impl State {
    pub fn running(&self) -> bool {
        matches!(self, State::Checking(_) | State::Downloading { .. })
    }

    pub fn cancel(&self) {
        match self {
            State::Checking(task) => task.cancel.cancel(),
            State::Downloading { task, .. } => task.cancel.cancel(),
            _ => {}
        }
    }

    pub fn restarting(&self) -> bool {
        matches!(self, State::Restarting(_))
    }
}

pub fn poll(app: &mut App) {
    let next = match &mut app.update {
        State::Checking(task) => match task.poll(|()| {}) {
            None => return,
            Some(Ok(Some(release))) => State::Available(release),
            Some(Ok(None)) => State::UpToDate,
            Some(Err(e)) => failed(e),
        },
        State::Downloading { task, release, now } => match task.poll(|p| *now = p) {
            None => return,
            Some(Ok(())) => State::Restarting(release.version),
            Some(Err(e)) => failed(e),
        },
        _ => return,
    };
    app.update = next;
}

fn failed(err: JobError) -> State {
    match err {
        JobError::Failed(SalvageError::Cancelled) => State::Closed,
        JobError::Failed(e @ SalvageError::Other(_)) => State::Failed(verbatim(&e)),
        JobError::Failed(e) => {
            log::error!("the update failed: {e}");
            State::Failed("The new version could not be saved or started.".into())
        }
        JobError::Panicked(_) => {
            State::Failed("Something went wrong inside DriveSalvage. Please try again.".into())
        }
    }
}

fn download(ctx: &egui::Context, release: Release) -> State {
    let wanted = release.clone();
    let task = Task::spawn(ctx, "update", move |reporter, cancel| {
        let dir = install::prepare_folder()?;
        let file = fetch::download(&wanted, &dir, cancel, |received| {
            reporter.progress(Progress::Received(received));
        })?;
        reporter.always(Progress::Installing);
        log::info!("installing version {}", wanted.version);
        install::install(&file)
    });
    State::Downloading {
        task,
        release,
        now: Progress::Received(0),
    }
}

/// The version number and the button, for the bottom of the step list.
pub fn footer(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    ui.horizontal(|ui| {
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        ui.label(theme::muted(version, &p).size(12.5));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let button = egui::Button::new(RichText::new("Check for updates").size(12.5));
            if ui.add_enabled(!app.busy(), button).clicked() {
                app.update =
                    State::Checking(Task::spawn(&app.ctx, "check-for-updates", |_, cancel| {
                        fetch::newer_release(cancel)
                    }));
            }
        });
    });
}

enum Click {
    Close,
    Cancel,
    Install(Release),
    OpenPage,
}

pub fn modal(app: &mut App, ctx: &egui::Context) {
    if matches!(app.update, State::Closed) {
        return;
    }
    // Installing writes to this computer's disk, which may be the one with the lost files, and
    // restarting ends whatever was found so far.
    let drive_open = app.source.is_some();
    let mut click = None;
    egui::Modal::new(egui::Id::unique("update-modal")).show(ctx, |ui| {
        ui.set_width(460.0);
        click = contents(&app.update, drive_open, ui);
    });
    match click {
        None => {}
        Some(Click::Close) => app.update = State::Closed,
        Some(Click::Cancel) => app.update.cancel(),
        Some(Click::Install(release)) => app.update = download(&app.ctx, release),
        Some(Click::OpenPage) => {
            app.update = State::Closed;
            if let Err(e) = platform::open_path(fetch::download_page().as_ref()) {
                app.show_error(UserError::from_io("Opening the download page", &e));
            }
        }
    }
}

fn contents(state: &State, drive_open: bool, ui: &mut Ui) -> Option<Click> {
    let heading = |ui: &mut Ui, text: &str| {
        ui.label(RichText::new(text).size(18.0).strong());
        ui.add_space(6.0);
    };
    let buttons = |ui: &mut Ui, primary: Option<(&str, Click)>, other: Option<(&str, Click)>| {
        ui.add_space(12.0);
        let mut click = None;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some((text, action)) = primary {
                if widgets::primary_button(ui, text).clicked() {
                    click = Some(action);
                }
            }
            if let Some((text, action)) = other {
                if widgets::secondary_button(ui, text).clicked() {
                    click = Some(action);
                }
            }
        });
        click
    };
    match state {
        State::Closed => None,
        State::Checking(_) => {
            heading(ui, "Checking for updates...");
            progress::indeterminate(ui);
            buttons(ui, None, Some(("Cancel", Click::Cancel)))
        }
        State::UpToDate => {
            heading(ui, "You have the newest version");
            let version = env!("CARGO_PKG_VERSION");
            widgets::wrapped(ui, format!("DriveSalvage {version} is up to date."));
            buttons(ui, Some(("Close", Click::Close)), None)
        }
        State::Available(release) if drive_open => {
            heading(ui, &format!("Version {} is available", release.version));
            widgets::wrapped(
                ui,
                "Finish getting your files back first. Updating now would end this recovery, and \
                 could overwrite lost files if they were on this computer's own disk. Afterwards, \
                 close DriveSalvage, open it again and check for updates.",
            );
            buttons(ui, Some(("Close", Click::Close)), None)
        }
        State::Available(release) => {
            heading(ui, &format!("Version {} is available", release.version));
            let size = release
                .size
                .map_or_else(String::new, |s| format!(" ({})", format::size(s)));
            widgets::wrapped(
                ui,
                format!(
                    "You have version {}. DriveSalvage will download the new version{size}, check \
                     it, install it and restart.",
                    env!("CARGO_PKG_VERSION")
                ),
            );
            ui.add_space(6.0);
            let p = Palette::of(ui);
            widgets::wrapped(
                ui,
                theme::muted(
                    "Lost files that were on this computer's own disk? Get them back first: \
                     installing anything can overwrite them.",
                    &p,
                ),
            );
            buttons(
                ui,
                Some(("Update and restart", Click::Install(release.clone()))),
                Some(("Not now", Click::Close)),
            )
        }
        State::Downloading { release, now, .. } => {
            heading(ui, &format!("Updating to version {}", release.version));
            match (now, release.size) {
                (Progress::Received(got), Some(size)) => {
                    progress::bar(ui, format::percent(*got, size));
                    ui.add_space(4.0);
                    ui.label(format!(
                        "Downloading: {} of {}",
                        format::size((*got).min(size)),
                        format::size(size)
                    ));
                }
                (Progress::Received(got), None) => {
                    progress::indeterminate(ui);
                    ui.add_space(4.0);
                    ui.label(format!("Downloading: {}", format::size(*got)));
                }
                (Progress::Installing, _) => {
                    progress::indeterminate(ui);
                    ui.add_space(4.0);
                    ui.label("Installing...");
                    return None;
                }
            }
            buttons(ui, None, Some(("Cancel", Click::Cancel)))
        }
        State::Restarting(version) => {
            heading(ui, &format!("Restarting with version {version}"));
            progress::indeterminate(ui);
            None
        }
        State::Failed(message) => {
            heading(ui, "The update did not work");
            widgets::wrapped(ui, message.as_str());
            ui.add_space(6.0);
            widgets::wrapped(ui, "You can keep using this version.");
            buttons(
                ui,
                Some(("Close", Click::Close)),
                Some(("Open download page", Click::OpenPage)),
            )
        }
    }
}
