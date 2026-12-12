//! Gemeinsames Erscheinungsbild der fotoSync-Fenster (dunkel, blauer Akzent).

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke};

pub const ACCENT: Color32 = Color32::from_rgb(64, 140, 255);
pub const OK: Color32 = Color32::from_rgb(70, 190, 110);
pub const WARN: Color32 = Color32::from_rgb(230, 160, 40);
pub const ERR: Color32 = Color32::from_rgb(235, 85, 85);
pub const MUTED: Color32 = Color32::from_rgb(150, 156, 166);
pub const BG: Color32 = Color32::from_rgb(24, 26, 30);
pub const CARD: Color32 = Color32::from_rgb(33, 36, 42);
pub const CARD_STROKE: Color32 = Color32::from_rgb(48, 52, 60);

/// Stil auf einen Kontext anwenden (einmal beim Start).
pub fn apply(ctx: &egui::Context) {
    apply_colors(ctx);
    fotocore::ui_kit::apply_text_styles(ctx, None);
    fotocore::fonts::add_symbol_fallback(ctx);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
    });
}

/// Nur Farben/Rundungen (für das kompakte Sync-Popup, dessen Maße fest sind).
pub fn apply_colors(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = Color32::from_rgb(17, 18, 21);
    v.faint_bg_color = Color32::from_rgb(30, 33, 38);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT.linear_multiply(0.55);
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.window_corner_radius = CornerRadius::same(10);
    let r = CornerRadius::same(6);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(44, 48, 56);
    v.widgets.inactive.bg_fill = Color32::from_rgb(44, 48, 56);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(56, 62, 72);
    v.widgets.hovered.bg_fill = Color32::from_rgb(56, 62, 72);
    v.widgets.active.weak_bg_fill = ACCENT.linear_multiply(0.7);
    v.widgets.active.bg_fill = ACCENT.linear_multiply(0.7);
    ctx.set_visuals(v);
}

/// Abgesetzter Bereich („Karte“) mit Überschrift.
pub fn section<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_STROKE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(14))
        .outer_margin(Margin { left: 0, right: 0, top: 0, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(fotocore::theme::font::HEADING - 1.0).strong().color(Color32::from_rgb(225, 230, 240)));
                ui.add_space(4.0);
            }
            add(ui)
        })
        .inner
}

/// Hervorgehobene Hauptschaltfläche.
pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).strong().color(Color32::WHITE)).fill(ACCENT)
}

/// Farbiger Statuspunkt (gezeichnet, unabhängig von der Schrift).
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

pub fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(MUTED));
}

/// Logo als Textur (für Kopfzeilen).
pub fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &crate::icon::logo(64, None));
    ctx.load_texture("fotosync-logo", img, egui::TextureOptions::LINEAR)
}

/// Kopfzeile mit Logo, Titel und Reitern. Gibt `true` zurück, wenn der Reiter gewechselt wurde.
/// Reiternamen sind Übersetzungsschlüssel (`tk!`), übersetzt wird beim Zeichnen.
pub fn header<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    logo: &egui::TextureHandle,
    title: &str,
    subtitle: &str,
    current: &mut T,
    tabs: &[(T, &str)],
) -> bool {
    let mut switched = false;
    egui::Panel::top("header")
        .frame(Frame::new().fill(CARD).inner_margin(Margin { left: 16, right: 16, top: 12, bottom: 0 }))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new(logo).fit_to_exact_size(egui::vec2(36.0, 36.0)));
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).size(20.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new(subtitle).small().color(MUTED));
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (t, name) in tabs {
                    let sel = *current == *t;
                    let text = RichText::new(fotocore::i18n::t(name)).color(if sel { Color32::WHITE } else { MUTED });
                    let r = ui.add(egui::Button::new(text).frame(false).min_size(egui::vec2(0.0, 30.0)));
                    if sel {
                        let rect = r.rect;
                        ui.painter().line_segment(
                            [egui::pos2(rect.left() + 4.0, rect.bottom()), egui::pos2(rect.right() - 4.0, rect.bottom())],
                            Stroke::new(2.5, ACCENT),
                        );
                    }
                    if r.clicked() && !sel {
                        *current = *t;
                        switched = true;
                    }
                    ui.add_space(10.0);
                }
            });
        });
    switched
}

/// Unterreiter (Pillen) unter der Reiterleiste. Gibt `true` zurück, wenn gewechselt wurde.
/// Namen sind Übersetzungsschlüssel (`tk!`).
pub fn subtabs<T: PartialEq + Copy>(ui: &mut egui::Ui, current: &mut T, tabs: &[(T, &str)]) -> bool {
    let mut switched = false;
    for (t, name) in tabs {
        let sel = *current == *t;
        let text = RichText::new(fotocore::i18n::t(name)).color(if sel { Color32::WHITE } else { MUTED });
        let b = egui::Button::new(text).fill(if sel { ACCENT.linear_multiply(0.45) } else { CARD }).corner_radius(14);
        if ui.add(b.min_size(egui::vec2(96.0, 28.0))).clicked() && !sel {
            *current = *t;
            switched = true;
        }
    }
    switched
}

/// Fußzeile mit Meldung links und Schaltflächen rechts (von rechts nach links hinzugefügt).
pub fn footer(ui: &mut egui::Ui, message: Option<(&str, Color32)>, buttons: impl FnOnce(&mut egui::Ui)) {
    egui::Panel::bottom("footer")
        .frame(Frame::new().fill(CARD).inner_margin(Margin::symmetric(16, 10)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some((m, c)) = message {
                    ui.label(RichText::new(m).color(c));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), buttons);
            });
        });
}

/// Inhaltsbereich mit Rand und Bildlauf (`scroll = false`: ohne, z. B. für Verlaufstabellen,
/// die selbst scrollen).
pub fn body(ui: &mut egui::Ui, scroll: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin::same(16))).show(ui, |ui| {
        if scroll {
            // Screenshot-Hook `FOTOSYNC_SHOT_SCROLL=<punkte>`: Inhalt so weit nach unten gescrollt
            let mut area = egui::ScrollArea::vertical().auto_shrink(false);
            if let Some(y) = std::env::var("FOTOSYNC_SHOT_SCROLL").ok().and_then(|s| s.parse::<f32>().ok()) {
                area = area.vertical_scroll_offset(y);
            }
            area.show(ui, add);
        } else {
            add(ui);
        }
    });
}

/// Entwicklungshilfe: Ist `FOTOSYNC_SHOT=<datei.png>` gesetzt, speichert das Fenster
/// nach einigen Bildern einen Screenshot seines Inhalts und beendet sich
/// (`FOTOSYNC_SHOT_SCROLL=<punkte>` scrollt den Inhalt vorher, siehe [`body`]).
pub fn debug_shot(ctx: &egui::Context) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    let Ok(path) = std::env::var("FOTOSYNC_SHOT") else { return };
    let n = FRAMES.fetch_add(1, Ordering::SeqCst);
    ctx.request_repaint();
    if n == 25 {
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
            let _ = std::fs::write(&path, crate::icon::png_wh(img.resolution()[0] as u32, img.resolution()[1] as u32, &rgba));
            std::process::exit(0);
        })));
    }
}
