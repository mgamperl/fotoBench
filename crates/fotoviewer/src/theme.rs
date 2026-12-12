//! Ruhiges dunkles Theme für fotoViewer.
//!
//! Eigene Werte, solange es kein gemeinsames `fotocore::theme` gibt. Die Farben
//! sind bewusst als Konstanten gesammelt, damit sie sich später leicht angleichen lassen.

use eframe::egui::{self, Color32, CornerRadius, Stroke};

/// Hintergrund hinter dem Bild (fast schwarz, neutral – verfälscht keine Farben).
pub const BG: Color32 = Color32::from_rgb(17, 18, 19);
/// Leisten oben (minimal heller als der Bildhintergrund).
pub const BAR: Color32 = Color32::from_rgb(24, 26, 27);
/// Akzent: Türkis wie im Logo.
pub const ACCENT: Color32 = Color32::from_rgb(38, 170, 160);
pub const TEXT: Color32 = Color32::from_rgb(220, 224, 224);
pub const TEXT_WEAK: Color32 = Color32::from_rgb(140, 148, 148);
pub const GOLD: Color32 = Color32::from_rgb(240, 190, 40);
pub const ERROR: Color32 = Color32::from_rgb(240, 120, 110);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    fotocore::ui_kit::apply_text_styles(ctx, None);
    fotocore::fonts::add_symbol_fallback(ctx);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = BAR;
        v.window_fill = BAR;
        v.extreme_bg_color = BG;
        v.override_text_color = Some(TEXT);
        v.weak_text_color = Some(TEXT_WEAK);
        v.window_stroke = Stroke::new(1.0, Color32::from_gray(45));
        v.window_corner_radius = CornerRadius::same(8);
        v.selection.bg_fill = ACCENT.gamma_multiply(0.6);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;

        // Knöpfe ohne Rahmen, nur dezente Flächen beim Überfahren
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_gray(40));
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.inactive.bg_fill = Color32::from_gray(34);
        w.inactive.weak_bg_fill = Color32::TRANSPARENT;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.hovered.weak_bg_fill = Color32::from_gray(44);
        w.hovered.bg_fill = Color32::from_gray(48);
        w.hovered.bg_stroke = Stroke::NONE;
        w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        w.active.weak_bg_fill = ACCENT.gamma_multiply(0.5);
        w.active.bg_fill = ACCENT.gamma_multiply(0.5);
        w.active.bg_stroke = Stroke::NONE;
        w.open.weak_bg_fill = Color32::from_gray(44);
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            s.corner_radius = CornerRadius::same(5);
        }

        style.spacing.button_padding = egui::vec2(9.0, 4.0);
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    });
}

/// Rahmen der oberen Leisten: Fläche, Innenabstand, keine Linie.
pub fn bar_frame() -> egui::Frame {
    egui::Frame::NONE.fill(BAR).inner_margin(egui::Margin::symmetric(10, 5))
}
