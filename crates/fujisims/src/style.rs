//! Erscheinungsbild von fujiSims, abgeleitet aus `fotocore::theme`.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke};
use fotocore::theme::{self, accent, color, font, radius, signal, space};

const fn c(rgb: theme::Rgb) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

pub const ACCENT: Color32 = c(accent::FUJISIMS);
pub const TEXT: Color32 = c(color::TEXT);
pub const MUTED: Color32 = c(color::TEXT_MUTED);
pub const PANEL: Color32 = c(color::PANEL);
pub const SURFACE: Color32 = c(color::SURFACE);
pub const WARN: Color32 = c(signal::WARNING);
pub const OK: Color32 = c(signal::PICK);
pub const ERR: Color32 = c(signal::REJECT);

/// Stil auf den Kontext anwenden (einmal beim Start).
pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = c(color::CANVAS);
    v.window_fill = PANEL;
    v.extreme_bg_color = c(color::IMAGE_BG);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT.linear_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, TEXT);
    v.window_corner_radius = CornerRadius::same(radius::LARGE as u8);
    v.widgets.noninteractive.bg_stroke.color = c(color::BORDER);
    for (w, fill) in [
        (&mut v.widgets.inactive, color::SURFACE),
        (&mut v.widgets.hovered, color::SURFACE_HOVER),
        (&mut v.widgets.active, color::SURFACE_ACTIVE),
        (&mut v.widgets.open, color::SURFACE_HOVER),
    ] {
        w.corner_radius = CornerRadius::same(radius::MEDIUM as u8);
        w.weak_bg_fill = c(fill);
        w.bg_fill = c(fill);
    }
    ctx.set_visuals(v);
    fotocore::ui_kit::apply_text_styles(ctx, None);
    fotocore::fonts::add_symbol_fallback(ctx);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(space::S, space::S);
        s.spacing.button_padding = egui::vec2(space::S, space::XS);
        s.spacing.interact_size.y = theme::size::CONTROL;
    });
}

pub fn panel() -> Frame {
    Frame::new().fill(PANEL).inner_margin(Margin::same(space::M as i8))
}

pub fn card() -> Frame {
    Frame::new().fill(SURFACE).corner_radius(CornerRadius::same(radius::MEDIUM as u8)).inner_margin(Margin::same(space::S as i8))
}

pub fn heading(text: &str) -> RichText {
    RichText::new(text).size(font::HEADING).strong().color(TEXT)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(font::SMALL).color(MUTED)
}

/// Hervorgehobene Hauptschaltfläche.
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).strong().color(c(color::CANVAS))).fill(ACCENT)
}
