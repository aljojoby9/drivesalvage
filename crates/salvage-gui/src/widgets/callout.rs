use crate::error::UserError;
use crate::theme::Palette;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Frame, Margin, RichText, Stroke, Ui, Vec2,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Info,
    Success,
    Warning,
    Error,
}

impl Kind {
    fn colors(self, p: &Palette) -> (Color32, Color32, &'static str) {
        match self {
            Kind::Info => (p.info, p.info_soft, "i"),
            Kind::Success => (p.ok, p.ok_soft, "\u{2713}"),
            Kind::Warning => (p.warn, p.warn_soft, "!"),
            Kind::Error => (p.bad, p.bad_soft, "x"),
        }
    }
}

fn marker(ui: &mut Ui, color: Color32, glyph: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 10.0, color);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        FontId::proportional(13.0),
        Color32::WHITE,
    );
}

/// Coloured message box. `details` adds a collapsed "Technical details" section.
pub fn show(ui: &mut Ui, kind: Kind, title: Option<&str>, body: &str, details: Option<&str>) {
    let p = Palette::of(ui);
    let (accent, soft, glyph) = kind.colors(&p);
    Frame::new()
        .fill(soft)
        .stroke(Stroke::new(1.0, accent.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                marker(ui, accent, glyph);
                ui.vertical(|ui| {
                    if let Some(title) = title {
                        ui.label(RichText::new(title).strong().color(p.text));
                    }
                    ui.add(egui::Label::new(RichText::new(body).color(p.text)).wrap());
                    if let Some(details) = details.filter(|d| !d.is_empty()) {
                        details_section(ui, details);
                    }
                });
            });
        });
}

pub fn details_section(ui: &mut Ui, details: &str) {
    egui::CollapsingHeader::new("Technical details").show(ui, |ui| {
        let mut text = details.to_owned();
        ui.add(
            egui::TextEdit::multiline(&mut text)
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY)
                .desired_rows(4)
                .interactive(true),
        );
    });
}

pub fn info(ui: &mut Ui, body: &str) {
    show(ui, Kind::Info, None, body, None);
}

pub fn warning(ui: &mut Ui, body: &str) {
    show(ui, Kind::Warning, None, body, None);
}

pub fn user_error(ui: &mut Ui, err: &UserError) {
    show(
        ui,
        Kind::Error,
        Some(&err.title),
        &err.message,
        Some(&err.details),
    );
}
