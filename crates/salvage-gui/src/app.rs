//! Application state machine: wizard navigation, shared state, modals and shutdown.

use crate::error::UserError;
use crate::steps::{protect, recover, repair, scan, select, source};
use crate::tasks::{JobError, Task};
use crate::theme::{self, Palette};
use crate::update;
use crate::widgets::{self, callout};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, RichText, Sense, Stroke,
};
use salvage_core::{DeviceInfo, ImagingReport, Session};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Source,
    Protect,
    Scan,
    Select,
    Recover,
    Repair,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::Source,
        Step::Protect,
        Step::Scan,
        Step::Select,
        Step::Recover,
        Step::Repair,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn title(self) -> &'static str {
        match self {
            Step::Source => "Choose source",
            Step::Protect => "Protect",
            Step::Scan => "Scan",
            Step::Select => "Select files",
            Step::Recover => "Recover",
            Step::Repair => "Fix the drive",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Step::Source => "Pick the drive or disk image you want to get files back from.",
            Step::Protect => "Make a safety copy so the damaged drive is not stressed any further.",
            Step::Scan => "Look for folders and files, including ones that were deleted.",
            Step::Select => "Tick the files and folders you want to get back.",
            Step::Recover => "Copy them to a different disk and check every file.",
            Step::Repair => "Optionally repair or erase the drive once your files are safe.",
        }
    }
}

#[derive(Clone)]
pub enum Source {
    Device(DeviceInfo),
    Image,
}

pub enum OpenRequest {
    Device(DeviceInfo),
    Image {
        path: PathBuf,
        origin: Option<DeviceInfo>,
    },
}

struct Opening {
    task: Task<(), Session>,
    description: String,
}

#[derive(PartialEq, Eq)]
enum CloseState {
    Running,
    Confirm,
    Stopping(Instant),
}

pub struct App {
    pub ctx: egui::Context,
    pub step: Step,
    /// Highest step index the user may jump to.
    pub reached: usize,
    pub source: Option<Source>,
    pub imaging_report: Option<ImagingReport>,
    pub session: Option<Arc<Session>>,
    pub error: Option<UserError>,

    pub source_ui: source::State,
    pub protect: protect::State,
    pub scan: scan::State,
    pub select: select::State,
    pub recover: recover::State,
    pub repair: repair::State,
    pub update: update::State,

    opening: Option<Opening>,
    about_open: bool,
    log_path: Option<PathBuf>,
    close: CloseState,
    allow_close: bool,
    keep_awake: crate::platform::KeepAwake,
}

impl App {
    pub fn new(ctx: egui::Context, log_path: Option<PathBuf>) -> Self {
        let mut app = Self {
            ctx,
            step: Step::Source,
            reached: 0,
            source: None,
            imaging_report: None,
            session: None,
            error: None,
            source_ui: source::State::default(),
            protect: protect::State::default(),
            scan: scan::State::default(),
            select: select::State::default(),
            recover: recover::State::default(),
            repair: repair::State::default(),
            update: update::State::default(),
            opening: None,
            about_open: false,
            log_path,
            close: CloseState::Running,
            allow_close: false,
            keep_awake: Default::default(),
        };
        source::refresh(&mut app);
        app
    }

    // ----- navigation and shared state -----

    pub fn go(&mut self, step: Step) {
        self.step = step;
        self.reached = self.reached.max(step.index());
    }

    /// Forgets everything derived from the previous source.
    pub fn reset_workflow(&mut self) {
        self.session = None;
        self.imaging_report = None;
        self.source = None;
        self.protect = protect::State::default();
        self.scan = scan::State::default();
        self.select = select::State::default();
        self.recover = recover::State::default();
        self.repair = repair::State::default();
        self.reached = 0;
    }

    pub fn show_error(&mut self, err: UserError) {
        log::error!(
            "{}: {} ({})",
            err.title,
            err.message,
            err.details.replace('\n', " | ")
        );
        self.error = Some(err);
    }

    pub fn show_job_error(&mut self, what: &str, err: JobError) {
        match err {
            JobError::Failed(e) => self.show_error(UserError::from_salvage(what, &e)),
            JobError::Panicked(text) => self.show_error(UserError::new(
                format!("{what} stopped unexpectedly"),
                "Something went wrong inside DriveSalvage. Your drive was not modified. \
                 Please try again, and contact support if it keeps happening.",
                text,
            )),
        }
    }

    pub fn begin_open(&mut self, request: OpenRequest) {
        if self.opening.is_some() {
            return;
        }
        let description = match &request {
            OpenRequest::Device(d) => format!("Reading {} directly...", d.model),
            OpenRequest::Image { path, .. } => {
                format!(
                    "Opening {}...",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("disk image")
                )
            }
        };
        let task = Task::spawn(&self.ctx, "open-session", move |_, _| match request {
            OpenRequest::Device(d) => Session::open_device(&d),
            OpenRequest::Image { path, origin } => Session::open_image(&path, origin),
        });
        self.opening = Some(Opening { task, description });
    }

    /// Starts over with a disk image file as the source.
    pub fn open_image(&mut self, path: PathBuf) {
        self.reset_workflow();
        self.source = Some(Source::Image);
        self.begin_open(OpenRequest::Image { path, origin: None });
    }

    pub fn opening_description(&self) -> Option<&str> {
        self.opening.as_ref().map(|o| o.description.as_str())
    }

    /// True while any long operation that must be stopped before quitting is active.
    pub fn busy(&self) -> bool {
        self.opening.is_some()
            || self.protect.running()
            || self.scan.running()
            || self.recover.running()
            || self.repair.running()
            || self.update.running()
    }

    fn cancel_everything(&mut self) {
        if let Some(o) = &self.opening {
            o.task.cancel.cancel();
        }
        self.protect.cancel();
        self.scan.cancel();
        self.recover.cancel();
        self.update.cancel();
    }

    fn poll_tasks(&mut self) {
        source::poll(self);
        protect::poll(self);
        scan::poll(self);
        recover::poll(self);
        repair::poll(self);
        update::poll(self);

        if let Some(opening) = &mut self.opening {
            if let Some(result) = opening.task.poll(|_| {}) {
                self.opening = None;
                match result {
                    Ok(session) => {
                        self.session = Some(Arc::new(session));
                        self.scan = scan::State::default();
                        self.select = select::State::default();
                        self.recover = recover::State::default();
                        self.repair = repair::State::default();
                        self.go(Step::Scan);
                    }
                    Err(e) => self.show_job_error("Opening the source", e),
                }
            }
        }
    }

    // ----- frame -----

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.update.restarting() && !self.allow_close {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.busy() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.update.running() {
                    self.cancel_everything();
                    self.close = CloseState::Stopping(Instant::now());
                } else if self.close == CloseState::Running {
                    self.close = CloseState::Confirm;
                }
            } else {
                self.allow_close = true;
            }
        }
        if let CloseState::Stopping(since) = self.close {
            if !self.busy() || since.elapsed() > Duration::from_secs(10) {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_tasks();
        self.handle_close_request(&ctx);
        self.keep_awake.set(self.busy());
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        let p = Palette::of(ui);
        egui::Panel::top("header")
            .exact_size(56.0)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(egui::Margin::symmetric(20, 0)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::left("rail")
            .exact_size(250.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.surface_alt)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ui, |ui| self.rail(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(28, 22)),
            )
            .show(ui, |ui| self.page(ui));

        self.modals(&ctx);
    }
}

impl App {
    fn header(&mut self, ui: &mut egui::Ui) {
        let p = Palette::of(ui);
        ui.horizontal_centered(|ui| {
            ui.label(
                RichText::new("DriveSalvage")
                    .size(21.0)
                    .strong()
                    .color(p.text),
            );
            ui.add_space(16.0);
            self.safety_badge(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("About").clicked() {
                    self.about_open = !self.about_open;
                }
            });
        });
    }

    fn safety_badge(&self, ui: &mut egui::Ui) {
        let p = Palette::of(ui);
        let repairing = self.step == Step::Repair;
        let (fg, bg, text) = if repairing {
            (
                p.warn,
                p.warn_soft,
                "Repair step: this can change your drive",
            )
        } else {
            (p.ok, p.ok_soft, "Read-only: your drive is never modified")
        };
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_owned(), FontId::proportional(13.5), fg);
        let size = vec2(galley.size().x + 44.0, 28.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(14), bg);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(14),
            Stroke::new(1.0, fg.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );
        // Shield: a convex pentagon with a pointed bottom.
        let c = egui::pos2(rect.left() + 18.0, rect.center().y);
        let shield = vec![
            c + vec2(-6.0, -7.0),
            c + vec2(6.0, -7.0),
            c + vec2(6.0, 1.0),
            c + vec2(0.0, 8.0),
            c + vec2(-6.0, 1.0),
        ];
        ui.painter()
            .add(egui::Shape::convex_polygon(shield, fg, Stroke::NONE));
        ui.painter().galley(
            egui::pos2(rect.left() + 32.0, rect.center().y - galley.size().y / 2.0),
            galley,
            fg,
        );
        response.on_hover_text(if repairing {
            "Only this optional last step can write to the drive, and only after your files are safe."
        } else {
            "DriveSalvage reads the drive and writes recovered files to a different disk."
        });
    }

    fn rail(&mut self, ui: &mut egui::Ui) {
        let p = Palette::of(ui);
        let image_source = matches!(self.source, Some(Source::Image));
        let busy = self.busy();
        let mut goto = None;
        for step in Step::ALL {
            let idx = step.index();
            let current = step == self.step;
            let skipped = image_source && step == Step::Protect;
            let done = idx < self.step.index() && idx <= self.reached && !skipped;
            let unlocked = idx <= self.reached && !skipped;

            let width = ui.available_width();
            let galley = ui.painter().layout(
                step.blurb().to_owned(),
                FontId::proportional(12.5),
                p.muted,
                width - 52.0,
            );
            let height = (30.0 + galley.size().y + 14.0).max(62.0);
            let (rect, response) = ui.allocate_exact_size(
                vec2(width, height),
                if unlocked && !busy {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::Role::Tab,
                    unlocked && !busy,
                    current,
                    format!("Step {}: {}", idx + 1, step.title()),
                )
            });
            if current {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(9), p.surface);
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(9),
                    Stroke::new(1.0, p.border),
                    egui::StrokeKind::Inside,
                );
            } else if response.hovered() && unlocked && !busy {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(9),
                    p.surface.gamma_multiply(0.6),
                );
            }

            let center = egui::pos2(rect.left() + 24.0, rect.top() + 26.0);
            let (circle_fill, circle_text) = if current {
                (p.accent, p.on_accent)
            } else if done {
                (p.ok, Color32::WHITE)
            } else {
                (p.border, p.muted)
            };
            ui.painter().circle_filled(center, 12.0, circle_fill);
            if done {
                let pts = vec![
                    center + vec2(-5.0, 0.5),
                    center + vec2(-1.5, 4.0),
                    center + vec2(5.0, -3.5),
                ];
                ui.painter()
                    .add(egui::Shape::line(pts, Stroke::new(2.0, Color32::WHITE)));
            } else {
                ui.painter().text(
                    center,
                    Align2::CENTER_CENTER,
                    (idx + 1).to_string(),
                    FontId::proportional(13.5),
                    circle_text,
                );
            }

            let title_color = if unlocked || current { p.text } else { p.muted };
            let title = if skipped {
                format!("{} (skipped)", step.title())
            } else {
                step.title().to_owned()
            };
            ui.painter().text(
                egui::pos2(rect.left() + 46.0, rect.top() + 14.0),
                Align2::LEFT_TOP,
                title,
                FontId::proportional(15.5),
                title_color,
            );
            ui.painter().galley(
                egui::pos2(rect.left() + 46.0, rect.top() + 36.0),
                galley,
                p.muted,
            );

            if response.clicked() && !current {
                goto = Some(step);
            }
            ui.add_space(2.0);
        }
        if let Some(step) = goto {
            self.step = step;
        }
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            update::footer(self, ui);
        });
    }

    fn page(&mut self, ui: &mut egui::Ui) {
        if self.step == Step::Select {
            select::ui(self, ui);
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(980.0));
                match self.step {
                    Step::Source => source::ui(self, ui),
                    Step::Protect => protect::ui(self, ui),
                    Step::Scan => scan::ui(self, ui),
                    Step::Select => {}
                    Step::Recover => recover::ui(self, ui),
                    Step::Repair => repair::ui(self, ui),
                }
            });
    }

    fn modals(&mut self, ctx: &egui::Context) {
        if let Some(err) = self.error.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("error-modal")).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(RichText::new(&err.title).size(18.0).strong());
                ui.add_space(6.0);
                widgets::wrapped(ui, err.message.as_str());
                ui.add_space(6.0);
                callout::details_section(ui, &err.details);
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Close").clicked() {
                        close = true;
                    }
                });
            });
            if close {
                self.error = None;
            }
        }

        if self.about_open {
            self.about(ctx);
        }

        update::modal(self, ctx);

        match self.close {
            CloseState::Confirm => self.confirm_close(ctx),
            CloseState::Stopping(_) => {
                egui::Modal::new(egui::Id::unique("stopping-modal")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.label(RichText::new("Stopping safely...").size(18.0).strong());
                    ui.add_space(6.0);
                    widgets::wrapped(
                        ui,
                        "Saving your progress. DriveSalvage will close in a moment.",
                    );
                    ui.add_space(8.0);
                    widgets::progress::indeterminate(ui);
                });
            }
            CloseState::Running => {}
        }
    }

    fn confirm_close(&mut self, ctx: &egui::Context) {
        let repairing = self.repair.running();
        let mut keep = false;
        let mut quit = false;
        egui::Modal::new(egui::Id::unique("close-modal")).show(ctx, |ui| {
            ui.set_width(440.0);
            if repairing {
                ui.label(
                    RichText::new("The drive is being repaired")
                        .size(18.0)
                        .strong(),
                );
                ui.add_space(6.0);
                widgets::wrapped(
                    ui,
                    "Stopping a repair half-way could leave the drive unreadable, so DriveSalvage \
                     cannot be closed until it finishes.",
                );
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "OK, keep waiting").clicked() {
                        keep = true;
                    }
                });
            } else {
                ui.label(RichText::new("Stop and quit?").size(18.0).strong());
                ui.add_space(6.0);
                widgets::wrapped(
                    ui,
                    "An operation is still running. If you quit now it will be stopped safely and \
                     your progress is kept, so you can continue later.",
                );
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Keep working").clicked() {
                        keep = true;
                    }
                    if widgets::secondary_button(ui, "Stop and quit").clicked() {
                        quit = true;
                    }
                });
            }
        });
        if keep {
            self.close = CloseState::Running;
        } else if quit {
            self.cancel_everything();
            self.close = CloseState::Stopping(Instant::now());
        }
    }

    fn about(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let log_dir = crate::platform::log_dir();
        let log_path = self.log_path.clone();
        let notices = crate::platform::licence_notices();
        let mut open_path = None;
        egui::Window::new("About DriveSalvage")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                let p = Palette::of(ui);
                ui.label(RichText::new("DriveSalvage").size(22.0).strong());
                ui.label(theme::muted(format!("Version {}", env!("CARGO_PKG_VERSION")), &p));
                ui.add_space(8.0);
                widgets::wrapped(ui, "Free data recovery for Windows and macOS.");
                ui.add_space(10.0);
                ui.label(RichText::new("How your data stays safe").strong());
                widgets::wrapped(
                    ui,
                    "DriveSalvage reads your damaged drive but never writes to it. Files are copied to \
                     a different disk and each one is checked after copying. Repairing the drive is a \
                     separate, optional step that is only offered after your files are safe.",
                );
                ui.add_space(10.0);
                ui.label(RichText::new("Licence").strong());
                widgets::wrapped(ui, format!("Released under the {} licence.", env!("CARGO_PKG_LICENSE")));
                if let Some(file) = &notices {
                    widgets::wrapped(ui, "It contains open-source software by many other people.");
                    ui.add_space(4.0);
                    if widgets::secondary_button(ui, "Open-source licences").clicked() {
                        open_path = Some(("Opening the licences", file.clone()));
                    }
                }
                ui.add_space(12.0);
                if let Some(dir) = &log_dir {
                    if widgets::secondary_button(ui, "Open log folder").clicked() {
                        open_path = Some(("Opening the log folder", dir.clone()));
                    }
                    if let Some(file) = &log_path {
                        ui.label(theme::muted(format!("Current log: {}", file.display()), &p).size(12.5));
                    }
                } else {
                    ui.label(theme::muted("Logging is unavailable on this computer.", &p));
                }
            });
        if !open {
            self.about_open = false;
        }
        if let Some((what, path)) = open_path {
            if let Err(e) = crate::platform::open_path(&path) {
                self.show_error(UserError::from_io(what, &e));
            }
        }
    }
}
