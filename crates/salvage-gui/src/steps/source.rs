//! Step 1: choose the drive or disk image to recover from.

use crate::app::{App, Source, Step};
use crate::error::UserError;
use crate::picker::Picker;
use crate::tasks::Task;
use crate::theme::{self, Palette};
use crate::widgets::{self, callout, paint_clipped};
use crate::{format, platform};
use eframe::egui::{
    self, vec2, Align, Align2, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke, Ui,
};
use salvage_core::DeviceInfo;

#[derive(Default)]
enum DeviceList {
    #[default]
    NotLoaded,
    Loading(Task<(), Vec<DeviceInfo>>),
    Loaded(Vec<DeviceInfo>),
    Failed(UserError),
}

#[derive(Default)]
pub struct State {
    devices: DeviceList,
    selected: Option<String>,
    raw_access: bool,
    picker: Option<Picker>,
}

/// Removable drives first, the system disk last.
fn sort_devices(devices: &mut [DeviceInfo]) {
    devices.sort_by(|a, b| {
        (a.is_system, !a.removable, &a.path).cmp(&(b.is_system, !b.removable, &b.path))
    });
}

pub fn refresh(app: &mut App) {
    app.source_ui.raw_access = salvage_core::has_raw_access();
    app.source_ui.devices = DeviceList::Loading(Task::spawn(&app.ctx, "list-devices", |_, _| {
        salvage_core::list_devices()
    }));
}

pub fn poll(app: &mut App) {
    if let DeviceList::Loading(task) = &mut app.source_ui.devices {
        if let Some(result) = task.poll(|_| {}) {
            app.source_ui.devices = match result {
                Ok(mut devices) => {
                    sort_devices(&mut devices);
                    if let Some(id) = &app.source_ui.selected {
                        if !devices.iter().any(|d| &d.id == id) {
                            app.source_ui.selected = None;
                        }
                    }
                    DeviceList::Loaded(devices)
                }
                Err(crate::tasks::JobError::Failed(e)) => {
                    DeviceList::Failed(UserError::from_salvage("Looking for drives", &e))
                }
                Err(crate::tasks::JobError::Panicked(text)) => DeviceList::Failed(UserError::new(
                    "Looking for drives did not work",
                    "DriveSalvage could not list the drives on this computer.",
                    text,
                )),
            };
        }
    }
    if let Some(picker) = &app.source_ui.picker {
        if let Some(choice) = picker.poll() {
            app.source_ui.picker = None;
            if let Some(path) = choice {
                app.open_image(path);
            }
        }
    }
}

const ROW_H: f32 = 64.0;
const COL_SIZE: f32 = 96.0;
const COL_BUS: f32 = 84.0;
const COL_MOUNT: f32 = 170.0;

pub fn ui(app: &mut App, ui: &mut Ui) {
    let p = Palette::of(ui);
    widgets::page_header(
        ui,
        "Choose what to recover from",
        "Pick the drive that lost its files, or open a disk image you saved earlier. DriveSalvage only reads from it.",
    );

    let blocked = platform::IS_WINDOWS && !app.source_ui.raw_access;
    if blocked {
        callout::show(
            ui,
            callout::Kind::Warning,
            Some("Administrator rights are needed to read drives"),
            "Close DriveSalvage, then right-click its icon and choose \"Run as administrator\". \
             You can still open a disk image file below.",
            None,
        );
        ui.add_space(12.0);
    } else if !app.source_ui.raw_access {
        callout::info(
            ui,
            "macOS will ask for your password when DriveSalvage first reads a drive.",
        );
        ui.add_space(12.0);
    }

    let opening = app.opening_description().map(str::to_owned);
    let mut refresh_clicked = false;
    ui.horizontal(|ui| {
        ui.label(theme::section("Drives", &p));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let can_refresh = !matches!(app.source_ui.devices, DeviceList::Loading(_));
            if ui
                .add_enabled(can_refresh, egui::Button::new("Refresh"))
                .clicked()
            {
                refresh_clicked = true;
            }
        });
    });
    ui.add_space(4.0);

    let mut choose: Option<DeviceInfo> = None;
    match &app.source_ui.devices {
        DeviceList::NotLoaded | DeviceList::Loading(_) => {
            widgets::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for drives...");
                });
            });
        }
        DeviceList::Failed(err) => callout::user_error(ui, err),
        DeviceList::Loaded(devices) if devices.is_empty() => {
            widgets::card(ui, |ui| {
                widgets::wrapped(
                    ui,
                    "No drives were found. Connect the drive, then press Refresh.",
                );
            });
        }
        DeviceList::Loaded(devices) => {
            device_table(ui, devices, &mut app.source_ui.selected, blocked);
            if let Some(id) = &app.source_ui.selected {
                choose = devices.iter().find(|d| &d.id == id).cloned();
            }
        }
    }

    ui.add_space(16.0);
    ui.horizontal(|ui| {
        let idle = opening.is_none() && app.source_ui.picker.is_none();
        if ui
            .add_enabled(
                idle,
                egui::Button::new("Open a disk image instead...").min_size(vec2(0.0, 36.0)),
            )
            .clicked()
        {
            app.source_ui.picker = Some(Picker::disk_image(&app.ctx));
        }
        if let Some(text) = &opening {
            ui.spinner();
            ui.label(text);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let ready = choose.is_some() && !blocked && opening.is_none();
            ui.add_enabled_ui(ready, |ui| {
                if widgets::primary_button(ui, "Continue").clicked() {
                    if let Some(device) = choose.clone() {
                        app.reset_workflow();
                        app.source = Some(Source::Device(device));
                        app.go(Step::Protect);
                    }
                }
            });
        });
    });
    ui.add_space(4.0);
    ui.label(
        theme::muted(
            "Disk images are raw copies of a drive, usually ending in .img, .dd, .raw or .iso.",
            &p,
        )
        .size(12.5),
    );

    if refresh_clicked {
        refresh(app);
    }
}

fn device_table(ui: &mut Ui, devices: &[DeviceInfo], selected: &mut Option<String>, blocked: bool) {
    let p = Palette::of(ui);
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        header_row(ui, width);
        for device in devices {
            let is_selected = selected.as_deref() == Some(device.id.as_str());
            let (rect, response) = ui.allocate_exact_size(
                vec2(width, ROW_H),
                if blocked {
                    Sense::hover()
                } else {
                    Sense::click()
                },
            );
            let painter = ui.painter();
            if is_selected {
                painter.rect_filled(
                    rect.shrink2(vec2(0.0, 2.0)),
                    CornerRadius::same(8),
                    p.accent_soft,
                );
                painter.rect_stroke(
                    rect.shrink2(vec2(0.0, 2.0)),
                    CornerRadius::same(8),
                    Stroke::new(1.5, p.accent),
                    egui::StrokeKind::Inside,
                );
            } else if response.hovered() && !blocked {
                painter.rect_filled(
                    rect.shrink2(vec2(0.0, 2.0)),
                    CornerRadius::same(8),
                    p.surface_alt,
                );
            }

            let dim = blocked || device.is_system;
            let text_color = if dim { p.muted } else { p.text };
            let pad = 14.0;
            let name_w = width - COL_SIZE - COL_BUS - COL_MOUNT - pad * 2.0;
            let name_rect =
                Rect::from_min_size(rect.min + vec2(pad, 8.0), vec2(name_w - 10.0, 24.0));
            let sub_rect =
                Rect::from_min_size(rect.min + vec2(pad, 34.0), vec2(name_w - 10.0, 20.0));
            let model = if device.model.trim().is_empty() {
                "Unknown drive"
            } else {
                device.model.trim()
            };

            let chip_space = if device.is_system {
                96.0
            } else if device.removable {
                86.0
            } else {
                0.0
            };
            paint_clipped(
                painter,
                Rect::from_min_size(
                    name_rect.min,
                    vec2((name_rect.width() - chip_space).max(40.0), 24.0),
                ),
                model,
                FontId::proportional(15.5),
                text_color,
                Align2::LEFT_CENTER,
            );
            let model_w = painter
                .layout_no_wrap(model.to_owned(), FontId::proportional(15.5), text_color)
                .size()
                .x;
            let chip_x =
                name_rect.left() + model_w.min(name_rect.width() - chip_space).max(40.0) + 10.0;
            let sub = format!("{} sector size {} B", device.path, device.sector_size);
            paint_clipped(
                painter,
                sub_rect,
                &sub,
                FontId::proportional(12.5),
                p.muted,
                Align2::LEFT_CENTER,
            );

            if device.is_system || device.removable {
                let (label, fg, bg) = if device.is_system {
                    ("System disk", p.muted, p.surface_alt)
                } else {
                    ("Removable", p.ok, p.ok_soft)
                };
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(
                    egui::pos2(chip_x, rect.top() + 11.0),
                    vec2(chip_space, 22.0),
                )));
                let r = widgets::chip(&mut child, label, fg, bg);
                if device.is_system {
                    r.on_hover_text("The disk Windows or macOS runs from. You can scan it, but DriveSalvage never offers to repair it.");
                }
            }

            let x0 = rect.left() + pad + name_w;
            let col = |x: f32, w: f32| {
                Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w - 8.0, ROW_H))
            };
            let painter = ui.painter();
            paint_clipped(
                painter,
                col(x0, COL_SIZE),
                &format::size(device.size),
                FontId::proportional(15.0),
                text_color,
                Align2::LEFT_CENTER,
            );
            paint_clipped(
                painter,
                col(x0 + COL_SIZE, COL_BUS),
                if device.bus.is_empty() {
                    "-"
                } else {
                    &device.bus
                },
                FontId::proportional(15.0),
                text_color,
                Align2::LEFT_CENTER,
            );
            let mounts = if device.mount_points.is_empty() {
                "-".to_owned()
            } else {
                device.mount_points.join(", ")
            };
            paint_clipped(
                painter,
                col(x0 + COL_SIZE + COL_BUS, COL_MOUNT),
                &mounts,
                FontId::proportional(15.0),
                text_color,
                Align2::LEFT_CENTER,
            );

            if response.clicked() {
                *selected = Some(device.id.clone());
            }
        }
    });
}

fn header_row(ui: &mut Ui, width: f32) {
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let pad = 14.0;
    let name_w = width - COL_SIZE - COL_BUS - COL_MOUNT - pad * 2.0;
    let x0 = rect.left() + pad + name_w;
    let cells: [(f32, f32, &str, &str); 4] = [
        (
            rect.left() + pad,
            name_w,
            "Drive",
            "The model name reported by the drive.",
        ),
        (x0, COL_SIZE, "Size", "Total capacity of the drive."),
        (
            x0 + COL_SIZE,
            COL_BUS,
            "Connection",
            "How the drive is attached to the computer, for example USB or SATA.",
        ),
        (
            x0 + COL_SIZE + COL_BUS,
            COL_MOUNT,
            "Volumes",
            "Drive letters or folders where the drive's contents appear.",
        ),
    ];
    for (i, (x, w, label, hint)) in cells.iter().enumerate() {
        let cell = Rect::from_min_size(egui::pos2(*x, rect.top()), vec2(*w, rect.height()));
        ui.painter().text(
            cell.left_center(),
            Align2::LEFT_CENTER,
            *label,
            FontId::proportional(13.0),
            p.muted,
        );
        ui.interact(
            cell,
            ui.scope_id().with(("device-header", i)),
            Sense::hover(),
        )
        .on_hover_text(*hint);
    }
    let y = rect.bottom();
    ui.painter().line_segment(
        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
        Stroke::new(1.0, p.border),
    );
}

#[allow(dead_code)]
fn _label(_: RichText) {}
