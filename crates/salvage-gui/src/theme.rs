//! Visual identity: one restrained accent, calm neutrals, semantic status colours.

use eframe::egui::{
    self, vec2, Color32, CornerRadius, FontFamily, FontId, Stroke, Style, TextStyle, Theme, Visuals,
};

#[derive(Clone, Copy)]
pub struct Palette {
    pub accent: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub bg: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub ok: Color32,
    pub ok_soft: Color32,
    pub warn: Color32,
    pub warn_soft: Color32,
    pub bad: Color32,
    pub bad_soft: Color32,
    pub info: Color32,
    pub info_soft: Color32,
}

const LIGHT: Palette = Palette {
    accent: Color32::from_rgb(0x2B, 0x6C, 0xB0),
    accent_soft: Color32::from_rgb(0xE6, 0xF0, 0xFA),
    on_accent: Color32::WHITE,
    bg: Color32::from_rgb(0xF4, 0xF6, 0xF9),
    surface: Color32::WHITE,
    surface_alt: Color32::from_rgb(0xF0, 0xF3, 0xF7),
    border: Color32::from_rgb(0xDD, 0xE2, 0xEA),
    text: Color32::from_rgb(0x1E, 0x25, 0x30),
    muted: Color32::from_rgb(0x62, 0x6C, 0x7B),
    ok: Color32::from_rgb(0x1F, 0x8A, 0x5B),
    ok_soft: Color32::from_rgb(0xE4, 0xF5, 0xEC),
    warn: Color32::from_rgb(0xB4, 0x74, 0x0C),
    warn_soft: Color32::from_rgb(0xFD, 0xF1, 0xD8),
    bad: Color32::from_rgb(0xC6, 0x3B, 0x34),
    bad_soft: Color32::from_rgb(0xFB, 0xE7, 0xE5),
    info: Color32::from_rgb(0x2B, 0x6C, 0xB0),
    info_soft: Color32::from_rgb(0xE6, 0xF0, 0xFA),
};

const DARK: Palette = Palette {
    accent: Color32::from_rgb(0x5B, 0x9C, 0xE6),
    accent_soft: Color32::from_rgb(0x1E, 0x2D, 0x42),
    on_accent: Color32::from_rgb(0x0B, 0x16, 0x24),
    bg: Color32::from_rgb(0x13, 0x16, 0x1B),
    surface: Color32::from_rgb(0x1B, 0x1F, 0x26),
    surface_alt: Color32::from_rgb(0x22, 0x27, 0x30),
    border: Color32::from_rgb(0x2E, 0x35, 0x40),
    text: Color32::from_rgb(0xE6, 0xE9, 0xEF),
    muted: Color32::from_rgb(0x9A, 0xA4, 0xB4),
    ok: Color32::from_rgb(0x4C, 0xC3, 0x8A),
    ok_soft: Color32::from_rgb(0x16, 0x2E, 0x25),
    warn: Color32::from_rgb(0xE3, 0xA8, 0x3E),
    warn_soft: Color32::from_rgb(0x38, 0x2D, 0x14),
    bad: Color32::from_rgb(0xEF, 0x6B, 0x62),
    bad_soft: Color32::from_rgb(0x3A, 0x1F, 0x1E),
    info: Color32::from_rgb(0x5B, 0x9C, 0xE6),
    info_soft: Color32::from_rgb(0x1E, 0x2D, 0x42),
};

impl Palette {
    pub fn of(ui: &egui::Ui) -> Palette {
        Self::for_dark(ui.visuals().dark_mode)
    }

    pub fn for_dark(dark: bool) -> Palette {
        if dark {
            DARK
        } else {
            LIGHT
        }
    }
}

fn build_style(theme: Theme) -> Style {
    let p = Palette::for_dark(theme == Theme::Dark);
    let mut style = Style {
        text_styles: [
            (
                TextStyle::Small,
                FontId::new(12.5, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(15.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Heading,
                FontId::new(24.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(13.5, FontFamily::Monospace),
            ),
        ]
        .into(),
        ..Style::default()
    };

    style.spacing.item_spacing = vec2(10.0, 8.0);
    style.spacing.button_padding = vec2(14.0, 7.0);
    style.spacing.interact_size = vec2(40.0, 32.0);
    style.spacing.window_margin = egui::Margin::same(18);
    style.spacing.menu_margin = egui::Margin::same(8);
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.combo_width = 120.0;

    let mut v = if theme == Theme::Dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.extreme_bg_color = p.surface;
    v.faint_bg_color = p.surface_alt;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.5, p.accent);

    let radius = CornerRadius::same(7);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = radius;

    w.inactive.bg_fill = p.surface_alt;
    w.inactive.weak_bg_fill = p.surface_alt;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = radius;

    w.hovered.bg_fill = p.accent_soft;
    w.hovered.weak_bg_fill = p.accent_soft;
    w.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    w.hovered.fg_stroke = Stroke::new(1.5, p.text);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.accent_soft;
    w.active.weak_bg_fill = p.accent_soft;
    w.active.bg_stroke = Stroke::new(1.5, p.accent);
    w.active.fg_stroke = Stroke::new(1.5, p.text);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open.bg_fill = p.accent_soft;
    w.open.weak_bg_fill = p.accent_soft;
    w.open.corner_radius = radius;

    style.visuals = v;
    style
}

pub fn install(ctx: &egui::Context) {
    ctx.set_style_of(Theme::Light, build_style(Theme::Light));
    ctx.set_style_of(Theme::Dark, build_style(Theme::Dark));
    // Follow the operating system's light/dark setting.
    ctx.set_theme(egui::ThemePreference::System);
}

/// Text size helpers kept in one place so hierarchy stays consistent.
pub fn title(text: impl Into<String>, p: &Palette) -> egui::RichText {
    egui::RichText::new(text).size(24.0).strong().color(p.text)
}

pub fn subtitle(text: impl Into<String>, p: &Palette) -> egui::RichText {
    egui::RichText::new(text).size(15.5).color(p.muted)
}

pub fn section(text: impl Into<String>, p: &Palette) -> egui::RichText {
    egui::RichText::new(text).size(17.0).strong().color(p.text)
}

pub fn muted(text: impl Into<String>, p: &Palette) -> egui::RichText {
    egui::RichText::new(text).color(p.muted)
}
