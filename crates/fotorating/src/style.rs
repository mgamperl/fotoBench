//! Übersetzt `fotocore::theme` in egui: Farben, Schriften, Abstände und ein paar
//! wiederverwendbare Bedienelemente (Abschnittstitel, Schalter, Tastenkappen).

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Rect, Response, Sense, Shadow, Stroke,
    StrokeKind, TextStyle, Vec2,
};
use fotocore::theme::{self, accent, color, font, radius, signal, size, space, Rgb};

const fn c(v: Rgb) -> Color32 {
    Color32::from_rgb(v[0], v[1], v[2])
}

pub const ACCENT: Color32 = c(accent::FOTORATING);
pub const CANVAS: Color32 = c(color::CANVAS);
pub const IMAGE_BG: Color32 = c(color::IMAGE_BG);
pub const IMAGE_BG_GREY: Color32 = c(color::IMAGE_BG_GREY);
pub const IMAGE_BG_WHITE: Color32 = c(color::IMAGE_BG_WHITE);
pub const PANEL: Color32 = c(color::PANEL);
pub const SURFACE: Color32 = c(color::SURFACE);
pub const SURFACE_HOVER: Color32 = c(color::SURFACE_HOVER);
pub const SURFACE_ACTIVE: Color32 = c(color::SURFACE_ACTIVE);
pub const BORDER: Color32 = c(color::BORDER);
pub const TEXT: Color32 = c(color::TEXT);
pub const MUTED: Color32 = c(color::TEXT_MUTED);
pub const FAINT: Color32 = c(color::TEXT_FAINT);
pub const RATING: Color32 = c(signal::RATING);
pub const PICK: Color32 = c(signal::PICK);
pub const REJECT: Color32 = c(signal::REJECT);
pub const DELETE: Color32 = c(signal::DELETE);
pub const WARNING: Color32 = c(signal::WARNING);
pub const INFO: Color32 = c(signal::INFO);
pub const FOCUS: Color32 = c(signal::FOCUS);
pub const NSFW: Color32 = c(signal::NSFW);
pub const LABEL_OUTLINE: Color32 = c(fotocore::theme::label::OUTLINE);

/// Akzent mit Deckkraft (für Auswahlflächen).
pub fn accent_alpha(a: u8) -> Color32 {
    let [r, g, b] = accent::FOTORATING;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Kachelfläche in der Galerie, leicht in der Farbmarkierung `label` getönt (`hover`: heller).
pub fn label_tint(label: Rgb, hover: bool) -> Color32 {
    let base = if hover { color::SURFACE_HOVER } else { color::SURFACE };
    c(theme::mix(base, label, theme::label::TINT))
}

/// Hintergrund für Beschriftungen über Fotos.
pub fn label_bg() -> Color32 {
    let [r, g, b] = color::SCRIM;
    Color32::from_rgba_unmultiplied(r, g, b, theme::LABEL_ALPHA)
}

/// Abdunklung hinter der Tastenkürzel-Hilfe.
pub fn scrim() -> Color32 {
    let [r, g, b] = color::SCRIM;
    Color32::from_rgba_unmultiplied(r, g, b, theme::OVERLAY_ALPHA)
}

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Halbfette Schrift (Segoe UI Semibold, sonst normal).
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

fn cr(r: f32) -> CornerRadius {
    CornerRadius::same(r.min(255.0) as u8)
}

/// Schriften und Stil setzen (einmal beim Start).
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_visuals(visuals());
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(font::SMALL)),
            (TextStyle::Body, FontId::proportional(font::BODY)),
            (TextStyle::Button, FontId::proportional(font::BODY)),
            (TextStyle::Heading, semibold(font::HEADING)),
            (TextStyle::Monospace, FontId::monospace(font::CAPTION)),
        ]
        .into();
        let sp = &mut s.spacing;
        sp.item_spacing = Vec2::new(space::S, space::S - 2.0);
        sp.button_padding = Vec2::new(space::M - 2.0, space::XS + 1.0);
        sp.interact_size = Vec2::new(40.0, size::CONTROL - 4.0);
        sp.window_margin = Margin::same(space::L as i8);
        sp.menu_margin = Margin::same(space::S as i8);
        sp.combo_height = 320.0;
        sp.icon_width = 16.0;
        sp.icon_width_inner = 9.0;
        sp.icon_spacing = space::S - 2.0;
        sp.menu_spacing = space::XS;
        sp.tooltip_width = 420.0;
        // Kein Gummiband am Rand der Listen: egui prüft den Rand mit der Inhaltshöhe des
        // vorigen Frames. Wird die Galerie größer (Ordner → „Alle Fotos“) und im selben Frame
        // weit nach unten gescrollt, galt das als „über den Rand gezogen“ – die Feder zog
        // zurück und die Galerie glitt danach sekundenlang durch Zehntausende Fotos.
        // Unter Windows gibt es das Gummiband ohnehin nur beim Ziehen, das hier aus ist.
        sp.scroll.kinetic.rubber_band = false;
        s.visuals = visuals();
    });
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.override_text_color = None;
    v.panel_fill = PANEL;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = cr(radius::LARGE);
    v.menu_corner_radius = cr(radius::MEDIUM);
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(110) };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(90) };
    v.extreme_bg_color = CANVAS;
    v.faint_bg_color = SURFACE;
    v.text_edit_bg_color = Some(CANVAS);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = WARNING;
    v.error_fg_color = REJECT;
    v.selection.bg_fill = accent_alpha(90);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;

    let w = &mut v.widgets;
    let r = cr(radius::MEDIUM);
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.weak_bg_fill = PANEL;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = SURFACE;
    w.inactive.weak_bg_fill = SURFACE;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = SURFACE_HOVER;
    w.hovered.weak_bg_fill = SURFACE_HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, SURFACE_ACTIVE);
    w.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = SURFACE_ACTIVE;
    w.active.weak_bg_fill = SURFACE_ACTIVE;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.5, TEXT);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open.bg_fill = SURFACE_HOVER;
    w.open.weak_bg_fill = SURFACE_HOVER;
    w.open.bg_stroke = Stroke::new(1.0, BORDER);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = r;
    v
}

/// Segoe UI (normal + halbfett) als Hauptschrift, Segoe UI Symbol für ★ ☆ ✔ ✖ 🗑.
/// Fehlt eine Datei, bleibt die eingebaute Schrift.
fn install_fonts(ctx: &egui::Context) {
    let dir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts");
    let mut defs = FontDefinitions::default();
    let mut load = |key: &str, file: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => {
                defs.font_data.insert(key.to_string(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(e) => {
                log::warn!("Schrift {file} nicht gefunden: {e}");
                false
            }
        }
    };
    let regular = load("segoe", "segoeui.ttf");
    let semibold = load("segoe-sb", "seguisb.ttf");
    let symbol = load("segoe-sym", "seguisym.ttf");
    let builtin = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut prop = Vec::new();
    if regular {
        prop.push("segoe".to_string());
    }
    prop.extend(builtin.iter().cloned());
    if symbol {
        prop.push("segoe-sym".to_string());
    }
    let mut sb = Vec::new();
    if semibold {
        sb.push("segoe-sb".to_string());
    }
    sb.extend(prop.iter().cloned());
    defs.families.insert(FontFamily::Proportional, prop);
    defs.families.insert(FontFamily::Name("semibold".into()), sb);
    if symbol {
        defs.families.entry(FontFamily::Monospace).or_default().push("segoe-sym".to_string());
    }
    ctx.set_fonts(defs);
}
/// Schalter als Pille: an = Akzentrand und heller Text.
pub fn toggle(ui: &mut egui::Ui, on: bool, text: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), body(font::CAPTION + 0.5), if on { TEXT } else { MUTED });
    let pad = Vec2::new(space::M, space::XS + 1.0);
    let sz = Vec2::new(galley.size().x + pad.x * 2.0 + 12.0, (galley.size().y + pad.y * 2.0).max(size::CONTROL - 2.0));
    let (rect, resp) = ui.allocate_exact_size(sz, Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = match (on, hovered) {
            (true, _) => accent_alpha(36),
            (false, true) => SURFACE_HOVER,
            (false, false) => SURFACE,
        };
        let p = ui.painter();
        p.rect(rect, cr(radius::PILL), fill, Stroke::new(1.0, if on { accent_alpha(160) } else { Color32::TRANSPARENT }), StrokeKind::Inside);
        // Kontrollpunkt
        let dot = rect.left_center() + Vec2::new(pad.x + 3.0, 0.0);
        p.circle_filled(dot, 3.5, if on { ACCENT } else { FAINT });
        p.galley(Rect::from_min_size(rect.min + Vec2::new(pad.x + 12.0, (rect.height() - galley.size().y) / 2.0), galley.size()).min, galley, TEXT);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Segment-Umschalter (z. B. Galerie | Einzelbild | Vergleich). Gibt den geklickten Index zurück.
pub fn segmented(ui: &mut egui::Ui, items: &[(&str, &str)], current: usize) -> Option<usize> {
    let font = body(font::CAPTION + 0.5);
    let galleys: Vec<_> = items.iter().map(|(t, _)| ui.painter().layout_no_wrap(t.to_string(), font.clone(), TEXT)).collect();
    let pad = space::M;
    let h = size::CONTROL;
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + pad * 2.0).collect();
    let total = Vec2::new(widths.iter().sum::<f32>() + 4.0, h);
    let (rect, _) = ui.allocate_exact_size(total, Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(rect, cr(radius::MEDIUM), CANVAS);
    let mut x = rect.left() + 2.0;
    let mut clicked = None;
    for (i, ((g, w), (_, tip))) in galleys.into_iter().zip(&widths).zip(items).enumerate() {
        let r = Rect::from_min_size(egui::pos2(x, rect.top() + 2.0), Vec2::new(*w, h - 4.0));
        let resp = ui.interact(r, ui.scope_id().with(("seg", i, items[i].0)), Sense::click()).on_hover_text(*tip).on_hover_cursor(egui::CursorIcon::PointingHand);
        let sel = i == current;
        if sel {
            p.rect_filled(r, cr(radius::SMALL + 1.0), SURFACE_ACTIVE);
            p.rect_filled(Rect::from_min_size(egui::pos2(r.left() + 8.0, r.bottom() - 2.0), Vec2::new(r.width() - 16.0, 2.0)), cr(1.0), ACCENT);
        } else if resp.hovered() {
            p.rect_filled(r, cr(radius::SMALL + 1.0), SURFACE);
        }
        let color = if sel { TEXT } else { MUTED };
        p.galley_with_override_text_color(r.center() - g.size() / 2.0, g, color);
        if resp.clicked() {
            clicked = Some(i);
        }
        x += w;
    }
    clicked
}

/// Tastenkappe, z. B. für die Hilfe. Gibt die belegte Breite zurück.
pub fn keycap(painter: &egui::Painter, pos: egui::Pos2, text: &str) -> f32 {
    let g = painter.layout_no_wrap(text.to_string(), semibold(font::CAPTION), TEXT);
    let w = (g.size().x + space::S * 2.0).max(26.0);
    let r = Rect::from_min_size(pos, Vec2::new(w, 24.0));
    painter.rect(r, cr(radius::SMALL + 1.0), SURFACE_HOVER, Stroke::new(1.0, SURFACE_ACTIVE), StrokeKind::Inside);
    painter.line_segment([r.left_bottom() + Vec2::new(3.0, -1.0), r.right_bottom() + Vec2::new(-3.0, -1.0)], Stroke::new(1.5, BORDER));
    painter.galley(r.center() - g.size() / 2.0 - Vec2::new(0.0, 1.0), g, TEXT);
    w
}

/// Kleine farbige Marke (Chip) mit Text, gemalt.
pub fn chip(painter: &egui::Painter, pos: egui::Pos2, anchor: Align2, text: &str, fg: Color32, font: FontId) -> Rect {
    let g = painter.layout_no_wrap(text.to_string(), font, fg);
    let sz = g.size() + Vec2::new(space::S * 2.0, space::XS);
    let r = anchor.anchor_size(pos, sz);
    painter.rect_filled(r, cr(radius::PILL), label_bg());
    painter.galley(r.center() - g.size() / 2.0, g, fg);
    r
}

/// Sterne als Text (★★★☆☆).
pub fn stars(rating: u8) -> String {
    (0..5).map(|i| if i < rating { '★' } else { '☆' }).collect()
}
