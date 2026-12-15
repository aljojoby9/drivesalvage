use crate::theme::Palette;
use eframe::egui::{self, CornerRadius, Rect, Sense, Ui, Vec2};

/// Determinate bar. `fraction` in `0.0..=1.0`.
pub fn bar(ui: &mut Ui, fraction: f32) {
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 10.0), Sense::hover());
    let radius = CornerRadius::same(5);
    ui.painter().rect_filled(rect, radius, p.surface_alt);
    ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    let fill_w =
        (rect.width() * fraction.clamp(0.0, 1.0)).max(if fraction > 0.0 { 6.0 } else { 0.0 });
    if fill_w > 0.0 {
        let fill = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        ui.painter().rect_filled(fill, radius, p.accent);
    }
}

/// Moving bar for work whose total is unknown.
pub fn indeterminate(ui: &mut Ui) {
    let p = Palette::of(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 10.0), Sense::hover());
    let radius = CornerRadius::same(5);
    ui.painter().rect_filled(rect, radius, p.surface_alt);
    let t = ui.input(|i| i.time) as f32;
    let seg = rect.width() * 0.25;
    let travel = rect.width() - seg;
    let phase = (t * 0.9).fract();
    let tri = if phase < 0.5 {
        phase * 2.0
    } else {
        (1.0 - phase) * 2.0
    };
    let x = rect.left() + travel * tri;
    let fill = Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(seg, rect.height()));
    ui.painter().rect_filled(fill, radius, p.accent);
    ui.ctx().request_repaint();
}

/// Horizontal "drive health" strip: rescued (green), unreadable (red), not yet read (grey).
pub fn health_strip(ui: &mut Ui, rescued: u64, bad: u64, total: u64) {
    let p = Palette::of(ui);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    let radius = CornerRadius::same(6);
    ui.painter().rect_filled(rect, radius, p.surface_alt);
    if total > 0 {
        let width = rect.width();
        let good_w = width * (rescued as f64 / total as f64).clamp(0.0, 1.0) as f32;
        let bad_w = width * (bad as f64 / total as f64).clamp(0.0, 1.0) as f32;
        // A tiny amount of damage must stay visible, otherwise the strip would hide it.
        let bad_w = if bad > 0 { bad_w.max(3.0) } else { 0.0 };
        let good = Rect::from_min_size(rect.min, Vec2::new(good_w, rect.height()));
        ui.painter().rect_filled(good, radius, p.ok);
        if bad_w > 0.0 {
            let bad_rect = Rect::from_min_size(
                egui::pos2(rect.left() + good_w, rect.top()),
                Vec2::new(bad_w, rect.height()),
            );
            ui.painter()
                .rect_filled(bad_rect, CornerRadius::ZERO, p.bad);
        }
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    response.on_hover_text("Green: copied safely. Red: could not be read. Grey: not read yet.");
}

/// Number with a caption underneath, for result summaries.
pub fn stat(ui: &mut Ui, value: &str, caption: &str, color: egui::Color32) {
    let p = Palette::of(ui);
    ui.vertical(|ui| {
        ui.label(egui::RichText::new(value).size(22.0).strong().color(color));
        ui.label(egui::RichText::new(caption).color(p.muted));
    });
}
