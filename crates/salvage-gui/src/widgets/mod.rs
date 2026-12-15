//! Small reusable pieces: cards, chips, buttons, status callouts, progress gauges.

pub mod callout;
pub mod progress;

use crate::theme::Palette;
use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Frame, Margin, Painter, Rect,
    Response, RichText, Stroke, TextWrapMode, Ui, Vec2,
};

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = Palette::of(ui);
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Filled call-to-action button in the accent colour.
pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let p = Palette::of(ui);
    let button = egui::Button::new(RichText::new(text).strong().color(p.on_accent))
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(0.0, 36.0));
    ui.add(button)
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(Vec2::new(0.0, 36.0)))
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let p = Palette::of(ui);
    let button = egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
        .fill(p.bad)
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(0.0, 36.0));
    ui.add(button)
}

/// A small rounded label such as "Removable" or "Deleted".
pub fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    let font = FontId::proportional(12.5);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let size = galley.size() + Vec2::new(12.0, 4.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
    response
}

/// Paints single-line text clipped to `rect`, ending with an ellipsis when it does not fit.
pub fn paint_clipped(
    painter: &Painter,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
    align: Align2,
) {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let x = match align {
        Align2::RIGHT_CENTER | Align2::RIGHT_TOP | Align2::RIGHT_BOTTOM => {
            rect.right() - galley.size().x
        }
        Align2::CENTER_CENTER | Align2::CENTER_TOP | Align2::CENTER_BOTTOM => {
            rect.center().x - galley.size().x / 2.0
        }
        _ => rect.left(),
    };
    let y = rect.center().y - galley.size().y / 2.0;
    painter
        .with_clip_rect(rect)
        .galley(egui::pos2(x, y), galley, color);
}

/// Wrapped label that never overflows its parent.
pub fn wrapped(ui: &mut Ui, text: impl Into<RichText>) -> Response {
    ui.add(egui::Label::new(text.into()).wrap_mode(TextWrapMode::Wrap))
}

pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str) {
    let p = Palette::of(ui);
    ui.label(crate::theme::title(title, &p));
    ui.add_space(2.0);
    wrapped(ui, crate::theme::subtitle(subtitle, &p));
    ui.add_space(14.0);
}
